use super::*;
use crate::chat::{ChatMessage, ChatState, MessageStatus};
use crate::ui::{self, AppState, UiAction};
use egui_kittest::{kittest::Queryable, Harness};
use serde_json::json;

fn state() -> (AppState, oneshot::Sender<Option<(Role, String)>>) {
    let mut chat = ChatState::new().snapshot();
    chat.lifecycle = SessionLifecycle::Ready {
        run: 2,
        epoch: "epoch".into(),
        session_id: "a".into(),
    };
    chat.last_seq = 7;
    let (send, receive) = oneshot::channel();
    let mut state = AppState {
        chat: Some(chat),
        ..Default::default()
    };
    state.chats.found = Some(SavedMatch {
        run: 2,
        epoch: "epoch".into(),
        session_id: "a".into(),
        seq: 7,
        pending: Some(receive),
        passage: None,
        opened: false,
        shown: false,
    });
    (state, send)
}

#[test]
fn only_a_current_message_result_can_start_the_lookup() {
    let mut chats = Chats {
        search_messages: true,
        query: "ferry".into(),
        ..Default::default()
    };
    chats.page.search_messages = Some(true);
    chats.page.sessions.push(
        serde_json::from_value(json!({
            "id":"a","session_instance":"instance","title":"A","source":"desktop",
            "updated_at":1,"preview":"","message_match":true
        }))
        .unwrap(),
    );
    let saved = || {
        serde_json::from_value(json!({
            "session_id":"a","replay_epoch":"epoch","last_sequence":7,
            "running":false,"pending":[],"message_count":0,"messages":[]
        }))
        .unwrap()
    };
    let source = state().0.chat.unwrap().lifecycle;
    for (instance, query) in [
        (Some("old"), "ferry"),
        (None, "ferry"),
        (Some("instance"), "bus"),
    ] {
        assert!(chats
            .opened_match(&source, saved(), 7, instance, query.into())
            .is_none());
    }
    assert!(chats
        .opened_match(
            &SessionLifecycle::Disconnected,
            saved(),
            7,
            Some("instance"),
            "ferry".into()
        )
        .is_none());
    let eligible = |c: &Chats| c.message_query(&c.page.sessions[0]).is_some();
    assert!(eligible(&chats));
    chats.page.sessions[0].message_match = false;
    assert!(!eligible(&chats));
    chats.page.sessions[0].message_match = true;
    chats.page.search_messages = None;
    assert!(!eligible(&chats));
    chats.page.search_messages = Some(true);
    chats.query.clear();
    assert!(!eligible(&chats));
}

#[test]
fn replay_and_changed_context_cannot_reveal_an_earlier_result() {
    let (mut state, _) = state();
    let chat = state.chat.as_mut().unwrap();
    let found = state.chats.found.as_mut().unwrap();
    assert!(found.is_current(chat));
    for (run, epoch, session_id) in [(1, "epoch", "a"), (2, "old", "a"), (2, "epoch", "b")] {
        chat.lifecycle = SessionLifecycle::Ready {
            run,
            epoch: epoch.into(),
            session_id: session_id.into(),
        };
        assert!(!found.is_current(chat));
    }
    chat.lifecycle = SessionLifecycle::Replaying {
        run: 2,
        epoch: "epoch".into(),
        session_id: "a".into(),
        request_id: "r".into(),
    };
    assert!(found.is_current(chat));
    found.opened = true;
    assert!(!found.is_current(chat));
    found.opened = false;
    chat.last_seq += 1;
    assert!(!found.is_current(chat));
    chat.last_seq -= 1;
    chat.submit = SubmitState::Failed {
        reason: "retry".into(),
    };
    assert!(!found.is_current(chat));
    chat.lifecycle = SessionLifecycle::Disconnected;
    assert!(!found.is_current(chat));
}

#[test]
fn a_late_worker_cannot_restore_a_result_after_submit_or_reconnect() {
    for action in [
        UiAction::Submit("next".into()),
        UiAction::Reconnect,
        UiAction::RestartEngine,
    ] {
        let (mut state, send) = state();
        state.actions.push(action.clone());
        assert_eq!(state.take_actions(), [action]);
        assert!(state.chats.found.is_none());
        assert!(send.send(Some((Role::User, "late".into()))).is_err());
    }
}

#[test]
fn wait_for_replay_then_explain_an_unavailable_result() {
    let (mut state, send) = state();
    let chat = state.chat.as_mut().unwrap();
    let ready = chat.lifecycle.clone();
    chat.lifecycle = SessionLifecycle::Replaying {
        run: 2,
        epoch: "epoch".into(),
        session_id: "a".into(),
        request_id: "r".into(),
    };
    let mut h = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    h.run();
    assert!(h.query_by_label("Show match").is_none());
    h.state_mut().chat.as_mut().unwrap().lifecycle = ready;
    h.run();
    drop(send);
    h.get_by_label("Show match").click();
    h.run();
    h.get_by_label("This match is no longer available.");
}

#[test]
fn the_result_is_hidden_and_the_composer_survives_a_constrained_window() {
    let (mut state, send) = state();
    state.chat.as_mut().unwrap().transcript = (0..200)
        .map(|id| ChatMessage {
            id: id.to_string(),
            role: Role::Assistant,
            content: format!("Reply {id}"),
            status: MessageStatus::Complete,
            tools: Vec::new(),
        })
        .collect();
    let mut h = Harness::builder()
        .with_size(egui::vec2(400.0, 300.0))
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    h.run();
    let bottom = h.get_by_label("Show match").rect().max.y;
    h.get_by_label("Show match").click();
    h.step();
    h.step();
    let result = "This passage should stay out of logs";
    assert!(h.query_by_label(result).is_none());
    send.send(Some((Role::User, result.into()))).unwrap();
    h.run();
    let rect = h.get_by_label(result).rect();
    assert!(rect.min.y >= 0.0 && rect.max.y <= bottom + 1.0, "{rect:?}");
    assert!(!format!("{:?}", h.state_mut().chats).contains(result));
    let draft = "a\nb\nc\nd\ne\nf";
    h.state_mut().composer = draft.into();
    h.run();
    let send = h.get_by_label("Send").rect();
    assert!(send.min.y >= 0.0 && send.max.y <= 300.0, "{send:?}");
    assert_eq!(h.state_mut().composer, draft);
    h.state_mut().chat.as_mut().unwrap().lifecycle = SessionLifecycle::Disconnected;
    h.run();
    assert!(h.state_mut().chats.found.is_none());
    assert!(h.query_by_label(result).is_none());
}

#[test]
fn a_pending_result_is_polled_whilst_its_spinner_is_out_of_view() {
    let (mut state, _worker) = state();
    let found = state.chats.found.as_mut().unwrap();
    found.opened = true;
    found.shown = true;
    let mut h = Harness::builder()
        .with_size(egui::vec2(200.0, 60.0))
        .allow_missing_glyphs()
        .build_ui_state(
            |ui, state: &mut AppState| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.add_space(500.0);
                    state.chats.show_match(ui, state.chat.as_ref());
                });
            },
            state,
        );
    h.run_steps(5);
    assert!(h.ctx.has_requested_repaint());
}

#[test]
fn scroll_triggers_cover_first_click_and_loading_edges() {
    assert!(should_scroll_toggle(true, false, true));
    assert!(should_scroll_toggle(false, true, false));
    assert!(!should_scroll_toggle(false, true, true));
    assert!(!should_scroll_toggle(false, false, false));

    assert!(should_scroll_card(true, false));
    assert!(should_scroll_card(false, true));
    assert!(!should_scroll_card(false, false));
}
