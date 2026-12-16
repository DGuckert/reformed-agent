use std::sync::atomic::AtomicBool;

use super::*;
use crate::multiplex::{park, unpark};

#[tokio::test(flavor = "multi_thread")]
async fn a_crashing_child_restarts_with_backoff_and_the_others_keep_serving() {
    assert_only_the_failed_child_restarts("crash").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_child_that_exits_after_readiness_also_restarts() {
    assert_only_the_failed_child_restarts("exit-after-ready").await;
}

async fn assert_only_the_failed_child_restarts(mode: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let crash = child(root, "crash", mode, "A=1");
    let steady = child(root, "steady", "serve", "B=2");
    let homes = [crash.1.clone(), steady.1.clone()];
    let supervisor =
        Supervisor::start(config(root, Arc::new(no_lock)), vec![crash, steady], vec![]);
    until(&supervisor, "steady to serve", |c| {
        running(c, "steady").is_some()
    })
    .await;
    let pid = running(&supervisor.status().children, "steady");
    if mode == "exit-after-ready" {
        until(&supervisor, "readiness before exit", |c| {
            running(c, "crash").is_some()
        })
        .await;
        assert_eq!(starts(&homes[0]), 1);
        fs::write(homes[0].join("proceed"), []).unwrap();
    }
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
    assert_eq!(starts(&home), 0);
    held.store(false, Ordering::SeqCst);
    until(&supervisor, "the start", |c| running(c, "solo").is_some()).await;
    assert_eq!(starts(&home), 1);
    supervisor.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_cannot_take_the_default_gateways_bot() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let work = child(root, "work", "serve", "A=1");
    let home = work.1.clone();
    let mut default = hermes_config::config::GatewayConfig::default();
    default.platforms.insert(
        "telegram".into(),
        hermes_config::PlatformConfig {
            enabled: true,
            token: Some("shared".into()),
            ..Default::default()
        },
    );
    let mut launch = config(root, Arc::new(no_lock));
    let set = crate::multiplex::profiles_to_serve(root).unwrap();
    assert!(launch.admit_profiles(&set, &default).is_empty());
    let supervisor = Supervisor::start(launch, vec![work], vec![]);
    until(&supervisor, "first launch", |c| {
        running(c, "work").is_some()
    })
    .await;
    fs::write(
        home.join("gateway.json"),
        r#"{"platforms":{"telegram":{"enabled":true,"token":"shared"}}}"#,
    )
    .unwrap();
    request_restart(&home).unwrap();
    until(&supervisor, "conflicting settings", |c| {
        matches!(c.get("work"), Some(ChildState::Held { .. }))
    })
    .await;
    supervisor.stop().await;
    assert_eq!(starts(&home), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn replacement_checks_the_running_siblings_original_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let work = child(root, "work", "serve", "A=1");
    let other = child(root, "other", "serve", "A=1");
    let home = work.1.clone();
    let sibling = other.1.clone();
    let set_bot = |dir: &Path, id: &str| {
        let settings = format!("platforms: {{telegram: {{enabled: true, token: {id}}}}}");
        fs::write(dir.join("cli-config.yaml"), settings).unwrap();
    };
    set_bot(&home, "one");
    set_bot(&sibling, "two");
    let supervisor = Supervisor::start(config(root, Arc::new(no_lock)), vec![work, other], vec![]);
    until(&supervisor, "both children", |c| {
        running(c, "work").is_some() && running(c, "other").is_some()
    })
    .await;
    let owner = running(&supervisor.status().children, "other");
    // An edit on disk does not change the settings of the running sibling.
    set_bot(&sibling, "three");
    set_bot(&home, "two");
    request_restart(&home).unwrap();
    until(&supervisor, "replacement decision", |c| {
        matches!(c.get("work"), Some(ChildState::Held { .. })) || starts(&home) > 1
    })
    .await;
    let states = supervisor.status().children;
    supervisor.stop().await;
    assert_eq!(starts(&home), 1);
    assert!(matches!(states["work"], ChildState::Held { .. }));
    assert_eq!(running(&states, "other"), owner);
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
    until(&supervisor, "the parked restart to be consumed", |_| {
        !homes[0].join(crate::multiplex::RESTART_MARKER).exists()
    })
    .await;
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
    let config = SupervisorConfig::new(
        root.to_path_buf(),
        root.join("no-such-program"),
        vec![],
        Arc::new(no_lock),
    );
    let supervisor = Supervisor::start(config, vec![work], vec![]);
    until(
        &supervisor,
        "backoff after a retry",
        |c| matches!(c.get("work"), Some(ChildState::Waiting { seconds }) if *seconds >= 2),
    )
    .await;
    supervisor.stop().await;
}
