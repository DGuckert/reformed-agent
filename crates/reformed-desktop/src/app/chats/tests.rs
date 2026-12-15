use super::*;
use crate::bridge::Bridge;

/// A window on the chat browser whose engine has stopped, though its last
/// snapshot still shows a ready chat.
fn browsing() -> DesktopApp {
    let mut app = DesktopApp::new(Default::default(), false)
        .with_bridge(Bridge::stopped("stopped for the test".into()));
    app.state.screen = Screen::Chats;
    app.state.chat.as_mut().unwrap().lifecycle = SessionLifecycle::Ready {
        run: 1,
        session_id: "open".into(),
        epoch: "era".into(),
    };
    app
}

#[test]
fn an_action_the_chat_browser_does_not_send_is_ignored() {
    let mut app = browsing();
    app.request_chat(UiAction::Reconnect);
    assert!(app.chat_request.is_none());
    assert!(!app.state.chats.busy);
    assert_eq!(app.state.chats.error, None);
}

#[test]
fn a_request_without_an_engine_connection_says_to_reconnect() {
    let mut app = browsing();
    app.request_chat(UiAction::ListChats(0));
    assert!(app.chat_request.is_none());
    assert!(!app.state.chats.busy);
    assert_eq!(
        app.state.chats.error,
        Some("The engine disconnected. Reconnect and try again.")
    );
}

#[test]
fn an_oversized_saved_chat_has_a_specific_message() {
    let mut app = browsing();
    let action = UiAction::OpenChat("other".into());
    let error = |message: &str| crate::client::Error::Rpc {
        code: 4001,
        message: message.into(),
    };
    assert_eq!(
        app.chat_reply_error(&action, error("saved_chat_too_large")),
        "This saved chat is too large to open here."
    );
    assert_eq!(
        app.chat_reply_error(&action, error("invalid_params")),
        "Could not load the chat. Refresh and try again."
    );
}

#[test]
fn advancing_pending_refreshes_start_and_new_chat_clears_retry_key() {
    let (client, _events) = crate::client::Client::new(|| {});
    let rx1 = client.request::<serde_json::Value>("test", serde_json::Value::Null);
    let rx2 = client.request::<serde_json::Value>("test", serde_json::Value::Null);
    let old = Instant::now()
        .checked_sub(std::time::Duration::from_secs(60))
        .unwrap_or_else(Instant::now);
    let pending = Pending {
        action: UiAction::NewChat,
        phase: Phase::Action,
        instance: None,
        message_query: None,
        source: SessionLifecycle::Disconnected,
        last_seq: 0,
        started: old,
        reply: rx1,
    };
    let next = advance_pending(pending, Phase::Cursor("s1".into()), rx2);
    assert!(next.started.elapsed() < std::time::Duration::from_secs(5));

    let mut chats = crate::ui::chats::Chats::default();
    chats.new_chat = Some("idem-key".into());
    clear_completed_action(&mut chats, UiAction::NewChat);
    assert!(chats.new_chat.is_none());
}

#[test]
fn opening_a_chat_with_a_nonempty_draft_is_refused_even_when_idle_and_ready() {
    let mut app = browsing();
    app.state.composer = "unsent draft".into();
    app.request_chat(UiAction::OpenChat("other".into()));
    assert_eq!(
        app.state.chats.error,
        Some("Finish the current turn and clear your draft first.")
    );
}

#[test]
fn opening_a_chat_is_refused_while_defaults_updating_or_turn_submitting() {
    let mut updating = browsing();
    updating.state.chat.as_mut().unwrap().defaults.updating = true;
    updating.request_chat(UiAction::OpenChat("other".into()));
    assert_eq!(
        updating.state.chats.error,
        Some("Finish the current turn and clear your draft first.")
    );
    assert!(updating.chat_request.is_none());

    let mut submitting = browsing();
    submitting.state.chat.as_mut().unwrap().submit = crate::chat::SubmitState::Submitting {
        op_id: "op-1".into(),
        run: 1,
        session_id: "s1".into(),
        epoch: "e1".into(),
        prompt: "hi".into(),
    };
    submitting.request_chat(UiAction::OpenChat("other".into()));
    assert_eq!(
        submitting.state.chats.error,
        Some("Finish the current turn and clear your draft first.")
    );
    assert!(submitting.chat_request.is_none());
}

#[test]
fn branch_reply_rejects_empty_or_self_child_session_id() {
    let (client, _events) = crate::client::Client::new(|| {});
    for bad_child in ["", "parent-1"] {
        let mut app = browsing();
        let pending = Pending {
            action: UiAction::BranchChat {
                id: "parent-1".into(),
                through: 1,
                number: 1,
                digest: "d".into(),
            },
            phase: Phase::Action,
            instance: None,
            message_query: None,
            source: SessionLifecycle::Disconnected,
            last_seq: 0,
            started: Instant::now(),
            reply: client.request::<serde_json::Value>("test", serde_json::Value::Null),
        };
        let err = app
            .apply_chat_reply(
                pending,
                json!({"branched_session_id": bad_child, "session_instance": "inst-1"}),
            )
            .unwrap_err();
        assert_eq!(
            err,
            "The engine did not confirm the new chat. Check All chats."
        );
    }
}
