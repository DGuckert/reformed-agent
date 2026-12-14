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
