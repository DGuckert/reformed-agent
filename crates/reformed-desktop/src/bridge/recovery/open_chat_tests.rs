use super::*;
use crate::chat::{ChatEffect, SessionLifecycle};

#[test]
fn saved_session_ids_round_trip_without_relaxing_operation_ids() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("pending");
    let mut record = Interrupted {
        session_id: "20261117_130257_ddafe3".into(),
        input_id: "op-2".into(),
        gateway_epoch: Some("epoch-3".into()),
    };
    let read = |record: &Interrupted| {
        std::fs::write(&path, serde_json::to_vec(record).unwrap()).unwrap();
        Interrupted::read(&path).map(|pair| pair.unwrap().0)
    };
    assert_eq!(read(&record).unwrap(), record);
    record.session_id = "_".repeat(128);
    assert_eq!(read(&record).unwrap(), record);
    for invalid in ["", "../other", "a b", "é", &"a".repeat(129)] {
        record.session_id = invalid.into();
        assert!(read(&record).is_err());
    }
    record.session_id = "cli_notes".into();
    record.input_id = "op_2".into();
    assert!(read(&record).is_err());
    record.input_id = "op-2".into();
    record.gateway_epoch = Some("epoch_3".into());
    assert!(read(&record).is_err());
    record.gateway_epoch = None;
    assert_eq!(read(&record).unwrap(), record);
}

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
