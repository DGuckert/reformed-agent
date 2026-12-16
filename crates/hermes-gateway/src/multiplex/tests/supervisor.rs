use std::ffi::OsString;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::multiplex::{
    backoff_delay, ready_line, request_restart, supervisor_token, ChildState, LockCheck,
    Supervisor, SupervisorConfig, CHILDREN_FILE, SUPERVISOR_TOKEN_VAR,
};

mod descendants;
mod profiles;

/// The test the supervisor runs as its child gateway.
const FAKE_CHILD: &str = "multiplex::tests::supervisor::fake_child";

/// Not a test of its own: the child gateway these tests supervise, run as this test binary with
/// only this test selected. Its home's `mode` file picks what it does. A child can exit
/// before or after readiness, ignore closed stdin or serve until stdin closes. Each start adds
/// a line to `starts`, and it writes its environment after loading its own configuration, and
/// the environment its tools would get. Run any other way, it does nothing.
#[test]
fn fake_child() {
    // A plain test run must never write outside a supervisor-created fixture.
    let Some(home) = std::env::var_os("HERMES_HOME").map(PathBuf::from) else {
        return;
    };
    if !home.join("mode").is_file() {
        return;
    }
    let token = std::env::var(SUPERVISOR_TOKEN_VAR).expect("fixture requires its launch token");
    let mut starts = fs::read_to_string(home.join("starts")).unwrap_or_default();
    starts.push_str("start\n");
    fs::write(home.join("starts"), starts).unwrap();
    let mode = fs::read_to_string(home.join("mode")).unwrap_or_default();
    if mode == "working-dir"
        && std::env::current_dir().unwrap().canonicalize().unwrap() == home.canonicalize().unwrap()
    {
        fs::write(home.join("in-home"), []).unwrap();
    }
    if mode == "crash" {
        std::process::exit(3);
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    if mode == "job-stop" || mode == "job-crash" {
        use std::os::unix::process::CommandExt;
        // Like an ordinary local tool, this job has its own process group.
        // A finite sleep also bounds its lifetime if the regression returns.
        let job = std::process::Command::new("sleep")
            .arg("20")
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        fs::write(home.join("job"), job.id().to_string()).unwrap();
        // Only the supervisor can clean up this job after the gateway exits.
        drop(job);
        println!("\n{}", ready_line(&token));
        if mode == "job-crash" {
            wait_for_release(&home);
            std::process::exit(3);
        }
        let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut Vec::new());
        return;
    }
    let _ = hermes_config::load_config(None);
    let dump = |env: Vec<(String, String)>| -> String {
        env.iter()
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect()
    };
    fs::write(home.join("env.txt"), dump(std::env::vars().collect())).unwrap();
    let tools = hermes_core::subprocess_env::hermes_subprocess_env(false);
    fs::write(home.join("tool-env.txt"), dump(tools.into_iter().collect())).unwrap();
    if mode == "binary" {
        std::io::Write::write_all(&mut std::io::stdout(), b"\xff\n").unwrap();
    }
    if mode == "noisy" {
        // A valid suffix on an oversized record must not signal readiness.
        println!("\n{}{}", " ".repeat(1024 * 1024), ready_line(&token));
        // Pass a second pipe's worth of output before signalling the test.
        println!("{}", "x".repeat(1024 * 1024));
        fs::write(home.join("sent"), []).unwrap();
        wait_for_release(&home);
    }
    println!("\n{}", ready_line(&token));
    if mode == "exit-after-ready" {
        wait_for_release(&home);
        return;
    }
    if mode == "stubborn" {
        std::thread::sleep(Duration::from_secs(600));
    }
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut Vec::new());
    if mode == "flush" {
        // More than a pipe buffer, after the supervisor has closed stdin.
        std::io::Write::write_all(&mut std::io::stdout(), &vec![b'\n'; 1024 * 1024]).unwrap();
        fs::write(home.join("flushed"), []).unwrap();
    }
}

