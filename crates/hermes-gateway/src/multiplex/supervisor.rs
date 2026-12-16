//! The supervising gateway: one child gateway process for each served named profile, each
//! restarted with backoff on its own, so one profile's crash leaves the others serving.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::child::{is_ready_line, profile_command};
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
    /// The supervisor's environment, from which [`super::child_env`] takes what a child keeps.
    pub env: fn() -> Vec<(OsString, OsString)>,
    /// The keys the default profile's `.env` sets, which no child keeps.
    pub root_env_keys: BTreeSet<String>,
    pub lock_check: LockCheck,
    claims: Mutex<super::admission::LaunchClaims>,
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
    /// Check the initial order, then keep the default gateway's effective settings
    /// for the checks immediately before each child launch.
    pub fn admit_profiles(
        &mut self,
        set: &super::ServedSet,
        config: &hermes_config::config::GatewayConfig,
    ) -> std::collections::BTreeMap<String, &'static str> {
        self.claims
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .configure(config);
        super::supervisor_holds(set, config, |home| (self.lock_check)(home).is_some())
    }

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
            claims: Mutex::new(super::admission::LaunchClaims::new()),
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

    async fn supervise(mut self) {
        let mut crashes = 0;
        // A stop may arrive during the previous child's restart grace period.
        while !*self.stop.borrow() {
            let config = self.config.clone();
            // A restart asked for while no child runs is met by the next start.
            take_restart_request(&self.home);
            let (state, delay) = if profile_is_parked(&self.home) {
                (ChildState::Parked, config.poll)
            } else if let Some(pid) = (config.lock_check)(&self.home) {
                (ChildState::Elsewhere { pid }, config.elsewhere_retry)
            } else {
                let reservation = config
                    .claims
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .reserve(&config.root, &self.name, &self.home, &config.lock_check);
                if let Err(reason) = reservation {
                    self.set(ChildState::Held {
                        reason: reason.into(),
                    });
                    return;
                }
                self.set(ChildState::Starting);
                let ended = self.run_once().await;
                config
                    .claims
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .release(&self.name);
                match ended {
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
            let backing_off = matches!(state, ChildState::Waiting { .. });
            self.set(state);
            let resume = tokio::time::sleep(delay);
            tokio::pin!(resume);
            let mut poll = tokio::time::interval(config.poll);
            loop {
                tokio::select! {
                    _ = self.stop.wait_for(|stopping| *stopping) => return,
                    () = &mut resume => break,
                    _ = poll.tick(), if backing_off => {
                        if profile_is_parked(&self.home) || take_restart_request(&self.home) {
                            crashes = 0;
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Starts the child and watches it until it exits or is asked to stop.
    async fn run_once(&mut self) -> Ended {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let config = self.config.clone();
        let launch = profile_command(&config, &self.home, &token).and_then(|mut command| {
            hermes_environments::local::process_tree::spawn_supervised(&mut command)
        });
        let (mut child, tree) = match launch {
            Ok(spawned) => spawned,
            Err(err) => {
                tracing::warn!(profile = %self.name, %err, "multi-profile gateway: child not started");
                return Ended::Exited { stable: false };
            }
        };
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take();
        let started = Instant::now();
        let ended = self.watch(&mut child, stdout.as_mut(), &token).await;
        child.stdout = stdout;
        stop_child(child, stdin, tree, config.stop_grace).await;
        match ended {
            Some(ended) => ended,
            None => Ended::Exited {
                stable: started.elapsed() >= config.stable_after,
            },
        }
    }

    /// Read bounded chunks. A suffix of an oversized record is never a readiness line.
    async fn drain_output(
        &self,
        stdout: &mut ChildStdout,
        token: &str,
        pid: u32,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stdout);
        let mut line = Vec::new();
        let mut continued = false;
        while (&mut reader)
            .take(1024)
            .read_until(b'\n', &mut line)
            .await?
            != 0
        {
            let complete = line.ends_with(b"\n");
            if !continued
                && complete
                && std::str::from_utf8(&line).is_ok_and(|text| is_ready_line(text, token))
            {
                self.set(ChildState::Running { pid });
                tokio::io::copy(&mut reader, &mut tokio::io::sink()).await?;
                break;
            }
            continued = !complete;
            line.clear();
        }
        Ok(())
    }

    /// Keep the drain future alive across ticks so partial records stay intact.
    async fn watch(
        &mut self,
        child: &mut Child,
        stdout: Option<&mut ChildStdout>,
        token: &str,
    ) -> Option<Ended> {
        let drain = self.drain_output(stdout?, token, child.id().unwrap_or_default());
        tokio::pin!(drain);
        let mut ticker = tokio::time::interval(self.config.poll);
        let mut stop = self.stop.clone();
        loop {
            tokio::select! {
                _ = &mut drain => return None,
                () = wait_for_exit(child) => return None,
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

/// Keep a Unix group leader unreaped until the last signal to its group.
async fn wait_for_exit(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        hermes_environments::local::process_tree::wait_unreaped(pid).await;
    }
    #[cfg(windows)]
    let _ = child.wait().await;
}

/// Closes the child's stdin, which asks it to stop, waits up to `grace`, and terminates its
/// process tree (Unix process group / Linux tracked sessions / Windows Job Object) whether it
/// exited gracefully or timed out.
pub(super) async fn stop_child(
    mut child: Child,
    stdin: Option<ChildStdin>,
    tree: hermes_environments::local::process_tree::ProcessTree,
    grace: Duration,
) {
    #[cfg(target_os = "linux")]
    tree.remember_sessions();
    drop(stdin);
    // Drain final writes without waiting for a descendant to close the pipe.
    let shutdown = async {
        let Some(mut output) = child.stdout.take() else {
            return wait_for_exit(&mut child).await;
        };
        let mut sink = tokio::io::sink();
        let exit = wait_for_exit(&mut child);
        tokio::pin!(exit);
        tokio::select! {
            () = &mut exit => {}
            _ = tokio::io::copy(&mut output, &mut sink) => exit.await,
        }
    };
    let _ = tokio::time::timeout(grace, shutdown).await;
    let result = tree.kill();
    #[cfg(target_os = "macos")]
    let result = tree.kill_session_jobs().and(result);
    tracing::debug!(?result, "multi-profile gateway: child process tree cleanup");
    // Reap the leader, including when it exited whilst we waited for the group.
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[cfg(all(test, unix))]
#[tokio::test]
async fn waiting_for_a_reaped_child_needs_no_process_id() {
    let mut child = tokio::process::Command::new("true").spawn().unwrap();
    assert!(child.wait().await.unwrap().success());
    assert!(child.id().is_none());
    tokio::time::timeout(Duration::from_secs(2), wait_for_exit(&mut child))
        .await
        .expect("a reaped child is already finished");
}
