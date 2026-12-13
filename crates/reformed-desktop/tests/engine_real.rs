//! The supervisor against the real engine, when the workspace build has made it: the version
//! match, the ready line and the address are the real ones, and the engine stops with the app.

use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::{kittest::Queryable, Harness};
use reformed_desktop::app::DesktopApp;
use reformed_desktop::engine::{Config, EngineState, Supervisor};

/// `reformed`, beside the test's own target folder; None when only this crate was built.
fn built_engine() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let debug = exe.parent()?.parent()?;
    let suffix = std::env::consts::EXE_SUFFIX;
    let engine = debug.join(format!("reformed{suffix}"));
    engine.is_file().then_some(engine)
}

#[test]
fn the_real_engine_runs_under_the_supervisor_and_ends_with_it() {
    let Some(engine) = built_engine() else {
        // CI that builds the workspace sets this, so a missing engine fails rather than skips.
        assert!(
            std::env::var_os("REFORMED_TEST_REQUIRE_ENGINE").is_none(),
            "the reformed binary is not built"
        );
        eprintln!("skipped: the reformed binary is not built (build the workspace)");
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::new(engine, home.path().to_owned());
    config.ready_deadline = Duration::from_secs(120);
    config.probe_deadline = Duration::from_secs(120);
    config.extra_env = std::env::vars_os()
        .filter(|(name, _)| name == "LLVM_PROFILE_FILE")
        .collect();
    let (tx, states) = channel();
    let supervisor = Supervisor::start(
        config,
        Arc::new(move |state: &EngineState| {
            let _ = tx.send(state.clone());
        }),
    );
    let end = Instant::now() + Duration::from_secs(180);
    let endpoint = loop {
        let left = end.saturating_duration_since(Instant::now());
        match states.recv_timeout(left).expect("the engine did not start") {
            EngineState::Running(endpoint) => break endpoint,
            EngineState::Starting => {}
            other => panic!("unexpected state: {}", other.message()),
        }
    };
    assert!(endpoint.addr.ip().is_loopback());
    TcpStream::connect_timeout(&endpoint.addr, Duration::from_secs(5)).expect("it listens");
    drop(supervisor);
    let closed = (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        TcpStream::connect_timeout(&endpoint.addr, Duration::from_millis(200)).is_err()
    });
    assert!(
        closed,
        "the engine still listens after the supervisor was dropped"
    );
}

