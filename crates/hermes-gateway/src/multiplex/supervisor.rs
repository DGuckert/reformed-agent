//! The supervising gateway: one child gateway process for each served named profile, each
//! restarted with backoff on its own, so one profile's crash leaves the others serving.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::child::{child_command, child_env, is_ready_line};
use super::control::{
    remove_status, take_restart_request, write_status, ChildState, ChildrenStatus,
};
use super::served::profile_is_parked;

/// Who holds a profile home's `gateway.lock`: `Some(pid)` when another gateway does (`pid` when
/// its record names one), `None` when the supervisor may start the profile's child.
pub type LockCheck = Arc<dyn Fn(&Path) -> Option<Option<u32>> + Send + Sync>;

/// How the supervisor starts and watches its children.
pub struct SupervisorConfig {
    /// The default profile's home, where the status file is kept.
    pub root: PathBuf,
    /// The program and arguments that run one profile's gateway: `reformed gateway run`.
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// The supervisor's environment, from which [`child_env`] takes what a child keeps.
    pub env: fn() -> Vec<(OsString, OsString)>,
    /// The keys the default profile's `.env` sets, which no child keeps.
    pub root_env_keys: BTreeSet<String>,
    pub lock_check: LockCheck,
    /// How often park and restart requests are checked: 2 s.
    pub poll: Duration,
    /// The first wait after a crash, doubled for each crash in a row: 1 s.
    pub backoff_base: Duration,
    /// The longest wait after a crash: 5 minutes.
    pub backoff_cap: Duration,
    /// A child that ran this long before exiting starts its next run with the first wait: 60 s.
    pub stable_after: Duration,
    /// How long before a profile served elsewhere is checked again: 60 s.
    pub elsewhere_retry: Duration,
    /// How long a child has to stop once its stdin closes before it is killed: 10 s.
    pub stop_grace: Duration,
}

impl SupervisorConfig {
    /// The production timings, running `program args`.
    pub fn new(
        root: PathBuf,
        program: PathBuf,
        args: Vec<OsString>,
        lock_check: LockCheck,
    ) -> Self {
        Self {
            root_env_keys: super::child::dotenv_keys(&root),
            root,
            program,
            args,
            env: || std::env::vars_os().collect(),
            lock_check,
            poll: Duration::from_secs(2),
            backoff_base: Duration::from_secs(1),
            backoff_cap: Duration::from_secs(300),
            stable_after: Duration::from_secs(60),
            elsewhere_retry: Duration::from_secs(60),
            stop_grace: Duration::from_secs(10),
        }
    }
}

/// The wait before restarting a child that has crashed `crashes` times in a row (0 for the
/// first): `base` doubled each time, never more than `cap`.
pub fn backoff_delay(base: Duration, cap: Duration, crashes: u32) -> Duration {
    base.saturating_mul(2u32.saturating_pow(crashes)).min(cap)
}

type Status = Arc<Mutex<ChildrenStatus>>;

/// The supervising half of a gateway. [`Supervisor::stop`] stops every child.
pub struct Supervisor {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
    status: Status,
    root: PathBuf,
}

impl Supervisor {
    /// Supervises each `(name, home)` in `children`, and lists each `(name, reason)` in `held`
    /// as not served.
    pub fn start(
        config: SupervisorConfig,
        children: Vec<(String, PathBuf)>,
        held: Vec<(String, String)>,
    ) -> Self {
        let mut initial = ChildrenStatus {
            supervisor_pid: std::process::id(),
            ..ChildrenStatus::default()
        };
        for (name, reason) in held {
            initial.children.insert(name, ChildState::Held { reason });
        }
        let status: Status = Arc::new(Mutex::new(initial));
        let (stop, stopped) = watch::channel(false);
        let config = Arc::new(config);
        let tasks = children
            .into_iter()
            .map(|(name, home)| {
                let watcher = Watcher {
                    name,
                    home,
                    config: config.clone(),
                    status: status.clone(),
                    stop: stopped.clone(),
                };
                tokio::spawn(watcher.supervise())
            })
            .collect();
        let root = config.root.clone();
        set_status(&status, &root, None);
        Self {
            stop,
            tasks,
            status,
            root,
        }
    }

    /// Each child's state now.
    pub fn status(&self) -> ChildrenStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Stops every child and removes the status file.
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        for task in self.tasks {
            let _ = task.await;
        }
        if let Err(err) = remove_status(&self.root) {
            tracing::warn!(%err, "multi-profile gateway: status file not removed");
        }
    }
}

/// Records `change` and rewrites the status file.
fn set_status(status: &Status, root: &Path, change: Option<(&str, ChildState)>) {
    let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((name, state)) = change {
        status.children.insert(name.to_string(), state);
    }
    if let Err(err) = write_status(root, &status) {
        tracing::warn!(%err, "multi-profile gateway: status file not written");
    }
}