fn wait_for_release(home: &Path) {
    let marker = home.join("proceed");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while !marker.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "child was never released"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn only_a_nonempty_launch_token_marks_a_supervised_process() {
    const PROBE: &str = "REFORMED_TEST_SUPERVISOR_PROBE";
    if let Ok(expected) = std::env::var(PROBE) {
        assert_eq!(
            supervisor_token(),
            (!expected.is_empty()).then_some(expected)
        );
        return;
    }
    for token in [None, Some(""), Some("fixture")] {
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "multiplex::tests::supervisor::only_a_nonempty_launch_token_marks_a_supervised_process",
        ]);
        command.env_remove(SUPERVISOR_TOKEN_VAR);
        command.env(PROBE, token.unwrap_or_default());
        if let Some(token) = token {
            command.env(SUPERVISOR_TOKEN_VAR, token);
        }
        let result = command.output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
    }
}

/// The supervisor's environment: what its default profile's `.env` and launch put there.
fn launch_env() -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(key, _)| key == "PATH")
        .collect();
    let proxy_with_creds = format!("http://{}@proxy:3128", "canary-proxy");
    for (key, value) in [
        ("DEFAULT_SECRET", "canary-default"),
        ("TZ", "Australia/Hobart"),
        ("OPENAI_API_KEY", "canary-launch"),
        ("HTTPS_PROXY", proxy_with_creds.as_str()),
        ("NO_PROXY", "localhost"),
        ("RUST_LOG", "warn"),
    ] {
        env.push((key.into(), value.into()));
    }
    env
}

#[test]
fn relative_settings_paths_keep_their_meaning_after_changing_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = config(tmp.path(), Arc::new(no_lock));
    config.env = || vec![("HERMES_MANAGED_DIR".into(), "shared-settings".into())];
    let home = Path::new("profiles/work");
    let cmd = crate::multiplex::child::profile_command(&config, home, "t").unwrap();
    let command = cmd.as_std();
    let home = std::path::absolute(home).unwrap();
    assert_eq!(command.get_current_dir(), Some(home.as_path()));
    let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
    assert_eq!(
        env[std::ffi::OsStr::new("HERMES_HOME")],
        Some(home.as_os_str())
    );
    assert_eq!(
        env[std::ffi::OsStr::new("HERMES_MANAGED_DIR")],
        Some(std::path::absolute("shared-settings").unwrap().as_os_str())
    );
}

fn no_lock(_home: &Path) -> Option<Option<u32>> {
    None
}

fn config(root: &Path, lock_check: LockCheck) -> SupervisorConfig {
    let args = [FAKE_CHILD, "--exact", "--nocapture", "--test-threads=1"];
    let mut config = SupervisorConfig::new(
        root.to_path_buf(),
        std::env::current_exe().unwrap(),
        args.map(OsString::from).to_vec(),
        lock_check,
    );
    config.env = launch_env;
    config.poll = Duration::from_millis(50);
    config.backoff_base = Duration::from_millis(100);
    config.backoff_cap = Duration::from_millis(400);
    config.elsewhere_retry = Duration::from_millis(100);
    config.stop_grace = Duration::from_secs(10);
    config
}

/// A profile whose fake child runs in `mode`, with a `.env` holding `secret`.
fn child(root: &Path, name: &str, mode: &str, secret: &str) -> (String, PathBuf) {
    let home = profile(root, name, "", &format!("{secret}\n"));
    fs::write(home.join("mode"), mode).unwrap();
    (name.to_string(), home)
}

fn starts(home: &Path) -> usize {
    fs::read_to_string(home.join("starts"))
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

/// Polls the children's states for up to ten seconds.
async fn until(supervisor: &Supervisor, what: &str, done: impl Fn(&States) -> bool) {
    for _ in 0..200 {
        if done(&supervisor.status().children) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}: {:?}", supervisor.status());
}

type States = std::collections::BTreeMap<String, ChildState>;

#[tokio::test]
async fn graceful_shutdown_drains_the_childs_final_output() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let work = child(root, "work", "flush", "A=1");
    let flushed = work.1.join("flushed");
    let supervisor = Supervisor::start(config(root, Arc::new(no_lock)), vec![work], vec![]);
    until(&supervisor, "ready", |c| running(c, "work").is_some()).await;
    supervisor.stop().await;
    assert!(flushed.is_file());
}

