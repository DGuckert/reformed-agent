use super::*;
use crate::chat::{ChatEffect, SessionLifecycle};

fn bridge_with_unsaved_reply(path: &Path) -> (crate::bridge::Bridge, SessionLifecycle) {
    let bridge = crate::bridge::Bridge::stopped(String::new());
    let source = {
        let mut state = bridge.state.lock().unwrap();
        let Some(ChatEffect::CreateSession { request_id, .. }) =
            state.chat.on_connected(1, "epoch".into())
        else {
            panic!("expected an opening request");
        };
        assert!(state
            .chat
            .on_session_created(1, "epoch", &request_id, Ok("previous".into())));
        state.recovery_path = Some(path.to_path_buf());
        state.record = Some(
            Interrupted {
                session_id: "previous".into(),
                input_id: "settled".into(),
                gateway_epoch: Some("epoch".into()),
            }
            .save(path)
            .unwrap(),
        );
        state
            .chat
            .restore_message(Role::Assistant, "unsaved reply".into());
        state.chat.warn_unsaved_reply(true);
        state.chat.lifecycle().clone()
    };
    (bridge, source)
}

#[test]
fn an_unseen_turn_blocks_new_sessions_before_allocating_request_ids() {
    use crate::ui::{Screen, UiAction};

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("pending");
    let (bridge, _) = bridge_with_unsaved_reply(&path);
    let mut app = crate::app::DesktopApp::new(Default::default(), false).with_bridge(bridge);
    app.state_mut().screen = Screen::Chats;
    let mut h = egui_kittest::Harness::builder()
        .allow_missing_glyphs()
        .build_eframe(move |_| app);
    for action in [
        UiAction::NewChat,
        UiAction::OpenChat("other".into()),
        UiAction::BranchChat {
            id: "other".into(),
            through: 1,
            number: 1,
            digest: "d".into(),
        },
    ] {
        let state = h.state_mut().state_mut();
        state.chats.error = None;
        state.actions.push(action);
        h.step();
        let chats = &h.state_mut().state_mut().chats;
        assert_eq!(
            chats.error,
            Some("Return to the current chat to review its last turn before opening another.")
        );
        assert!(chats.new_chat.is_none());
        assert!(chats.retries.is_empty());
        assert!(path.exists());
    }
}

#[test]
fn opening_another_chat_waits_until_the_unsaved_reply_has_been_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("pending");
    let (bridge, source) = bridge_with_unsaved_reply(&path);
    let target = serde_json::from_value(json!({
        "session_id": "next", "replay_epoch": "epoch", "last_sequence": 0,
        "message_count": 0, "running": false, "pending": [], "messages": []
    }))
    .unwrap();
    bridge.chat_for_frame(false);
    assert_eq!(
        bridge.open_chat(&source, 0, &target),
        Err("Return to the current chat to review its last turn before opening another.")
    );
    assert!(path.exists());
    let visible = bridge.chat_for_frame(true);
    assert!(visible
        .transcript
        .iter()
        .any(|message| message.content == "unsaved reply"));
    assert!(visible.last_error.unwrap().contains("was not saved"));
    assert_eq!(bridge.check_chat_switch(), Ok(()));
    assert!(bridge.open_chat(&source, 0, &target).is_ok());
    assert!(!path.exists());
    assert!(bridge.state.lock().unwrap().record.is_none());
}