/// A window owns its bridge. Stop it after the fake tool has made its one visible
/// change and the model has received that result, but before the final answer.
#[test]
fn closing_during_a_tool_turn_recovers_the_same_session_without_resending() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{routing::post, Json, Router};
    use reformed_desktop::bridge::Bridge;
    use reformed_desktop::chat::{Role, SessionLifecycle, SubmitState};
    use serde_json::{json, Value};

    let Some(engine) = built_engine() else {
        assert!(std::env::var_os("REFORMED_TEST_REQUIRE_ENGINE").is_none());
        eprintln!("skipped: build the workspace to run the child engine");
        return;
    };
    let home = tempfile::Builder::new()
        .prefix("Fictional green session ")
        .tempdir()
        .unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let initial = Arc::new(AtomicUsize::new(0));
    let continuations = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let (latched, latch) = channel();
    let addr = runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let workdir = home.path().to_owned();
        let initial = initial.clone();
        let continuations = continuations.clone();
        let release = release.clone();
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let workdir = workdir.clone();
                let (initial, continuations) = (initial.clone(), continuations.clone());
                let (latched, release) = (latched.clone(), release.clone());
                async move {
                    let messages = body["messages"].as_array().unwrap();
                    assert!(messages.iter().any(|m| m["role"] == "user"
                        && m["content"].to_string().contains("Cedar lantern 8129")));
                    let (delta, finish) = if messages
                        .iter()
                        .any(|m| m["role"] == "tool" && m["tool_call_id"] == "call_marker")
                    {
                        continuations.fetch_add(1, Ordering::SeqCst);
                        latched.send(()).unwrap();
                        release.notified().await;
                        (json!({"content":"Fictional lighthouse complete"}), "stop")
                    } else {
                        initial.fetch_add(1, Ordering::SeqCst);
                        let args =
                            json!({"command":"echo marker-8129 >> effect.txt","workdir":workdir});
                        (
                            json!({"tool_calls":[{"index":0,"id":"call_marker","type":"function",
                        "function":{"name":"terminal","arguments":args.to_string()}}]}),
                            "tool_calls",
                        )
                    };
                    let chunk = |delta: Value, reason: Option<&str>| {
                        json!({
                            "id":"c","model":"mock-model","object":"chat.completion.chunk",
                            "choices":[{"index":0,"delta":delta,"finish_reason":reason}]
                        })
                    };
                    let sse = format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        chunk(delta, None),
                        chunk(json!({}), Some(finish))
                    );
                    ([("content-type", "text/event-stream")], sse)
                }
            }),
        );
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    });
    std::fs::write(
        home.path().join("config.yaml"),
        format!(
            "model:\n  default: mock-model\n  provider: mock\nproviders:\n  mock:\n    \
         api: http://{addr}/v1\n    name: Mock\n    api_mode: chat_completions\n    \
         key_env: DESKTOP_CLIENT_TEST_KEY\n    models:\n      mock-model: {{}}\n"
        ),
    )
    .unwrap();
    let open = || {
        let mut config = Config::new(engine.clone(), home.path().to_owned());
        config.ready_deadline = Duration::from_secs(120);
        config.probe_deadline = Duration::from_secs(120);
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
        ] {
            config.extra_env.push((key.into(), home.path().into()));
        }
        config
            .extra_env
            .push(("NO_PROXY".into(), "127.0.0.1,localhost".into()));
        let b = Bridge::start(config, Arc::new(|| {}));
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let chat = b.chat_snapshot();
            if let SessionLifecycle::Ready {
                session_id, epoch, ..
            } = chat.lifecycle
            {
                return (b, session_id, epoch);
            }
            assert!(
                Instant::now() < deadline && chat.last_error.is_none(),
                "gateway: {:?}, chat: {:?}",
                b.status(),
                chat.last_error
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    };
    let counts = || {
        let bytes = std::fs::read(home.path().join("effect.txt")).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).replace('\0', "");
        (
            initial.load(Ordering::SeqCst),
            continuations.load(Ordering::SeqCst),
            text.matches("marker-8129").count(),
        )
    };
    let (bridge, session, epoch) = open();
    let mut window = desktop_window(bridge);
    window.state_mut().state_mut().composer = "Cedar lantern 8129".into();
    window.step();
    window.get_by_label("Send").click();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut reached = false;
    let (input_id, admission) = loop {
        window.step();
        let chat = window.state_mut().state_mut().chat.as_ref().unwrap();
        reached |= latch.try_recv().is_ok();
        if let SubmitState::Streaming {
            op_id,
            admission_id: Some(id),
            ..
        } = &chat.submit
        {
            if reached {
                break (op_id.clone(), id.clone());
            }
        }
        assert!(
            Instant::now() < deadline
                && chat.last_error.is_none()
                && !matches!(chat.submit, SubmitState::Failed { .. }),
            "no continuation: {chat:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(home.path().join("desktop_admissions.db").is_file());
    eprintln!("latched session {session}, counts {:?}", counts());
    assert_eq!(counts(), (1, 1, 1));
    let marker = home.path().join("desktop-interrupted.json");
    std::fs::create_dir(&marker).unwrap();
    assert!(
        request_close(&mut window),
        "must veto a close that cannot record the turn"
    );
    window.run();
    window.get_by_label("Keep open").click();
    window.run();
    std::fs::remove_dir(&marker).unwrap();
    assert!(!request_close(&mut window));
    let recorded: Value = serde_json::from_slice(&std::fs::read(&marker).unwrap()).unwrap();
    assert_eq!(recorded, json!({"session_id":session, "input_id":input_id}));
    drop(window);
    for i in 1..=2 {
        let (bridge, restored, new_epoch) = open();
        if i == 1 {
            release.notify_one();
        }
        let chat = bridge.chat_snapshot();
        eprintln!(
            "reopen {i}: {restored}, counts {:?}, state {:?}",
            counts(),
            chat.submit
        );
        assert_ne!(epoch, new_epoch);
        assert_eq!(restored, session);
        assert_eq!(
            chat.transcript
                .iter()
                .filter(|m| m.role == Role::User && m.content.contains("Cedar lantern 8129"))
                .count(),
            1
        );
        let SubmitState::Uncertain {
            op_id,
            admission_id,
            ..
        } = chat.submit.clone()
        else {
            panic!("expected uncertainty after interruption");
        };
        assert_eq!(op_id, input_id);
        assert_eq!(admission_id.as_ref(), Some(&admission));
        assert!(!chat.can_submit());
        let mut window = desktop_window(bridge);
        window.get_by_label("You: Cedar lantern 8129");
        assert!(window
            .query_by_label_contains("tool may already have run")
            .is_some());
        assert!(window.state_mut().state_mut().composer.is_empty());
        if i == 2 {
            window.get_by_label("Dismiss").click();
            window.run();
            assert!(window
                .state_mut()
                .state_mut()
                .chat
                .as_ref()
                .unwrap()
                .can_submit());
        }
        assert!(!request_close(&mut window));
        assert_eq!(counts(), (1, 1, 1));
    }
    let (_fresh, new_session, _) = open();
    assert_ne!(new_session, session);
    assert_eq!(counts(), (1, 1, 1));
}

fn desktop_window(bridge: reformed_desktop::bridge::Bridge) -> Harness<'static, DesktopApp> {
    let bridge = std::cell::RefCell::new(Some(bridge));
    let mut window = Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |cc| {
            DesktopApp::new(reformed_desktop::ui::setup(&cc.egui_ctx, None), false)
                .with_bridge(bridge.borrow_mut().take().unwrap())
        });
    window.step();
    window
}

fn request_close(window: &mut Harness<'_, DesktopApp>) -> bool {
    use eframe::egui::{ViewportCommand, ViewportEvent, ViewportId};
    window
        .input_mut()
        .viewports
        .entry(ViewportId::ROOT)
        .or_default()
        .events
        .push(ViewportEvent::Close);
    window.step();
    window.output().viewport_output[&ViewportId::ROOT]
        .commands
        .iter()
        .any(|c| matches!(c, ViewportCommand::CancelClose))
}
