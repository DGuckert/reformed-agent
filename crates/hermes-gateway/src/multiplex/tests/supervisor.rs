use std::ffi::OsString;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::multiplex::{
    backoff_delay, park, ready_line, request_restart, supervisor_token, unpark, ChildState,
    LockCheck, Supervisor, SupervisorConfig, CHILDREN_FILE, SUPERVISOR_TOKEN_VAR,
};

/// The test the supervisor runs as its child gateway.
const FAKE_CHILD: &str = "multiplex::tests::supervisor::fake_child";

/// Not a test of its own: the child gateway these tests supervise, run as this test binary with
/// only this test selected. Its home's `mode` file picks what it does: `crash` exits at once,
/// `stubborn` ignores its closed stdin, anything else serves until stdin closes. Each start adds
/// a line to `starts`, and it writes its environment after loading its own configuration, and
/// the environment its tools would get. Run any other way, it does nothing.
#[test]
fn fake_child() {
    let Some(token) = supervisor_token() else {
        return;
    };
    let home = PathBuf::from(std::env::var_os("HERMES_HOME").expect("HERMES_HOME is set"));
    let mut starts = fs::read_to_string(home.join("starts")).unwrap_or_default();
    starts.push_str("start\n");
    fs::write(home.join("starts"), starts).unwrap();
    let mode = fs::read_to_string(home.join("mode")).unwrap_or_default();
    if mode == "crash" {
        std::process::exit(3);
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
    println!("\n{}", ready_line(&token));
    if mode == "stubborn" {
        std::thread::sleep(Duration::from_secs(600));
    }
    let _ = std::io::Read::read_to_end(&mut std::io::stdin(), &mut Vec::new());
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

/// Waits up to a minute for `done`, which is given the children's states.
async fn until(supervisor: &Supervisor, what: &str, done: impl Fn(&States) -> bool) {
    for _ in 0..1200 {
        if done(&supervisor.status().children) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}: {:?}", supervisor.status());
}

type States = std::collections::BTreeMap<String, ChildState>;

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
    let alpha = child(root, "alpha", "serve", "ALPHA_SECRET=canary-alpha");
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

#[tokio::test(flavor = "multi_thread")]
async fn a_crashing_child_restarts_with_backoff_and_the_others_keep_serving() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let crash = child(root, "crash", "crash", "A=1");
    let steady = child(root, "steady", "serve", "B=2");
    let homes = [crash.1.clone(), steady.1.clone()];
    let supervisor =
        Supervisor::start(config(root, Arc::new(no_lock)), vec![crash, steady], vec![]);
    until(&supervisor, "steady to serve", |c| {
        running(c, "steady").is_some()
    })
    .await;
    let pid = running(&supervisor.status().children, "steady");
    for _ in 0..1200 {
        if starts(&homes[0]) >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(starts(&homes[0]) >= 3);
    assert_eq!(running(&supervisor.status().children, "steady"), pid);
    assert_eq!(starts(&homes[1]), 1);
    supervisor.stop().await;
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

#[tokio::test(flavor = "multi_thread")]
async fn a_profile_whose_lock_another_gateway_holds_is_skipped_until_it_is_free() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let solo = child(root, "solo", "serve", "A=1");
    let home = solo.1.clone();
    let held = Arc::new(AtomicBool::new(true));
    let lock_held = held.clone();
    let lock: LockCheck =
        Arc::new(move |_: &Path| lock_held.load(Ordering::SeqCst).then_some(Some(4242)));
    let supervisor = Supervisor::start(config(root, lock), vec![solo], vec![]);
    until(&supervisor, "the skip", |c| {
        c.get("solo") == Some(&ChildState::Elsewhere { pid: Some(4242) })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(starts(&home), 0);
    held.store(false, Ordering::SeqCst);
    until(&supervisor, "the start", |c| running(c, "solo").is_some()).await;
    assert_eq!(starts(&home), 1);
    supervisor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn park_unpark_and_restart_act_on_one_child_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let (work, other) = (
        child(root, "work", "serve", "A=1"),
        child(root, "other", "serve", "B=2"),
    );
    let homes = [work.1.clone(), other.1.clone()];
    let supervisor = Supervisor::start(config(root, Arc::new(no_lock)), vec![work, other], vec![]);
    let both = |c: &States| running(c, "work").is_some() && running(c, "other").is_some();
    until(&supervisor, "both children", both).await;
    let other_pid = running(&supervisor.status().children, "other");

    park(&homes[0]).unwrap();
    until(&supervisor, "the park", |c| {
        c.get("work") == Some(&ChildState::Parked)
    })
    .await;
    request_restart(&homes[0]).unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(starts(&homes[0]), 1);
    assert!(unpark(&homes[0]).unwrap());
    until(&supervisor, "the unpark", |c| running(c, "work").is_some()).await;
    assert_eq!(starts(&homes[0]), 2);

    request_restart(&homes[0]).unwrap();
    until(&supervisor, "the restart", |c| {
        starts(&homes[0]) == 3 && both(c)
    })
    .await;
    assert_eq!(running(&supervisor.status().children, "other"), other_pid);
    assert_eq!(starts(&homes[1]), 1);
    supervisor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_ignores_its_closed_stdin_is_killed_and_held_profiles_never_start() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let stubborn = child(root, "stubborn", "stubborn", "A=1");
    let mut config = config(root, Arc::new(no_lock));
    config.stop_grace = Duration::from_millis(200);
    let held = vec![("twin".to_string(), "shares a bot credential".to_string())];
    let supervisor = Supervisor::start(config, vec![stubborn], held);
    until(&supervisor, "the child", |c| {
        running(c, "stubborn").is_some()
    })
    .await;
    let twin = supervisor.status().children.get("twin").cloned();
    assert_eq!(
        twin,
        Some(ChildState::Held {
            reason: "shares a bot credential".into()
        })
    );
    tokio::time::timeout(Duration::from_secs(30), supervisor.stop())
        .await
        .expect("the stubborn child is killed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_cannot_start_waits_and_tries_again() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let work = child(root, "work", "serve", "A=1");
    let mut config = config(root, Arc::new(no_lock));
    config.program = root.join("no-such-program");
    let supervisor = Supervisor::start(config, vec![work], vec![]);
    until(&supervisor, "the wait", |c| {
        matches!(c.get("work"), Some(ChildState::Waiting { .. }))
    })
    .await;
    supervisor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_child_kills_descendant_process_tree() {
    #[cfg(unix)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![
            OsString::from("-c"),
            OsString::from("sleep 30 & echo $!; wait"),
        ],
    );
    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("cmd"),
        vec![
            OsString::from("/C"),
            OsString::from("ping -n 30 127.0.0.1 >nul"),
        ],
    );
    #[cfg(windows)]
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    #[cfg(not(windows))]
    let env = vec![];
    let mut cmd = crate::multiplex::child::child_command(prog, &args, env);
    let (mut child, tree) =
        hermes_environments::local::process_tree::spawn(&mut cmd).expect("spawn test child");
    let stdin = child.stdin.take();
    #[cfg(unix)]
    let grandchild: i32 = {
        use tokio::io::AsyncBufReadExt;
        let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
        lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .trim()
            .parse()
            .unwrap()
    };
    crate::multiplex::supervisor::stop_child(child, stdin, tree, Duration::from_millis(50)).await;
    #[cfg(unix)]
    {
        tokio::time::sleep(Duration::from_millis(100)).await;
        // SAFETY: signal 0 probes whether the grandchild pid still exists.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_ne!(unsafe { libc::kill(grandchild, 0) }, 0);
    }
}

fn assert_pid_dead(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 probes whether the grandchild pid still exists.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_ne!(unsafe { libc::kill(pid as i32, 0) }, 0);
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&status.stdout);
        assert!(!out.contains(&pid.to_string()), "pid {pid} survived: {out}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_child_kills_descendant_after_graceful_exit() {
    use tokio::io::AsyncBufReadExt;
    #[cfg(unix)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("sh"),
        vec![
            OsString::from("-c"),
            OsString::from("sleep 30 >/dev/null 2>&1 & echo $!; cat >/dev/null"),
        ],
    );
    #[cfg(windows)]
    let (prog, args): (&Path, Vec<OsString>) = (
        Path::new("powershell"),
        vec![
            OsString::from("-NoProfile"),
            OsString::from("-Command"),
            OsString::from(
                "$p = Start-Process -PassThru -WindowStyle Hidden cmd -ArgumentList '/C ping -n 30 127.0.0.1 >nul'; Write-Output $p.Id; [Console]::In.ReadToEnd() | Out-Null",
            ),
        ],
    );
    #[cfg(windows)]
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    #[cfg(not(windows))]
    let env = vec![];
    let mut cmd = crate::multiplex::child::child_command(prog, &args, env);
    let (mut child, tree) =
        hermes_environments::local::process_tree::spawn(&mut cmd).expect("spawn graceful child");
    let stdin = child.stdin.take();
    let mut lines = tokio::io::BufReader::new(child.stdout.take().unwrap()).lines();
    let grandchild: u32 = lines
        .next_line()
        .await
        .unwrap()
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    crate::multiplex::supervisor::stop_child(child, stdin, tree, Duration::from_secs(10)).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_pid_dead(grandchild);
}
