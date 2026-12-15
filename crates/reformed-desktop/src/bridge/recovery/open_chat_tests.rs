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
    assert!(bridge.open_chat(&source, 0, &target).is_ok());
    assert!(!path.exists());
    assert!(bridge.state.lock().unwrap().record.is_none());
}