#[tokio::test]
async fn persisted_status_names_this_supervisor_and_cleanup_tolerates_a_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let path = root.join(CHILDREN_FILE);
    let start = || Supervisor::start(config(root, Arc::new(no_lock)), vec![], vec![]);
    let supervisor = start();
    let saved = crate::multiplex::read_status(root).unwrap();
    assert_eq!(saved.supervisor_pid, std::process::id());
    assert_eq!(saved, supervisor.status());
    supervisor.stop().await;
    assert!(!path.exists());

    // An unrelated directory must survive a failed write and a failed remove.
    fs::create_dir(&path).unwrap();
    let supervisor = start();
    assert_eq!(supervisor.status().supervisor_pid, std::process::id());
    supervisor.stop().await;
    assert!(path.is_dir());
}

#[tokio::test]
async fn a_supervised_child_loads_project_settings_only_in_its_home() {
    let tmp = tempfile::tempdir().unwrap();
    let work = child(tmp.path(), "work", "working-dir", "A=1");
    let home = work.1.clone();
    let supervisor = Supervisor::start(config(tmp.path(), Arc::new(no_lock)), vec![work], vec![]);
    until(&supervisor, "ready", |c| running(c, "work").is_some()).await;
    supervisor.stop().await;
    assert!(home.join("in-home").is_file());
}

#[tokio::test]
async fn an_oversized_record_cannot_signal_ready_or_hide_the_next_line() {
    let tmp = tempfile::tempdir().unwrap();
    let work = child(tmp.path(), "work", "noisy", "A=1");
    let home = work.1.clone();
    let supervisor = Supervisor::start(config(tmp.path(), Arc::new(no_lock)), vec![work], vec![]);
    until(&supervisor, "output drained", |_| {
        home.join("sent").exists()
    })
    .await;
    let initial = supervisor.status();
    fs::write(home.join("proceed"), []).unwrap();
    until(&supervisor, "ready", |c| running(c, "work").is_some()).await;
    supervisor.stop().await;
    assert_eq!(initial.children["work"], ChildState::Starting);
    assert_eq!(starts(&home), 1);
}

#[tokio::test]
async fn stopping_during_restart_grace_does_not_launch_a_replacement() {
    use std::sync::atomic::AtomicUsize;
    let tmp = tempfile::tempdir().unwrap();
    let work = child(tmp.path(), "work", "stubborn", "A=1");
    let home = work.1.clone();
    let checks = Arc::new(AtomicUsize::new(0));
    let attempts = checks.clone();
    let mut cfg = config(
        tmp.path(),
        Arc::new(move |_| {
            attempts.fetch_add(1, Ordering::SeqCst);
            None
        }),
    );
    cfg.stop_grace = Duration::from_secs(1);
    let supervisor = Supervisor::start(cfg, vec![work], vec![]);
    until(&supervisor, "ready", |c| running(c, "work").is_some()).await;
    request_restart(&home).unwrap();
    until(&supervisor, "restart consumed", |_| {
        !home.join(crate::multiplex::RESTART_MARKER).exists()
    })
    .await;
    supervisor.stop().await;
    assert_eq!(checks.load(Ordering::SeqCst), 1);
    assert_eq!(starts(&home), 1);
}

#[tokio::test]
async fn a_restart_request_interrupts_crash_backoff() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let crash = child(root, "work", "crash", "A=1");
    let home = crash.1.clone();
    let mut config = config(root, Arc::new(no_lock));
    config.backoff_base = Duration::from_secs(300);
    config.backoff_cap = config.backoff_base;
    let supervisor = Supervisor::start(config, vec![crash], vec![]);
    until(&supervisor, "backoff", |c| {
        matches!(c.get("work"), Some(ChildState::Waiting { seconds: 300 }))
    })
    .await;
    fs::write(home.join("mode"), "serve").unwrap();
    request_restart(&home).unwrap();
    until(&supervisor, "requested restart", |c| {
        running(c, "work").is_some()
    })
    .await;
    assert_eq!(starts(&home), 2);
    supervisor.stop().await;
}

