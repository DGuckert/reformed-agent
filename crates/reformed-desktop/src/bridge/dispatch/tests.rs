use super::*;
use crate::bridge::{BridgeState, Status};
use crate::client::{Client, Options};

#[test]
fn extract_model_options_handles_missing_providers_and_missing_models() {
    assert!(extract_model_options(&json!({})).is_empty());
    assert_eq!(
        extract_model_options(&json!({
            "providers": [
                { "slug": "openai" },
                { "slug": "", "models": ["raw-model"] }
            ]
        })),
        vec!["raw-model"]
    );
}

#[test]
fn unreadable_recovery_blocks_opening_and_ignores_a_late_creation() {
    let home = tempfile::tempdir().unwrap();
    let mut state = BridgeState::new(Status::Starting, 4);
    state.active_run = 1;
    state.recovery_path = Some(home.path().to_owned());
    let Some(ChatEffect::CreateSession { request_id, .. }) =
        state.chat.on_connected(1, "ep".into())
    else {
        panic!("expected an opening request");
    };
    let dispatcher = Dispatcher {
        state: Arc::new(Mutex::new(state)),
        client: Arc::new(Mutex::new(None)),
        wake: Arc::new(|| {}),
        waiters: Arc::new(Mutex::new(Vec::new())),
    };
    let (client, _events) = Client::with_options(Options::default(), || {});
    dispatcher
        .spawn_create_session(client, 1, "ep".into(), request_id.clone())
        .join()
        .unwrap();
    let mut state = dispatcher.state.lock().unwrap();
    assert!(matches!(
        state.chat.lifecycle(),
        SessionLifecycle::Disconnected
    ));
    assert!(state
        .chat
        .last_error()
        .unwrap()
        .contains("A tool may already have run"));
    assert!(state
        .finish_open(
            Ok(Open::Created("late".into())),
            1,
            "ep".into(),
            &request_id
        )
        .is_none());
    assert!(state.chat.session_id().is_none());
}

#[test]
fn defaults_update_waiter_exits_quietly_when_shutting_down() {
    let state = Arc::new(Mutex::new(BridgeState::new(Status::Starting, 4)));
    state.lock().unwrap().shutting_down = true;
    let dispatcher = Dispatcher {
        state,
        client: Arc::new(Mutex::new(None)),
        wake: Arc::new(|| {}),
        waiters: Arc::new(Mutex::new(Vec::new())),
    };
    let (client, _events) = Client::with_options(Options::default(), || {});
    dispatcher
        .spawn_update_defaults(
            client,
            1,
            "s-1".into(),
            0,
            SessionDefaultsPatch::set_effort(None),
        )
        .join()
        .unwrap();
}