/// Why a child's run ended.
#[derive(Debug, PartialEq, Eq)]
enum Ended {
    /// The child exited on its own, after running at least `stable_after` or not.
    Exited {
        stable: bool,
    },
    Parked,
    Restart,
    Stopping,
}

/// One served profile's supervision.
struct Watcher {
    name: String,
    home: PathBuf,
    config: Arc<SupervisorConfig>,
    status: Status,
    stop: watch::Receiver<bool>,
}

impl Watcher {
    fn set(&self, state: ChildState) {
        set_status(&self.status, &self.config.root, Some((&self.name, state)));
    }

    /// Waits `delay`: whether the supervisor is stopping, or has gone without saying so.
    async fn wait(&mut self, delay: Duration) -> bool {
        let mut stop = self.stop.clone();
        tokio::select! {
            () = tokio::time::sleep(delay) => *self.stop.borrow(),
            _ = stop.wait_for(|stopping| *stopping) => true,
        }
    }

    async fn supervise(mut self) {
        let mut crashes = 0;
        loop {
            let config = self.config.clone();
            // A restart asked for while no child runs is met by the next start.
            take_restart_request(&self.home);
            let (state, delay) = if profile_is_parked(&self.home) {
                (ChildState::Parked, config.poll)
            } else if let Some(pid) = (config.lock_check)(&self.home) {
                (ChildState::Elsewhere { pid }, config.elsewhere_retry)
            } else {
                self.set(ChildState::Starting);
                match self.run_once().await {
                    Ended::Exited { stable } => {
                        crashes = if stable { 0 } else { crashes };
                        let delay = backoff_delay(config.backoff_base, config.backoff_cap, crashes);
                        crashes = crashes.saturating_add(1);
                        (
                            ChildState::Waiting {
                                seconds: delay.as_secs(),
                            },
                            delay,
                        )
                    }
                    Ended::Parked | Ended::Restart => {
                        crashes = 0;
                        continue;
                    }
                    Ended::Stopping => return,
                }
            };
            self.set(state);
            if self.wait(delay).await {
                return;
            }
        }
    }

    /// Starts the child and watches it until it exits or is asked to stop.
    async fn run_once(&mut self) -> Ended {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let config = self.config.clone();
        let env = child_env((config.env)(), &config.root_env_keys, &self.home, &token);
        let mut child = match child_command(&config.program, &config.args, env).spawn() {
            Ok(child) => child,
            Err(err) => {
                tracing::warn!(profile = %self.name, %err, "multi-profile gateway: child not started");
                return Ended::Exited { stable: false };
            }
        };
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let started = Instant::now();
        let ended = self.watch(&mut child, stdout, &token).await;
        stop_child(child, stdin, config.stop_grace).await;
        match ended {
            Some(ended) => ended,
            None => Ended::Exited {
                stable: started.elapsed() >= config.stable_after,
            },
        }
    }

    /// Relays the child's output until it exits (`None`) or a request ends its run.
    async fn watch(
        &mut self,
        child: &mut Child,
        stdout: Option<ChildStdout>,
        token: &str,
    ) -> Option<Ended> {
        let mut lines = stdout.map(|out| BufReader::new(out).lines());
        let mut ticker = tokio::time::interval(self.config.poll);
        let mut stop = self.stop.clone();
        loop {
            tokio::select! {
                line = next_line(&mut lines) => match line {
                    Some(line) if is_ready_line(&line, token) => {
                        let pid = child.id().unwrap_or_default();
                        self.set(ChildState::Running { pid });
                    }
                    Some(line) => println!("[{}] {line}", self.name),
                    None => lines = None,
                },
                _ = child.wait() => return None,
                _ = ticker.tick() => {
                    if profile_is_parked(&self.home) {
                        return Some(Ended::Parked);
                    }
                    if take_restart_request(&self.home) {
                        return Some(Ended::Restart);
                    }
                }
                _ = stop.wait_for(|stopping| *stopping) => return Some(Ended::Stopping),
            }
        }
    }
}

/// The next line of the child's output; pending for ever once it has closed.
async fn next_line(lines: &mut Option<tokio::io::Lines<BufReader<ChildStdout>>>) -> Option<String> {
    match lines {
        Some(lines) => lines.next_line().await.ok().flatten(),
        None => std::future::pending().await,
    }
}

/// Closes the child's stdin, which asks it to stop, waits up to `grace`, and ensures both the
/// child and any remaining descendants in its process group/tree are terminated.
pub(super) async fn stop_child(mut child: Child, stdin: Option<ChildStdin>, grace: Duration) {
    let pid = child.id();
    drop(stdin);
    let exited = tokio::time::timeout(grace, child.wait()).await.is_ok();
    terminate_process_group(pid).await;
    if !exited {
        let _ = child.kill().await;
        let _ = child.wait().await;
    }
}

async fn terminate_process_group(pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
        // SAFETY: `child_command` places the child in its own process group (`process_group(0)`),
        // so `-pid` signals only that supervised child's process tree.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        let _ = tokio::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await;
    }
}