fn running(children: &States, name: &str) -> Option<u32> {
    match children.get(name) {
        Some(ChildState::Running { pid }) => Some(*pid),
        _ => None,
    }
}

#[test]
fn backoff_doubles_from_the_base_and_stops_at_the_cap() {
    let (base, cap) = (Duration::from_secs(1), Duration::from_secs(300));
    let waits: Vec<u64> = (0..11)
        .map(|crashes| backoff_delay(base, cap, crashes).as_secs())
        .collect();
    assert_eq!(waits, [1, 2, 4, 8, 16, 32, 64, 128, 256, 300, 300]);
    assert_eq!(backoff_delay(base, cap, u32::MAX), cap);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_canary_secret_never_reaches_another_profiles_child() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::write(
        root.join(".env"),
        "DEFAULT_SECRET=canary-default\nTZ=Australia/Hobart\n",
    )
    .unwrap();
    let alpha = child(root, "alpha", "binary", "ALPHA_SECRET=canary-alpha");
    let beta = child(root, "beta", "serve", "BETA_SECRET=canary-beta");
    let homes = [alpha.1.clone(), beta.1.clone()];
    let supervisor = Supervisor::start(config(root, Arc::new(no_lock)), vec![alpha, beta], vec![]);
    until(&supervisor, "both children", |c| {
        running(c, "alpha").is_some() && running(c, "beta").is_some()
    })
    .await;
    assert!(root.join(CHILDREN_FILE).exists());
    supervisor.stop().await;
    assert!(!root.join(CHILDREN_FILE).exists());

    for (home, own, other) in [
        (&homes[0], "canary-alpha", "canary-beta"),
        (&homes[1], "canary-beta", "canary-alpha"),
    ] {
        let env = fs::read_to_string(home.join("env.txt")).unwrap();
        assert!(env.contains(own), "{env}");
        for canary in [
            other,
            "canary-default",
            "canary-launch",
            "canary-proxy",
            "Hobart",
        ] {
            assert!(!env.contains(canary), "{canary} leaked into {env}");
        }
        assert!(
            env.contains(&format!("HERMES_HOME={}\n", home.display())),
            "{env}"
        );
        assert!(env.contains("NO_PROXY=localhost\n"), "{env}");
        assert!(env.contains(&format!("{SUPERVISOR_TOKEN_VAR}=")), "{env}");
        let tools = fs::read_to_string(home.join("tool-env.txt")).unwrap();
        assert!(!tools.contains(SUPERVISOR_TOKEN_VAR), "{tools}");
        assert!(
            !tools.contains(other) && !tools.contains("canary-default"),
            "{tools}"
        );
    }
}

/// The wait shown after each of the first two crashes, with runs counted stable after `stable`.
async fn waits_after_two_crashes(stable: Duration) -> Vec<u64> {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let crash = child(root, "crash", "crash", "A=1");
    let home = crash.1.clone();
    let mut config = config(root, Arc::new(no_lock));
    config.backoff_base = Duration::from_secs(1);
    config.backoff_cap = Duration::from_secs(4);
    config.stable_after = stable;
    let supervisor = Supervisor::start(config, vec![crash], vec![]);
    let mut waits = Vec::new();
    for run in 1..=2 {
        until(&supervisor, "a wait", |c| {
            starts(&home) == run && matches!(c.get("crash"), Some(ChildState::Waiting { .. }))
        })
        .await;
        if let Some(ChildState::Waiting { seconds }) = supervisor.status().children.get("crash") {
            waits.push(*seconds);
        }
    }
    supervisor.stop().await;
    waits
}

#[tokio::test(flavor = "multi_thread")]
async fn crashes_in_a_row_wait_longer_and_a_stable_run_starts_again_from_the_base() {
    assert_eq!(
        waits_after_two_crashes(Duration::from_secs(600)).await,
        [1, 2]
    );
    assert_eq!(waits_after_two_crashes(Duration::ZERO).await, [1, 1]);
}
