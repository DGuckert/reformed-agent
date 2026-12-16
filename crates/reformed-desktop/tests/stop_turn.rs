//! Stop: the control beside the composer, the state a stopped turn ends in and the one
//! `session.interrupt` the bridge sends for it.

#[allow(dead_code)]
#[path = "support/chat_helpers.rs"]
mod chat_helpers;
#[allow(dead_code)]
#[path = "support/fake.rs"]
mod fake;
#[path = "stop_turn/gateway.rs"]
mod gateway;
#[path = "stop_turn/races.rs"]
mod races;

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use chat_helpers::{
    bridge_for, ev, event_frame, ready_chat, ready_with_epoch, rpc_error, rpc_reply, token,
    wait_until,
};
use eframe::egui::{self, Event, ImeEvent, Key, Modifiers};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use fake::{Behaviour, Fake, Log, Ws};
use futures::{SinkExt, StreamExt};
use reformed_desktop::app::DesktopApp;
use reformed_desktop::bridge::Bridge;
use reformed_desktop::chat::{
    ChatEffect, ChatMessage, ChatSnapshot, ChatState, GatewayEventKind, MessageStatus, ReplayBatch,
    Role, SessionLifecycle, SubmitReceipt, SubmitState,
};
use reformed_desktop::client::{Client, Options};
use reformed_desktop::onboarding::OnboardingFlow;
use reformed_desktop::ui::{self, AppState, Screen, UiAction};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

const STOP: &str = "Stop the reply";
const DRAFT: &str = "next draft";

fn streaming() -> SubmitState {
    SubmitState::Streaming {
        op_id: "op-1".into(),
        run: 1,
        session_id: "s-stop".into(),
        epoch: "ep-1".into(),
        prompt: "hello".into(),
        admission_id: Some("adm-1".into()),
    }
}

fn ready(submit: SubmitState) -> ChatSnapshot {
    let mut chat = ChatState::new().snapshot();
    chat.lifecycle = SessionLifecycle::Ready {
        run: 1,
        session_id: "s-stop".into(),
        epoch: "ep-1".into(),
    };
    chat.submit = submit;
    chat
}

fn showing(chat: ChatSnapshot) -> AppState {
    let mut state = AppState::default();
    state.chat = Some(chat);
    state.composer = DRAFT.into();
    state
}

fn window(state: AppState) -> Harness<'static, AppState> {
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();
    harness
}

fn press_escape(harness: &mut Harness<'static, AppState>) -> Vec<UiAction> {
    harness.key_press(Key::Escape);
    harness.run();
    harness.state_mut().take_actions()
}

#[test]
fn stop_is_offered_only_whilst_this_windows_turn_streams() {
    let submitting = SubmitState::Submitting {
        op_id: "op-1".into(),
        run: 1,
        session_id: "s-stop".into(),
        epoch: "ep-1".into(),
        prompt: "hello".into(),
    };
    let uncertain = SubmitState::Uncertain {
        op_id: "op-1".into(),
        session_id: "s-stop".into(),
        epoch: "ep-1".into(),
        prompt: "hello".into(),
        admission_id: None,
        reason: "Lost.".into(),
    };
    let failed = SubmitState::Failed {
        reason: "No.".into(),
    };
    for (submit, offered) in [
        (SubmitState::Idle, false),
        (submitting, false),
        (streaming(), true),
        (uncertain, false),
        (failed, false),
    ] {
        let mut harness = window(showing(ready(submit.clone())));
        assert_eq!(
            harness.query_by_label(STOP).is_some(),
            offered,
            "{submit:?}"
        );
        let actions = press_escape(&mut harness);
        assert_eq!(actions.contains(&UiAction::StopTurn), offered, "{submit:?}");
    }

    let mut replaying = ready(streaming());
    replaying.lifecycle = SessionLifecycle::Replaying {
        run: 1,
        session_id: "s-stop".into(),
        epoch: "ep-1".into(),
        request_id: "r-1".into(),
    };
    let mut onboarding = showing(ready(streaming()));
    onboarding.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut elsewhere = showing(ready(streaming()));
    elsewhere.screen = Screen::About;
    for state in [showing(replaying), onboarding, elsewhere] {
        let mut harness = window(state);
        assert!(harness.query_by_label(STOP).is_none());
        assert!(!press_escape(&mut harness).contains(&UiAction::StopTurn));
    }
}

#[test]
fn a_click_on_stop_queues_one_stop_and_keeps_the_draft() {
    let mut harness = window(showing(ready(streaming())));
    harness.get_by_label(STOP).click();
    harness.run();
    assert_eq!(harness.state_mut().take_actions(), vec![UiAction::StopTurn]);
    assert_eq!(harness.state().composer, DRAFT);
}

#[test]
fn escape_queues_one_stop_and_keeps_the_draft() {
    let mut harness = window(showing(ready(streaming())));
    assert_eq!(press_escape(&mut harness), vec![UiAction::StopTurn]);
    assert_eq!(harness.state().composer, DRAFT);
}

fn escape_event(modifiers: Modifiers) -> Event {
    Event::Key {
        key: Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    }
}

#[test]
fn escape_with_a_modifier_does_not_stop_the_reply() {
    let mut harness = window(showing(ready(streaming())));
    for modifiers in [Modifiers::ALT, Modifiers::SHIFT] {
        // Only the event carries the modifier, as when it is released in the same frame.
        harness.input_mut().events.push(escape_event(modifiers));
        harness.step();
        assert!(
            harness.state_mut().take_actions().is_empty(),
            "{modifiers:?}"
        );
    }
}

#[test]
fn escape_in_a_frame_with_input_method_activity_does_not_stop_the_reply() {
    let mut harness = window(showing(ready(streaming())));
    // The harness runs a frame per queued event, so both go straight into one frame.
    let commit = Event::Ime(ImeEvent::Commit(String::new()));
    let escape = escape_event(Modifiers::NONE);
    harness.input_mut().events.extend([commit, escape]);
    harness.step();
    assert!(harness.state_mut().take_actions().is_empty());
    assert_eq!(press_escape(&mut harness), vec![UiAction::StopTurn]);
}

#[test]
fn escape_behind_a_dialog_does_not_stop_the_reply() {
    let mut harness = Harness::builder().allow_missing_glyphs().build_ui_state(
        |ui, state: &mut AppState| {
            ui::show(ui, state);
            egui::Modal::new(ui.scope_id().with("dialog")).show(ui.ctx(), |ui| {
                ui.label("Blocked");
            });
        },
        showing(ready(streaming())),
    );
    harness.run();
    assert!(press_escape(&mut harness).is_empty());
}

#[test]
fn stop_stays_in_view_in_a_small_window() {
    let size = egui::vec2(400.0, 300.0);
    let mut chat = ready(streaming());
    chat.transcript = (0..20)
        .map(|i| ChatMessage {
            id: format!("m-{i}"),
            role: Role::Assistant,
            content: format!("Reply line {i}"),
            status: MessageStatus::Complete,
        })
        .collect();
    let mut state = showing(chat);
    state.composer = "l1\nl2\nl3\nl4\nl5\nl6".into();
    let mut harness = Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    for label in ["Send", STOP] {
        let rect = harness.get_by_label(label).rect();
        assert!(screen.contains_rect(rect), "{label} at {rect:?}");
    }
}

#[test]
fn a_pending_stop_cannot_be_sent_again() {
    let mut chat = ready(streaming());
    chat.stopping = true;
    let mut harness = window(showing(chat));
    assert!(harness.get_by_label(STOP).accesskit_node().is_disabled());
    harness.get_by_label(STOP).click();
    harness.run();
    assert!(harness.state_mut().take_actions().is_empty());
    assert!(press_escape(&mut harness).is_empty());
}

/// A ready chat whose prompt "first" is admitted as `adm-1` and has streamed nothing yet.
fn admitted_chat() -> (ChatState, String, String) {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("first");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    chat.on_submit_result(
        1,
        &sid,
        "ep-1",
        &op_id,
        Ok(SubmitReceipt {
            admission_id: Some("adm-1".into()),
            terminal: false,
            failed: false,
            error: None,
        }),
    );
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    (chat, sid, op_id)
}

fn delta(text: &str) -> GatewayEventKind {
    GatewayEventKind::MessageDelta {
        turn_id: None,
        admission_id: Some("adm-1".into()),
        text: text.into(),
    }
}

/// The same chat once it has streamed "Partial".
fn streaming_chat() -> (ChatState, String, String) {
    let (mut chat, sid, op_id) = admitted_chat();
    chat.on_event(ev(1, &sid, 1, delta("Partial")));
    (chat, sid, op_id)
}

fn request_stop(chat: &mut ChatState) -> String {
    let Some(ChatEffect::StopTurn { request_id, .. }) = chat.request_stop() else {
        panic!("expected StopTurn");
    };
    request_id
}

fn completion_of(admission: &str, text: &str, status: &str) -> GatewayEventKind {
    GatewayEventKind::MessageComplete {
        turn_id: None,
        admission_id: Some(admission.into()),
        text: text.into(),
        status: status.into(),
        error: None,
    }
}

fn completion(status: &str) -> GatewayEventKind {
    completion_of("adm-1", "Partial", status)
}

fn rows(chat: &ChatState) -> Vec<(Role, &str)> {
    chat.transcript()
        .iter()
        .map(|m| (m.role, m.content.as_str()))
        .collect()
}

#[test]
fn stop_is_sent_only_for_this_windows_admitted_streaming_turn() {
    let (mut chat, _) = ready_chat();
    assert_eq!(chat.request_stop(), None, "nothing runs");
    chat.set_composer("first");
    chat.submit().unwrap();
    assert_eq!(chat.request_stop(), None, "the prompt is not admitted yet");

    let (mut chat, sid, _) = streaming_chat();
    assert!(matches!(
        chat.on_event(ev(1, &sid, 9, completion("complete"))),
        Some(ChatEffect::ReplayEvents { .. })
    ));
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    assert_eq!(chat.request_stop(), None, "the chat is replaying");
}

#[test]
fn a_stopped_turn_identifies_an_unsaved_prompt() {
    let (mut chat, sid, _) = streaming_chat();
    let mut event = completion("interrupted");
    let GatewayEventKind::MessageComplete { error, .. } = &mut event else {
        unreachable!()
    };
    *error = Some("prompt_not_saved".into());
    chat.on_event(ev(1, &sid, 2, event));
    assert_eq!(
        chat.transcript().back().unwrap().content,
        "Stopped. The prompt was not saved."
    );
    assert!(chat.can_submit());
}

#[test]
fn an_interrupted_completion_keeps_the_partial_reply_and_frees_the_chat() {
    let (mut chat, sid, op_id) = streaming_chat();
    chat.set_composer(DRAFT);
    let Some(ChatEffect::StopTurn {
        run,
        session_id,
        op_id: stopped,
        request_id,
    }) = chat.request_stop()
    else {
        panic!("expected StopTurn");
    };
    assert_eq!((run, session_id, stopped), (1, sid.clone(), op_id.clone()));
    assert!(chat.snapshot().stopping);
    assert_eq!(chat.request_stop(), None, "a pending stop is sent once");
    chat.on_stop_result(1, &request_id, Ok(()));
    assert!(
        matches!(chat.submit_state(), SubmitState::Streaming { .. }),
        "only the completion ends the turn"
    );

    chat.on_event(ev(1, &sid, 2, completion("interrupted")));
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert!(chat.can_submit());
    assert_eq!(chat.last_error(), None);
    assert_eq!(chat.composer(), DRAFT);
    let rows: Vec<_> = chat
        .transcript()
        .iter()
        .map(|m| (m.role, m.content.as_str(), m.status))
        .collect();
    assert_eq!(
        rows,
        [
            (Role::User, "first", MessageStatus::Complete),
            (Role::Assistant, "Partial", MessageStatus::Complete),
            (Role::System, "Stopped", MessageStatus::Complete),
        ]
    );
    assert!(!chat.snapshot().stopping);
    assert_eq!(chat.request_stop(), None, "the turn has ended");
}

#[test]
fn a_replayed_interrupted_frame_changes_nothing() {
    let (mut chat, sid, _) = streaming_chat();
    chat.on_event(ev(1, &sid, 2, completion("interrupted")));
    let settled = chat.snapshot();
    chat.on_event(ev(1, &sid, 2, completion("interrupted")));
    assert_eq!(chat.snapshot(), settled);
    // A copy under a new number passes the sequence check and is still not shown twice.
    chat.on_event(ev(1, &sid, 3, completion("interrupted")));
    assert_eq!(chat.snapshot().transcript, settled.transcript);
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(chat.snapshot().last_seq, 3);

    chat.on_disconnected(1, "gone".into());
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    let batch = ReplayBatch {
        events: vec![ev(2, &sid, 3, completion("interrupted"))],
        latest_seq: 3,
        truncated: false,
        epoch: Some("ep-1".into()),
    };
    chat.on_replay_result(2, &sid, "ep-1", &request_id, Ok(batch));
    let replayed = chat.snapshot();
    assert_eq!(replayed.transcript, settled.transcript);
    assert_eq!(replayed.submit, SubmitState::Idle);
    assert_eq!(replayed.last_seq, 3);
}

#[test]
fn a_reply_stopped_before_it_starts_leaves_only_the_note() {
    let (mut chat, sid, _) = admitted_chat();
    assert!(chat.request_stop().is_some());
    chat.on_event(ev(1, &sid, 1, completion_of("adm-1", "", "interrupted")));
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(
        rows(&chat),
        [(Role::User, "first"), (Role::System, "Stopped")]
    );
}

#[test]
fn another_turn_ending_does_not_clear_this_turns_stop() {
    let (mut chat, sid, _) = streaming_chat();
    let request_id = request_stop(&mut chat);
    chat.on_stop_result(1, &request_id, Ok(()));
    chat.on_event(ev(
        1,
        &sid,
        2,
        completion_of("adm-0", "Other", "interrupted"),
    ));
    assert!(
        matches!(chat.submit_state(), SubmitState::Streaming { .. }),
        "this window's turn still runs"
    );
    let notes = rows(&chat).iter().filter(|row| row.1 == "Stopped").count();
    assert_eq!(notes, 1);
    assert!(chat.snapshot().stopping);
    assert_eq!(chat.request_stop(), None);
    chat.on_event(ev(1, &sid, 3, completion("interrupted")));
    assert!(!chat.snapshot().stopping);
    assert!(chat.can_submit());
}

#[test]
fn a_stopped_unsaved_reply_keeps_the_stream_and_warns() {
    let (mut chat, sid, _) = streaming_chat();
    let mut event = completion_of("adm-1", "", "interrupted");
    let GatewayEventKind::MessageComplete { error, .. } = &mut event else {
        unreachable!()
    };
    *error = Some("reply_not_saved".into());
    chat.on_event(ev(1, &sid, 2, event));
    assert_eq!(
        rows(&chat),
        [
            (Role::User, "first"),
            (Role::Assistant, "Partial"),
            (Role::System, "Stopped. The reply was not saved.")
        ]
    );
    assert!(chat.can_submit());
}

#[test]
fn a_stop_refused_after_the_turn_ended_reports_nothing() {
    let (mut chat, sid, _) = streaming_chat();
    let request_id = request_stop(&mut chat);
    chat.on_event(ev(1, &sid, 2, completion("complete")));
    chat.on_stop_result(1, &request_id, Err("session not found".into()));
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert_eq!(chat.last_error(), None);

    // The same answer after a new gateway epoch ended the turn with no completion.
    let (mut chat, _, _) = streaming_chat();
    let request_id = request_stop(&mut chat);
    chat.on_connected(1, "ep-2".into());
    assert!(!matches!(
        chat.submit_state(),
        SubmitState::Streaming { .. }
    ));
    let before = chat.last_error().map(str::to_owned);
    chat.on_stop_result(1, &request_id, Err("session not found".into()));
    assert_eq!(chat.last_error().map(str::to_owned), before);
}

#[test]
fn a_stop_lost_with_its_connection_can_be_sent_again_after_reconnecting() {
    let (mut chat, sid, _) = streaming_chat();
    assert!(chat.request_stop().is_some());
    chat.on_run_selected(2);
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    let batch = ReplayBatch {
        events: vec![ev(2, &sid, 2, delta(" more"))],
        latest_seq: 2,
        truncated: false,
        epoch: Some("ep-1".into()),
    };
    chat.on_replay_result(2, &sid, "ep-1", &request_id, Ok(batch));
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    assert!(!chat.snapshot().stopping);
    assert!(chat.request_stop().is_some());
}

#[test]
fn other_failure_statuses_still_fail_the_turn() {
    for status in ["error", "failed", "cancelled"] {
        let (mut chat, sid, _) = streaming_chat();
        chat.on_event(ev(1, &sid, 2, completion(status)));
        let reason = format!("Turn ended with {status}.");
        assert_eq!(
            chat.submit_state(),
            &SubmitState::Failed {
                reason: reason.clone()
            }
        );
        assert_eq!(chat.last_error(), Some(reason.as_str()));
        let last = chat.transcript().back().unwrap();
        assert_eq!(
            (last.role, last.content.as_str()),
            (Role::Error, reason.as_str())
        );
        assert!(!chat.transcript().iter().any(|m| m.content == "Stopped"));
    }
}

#[test]
fn a_refused_stop_leaves_the_turn_running_and_can_be_sent_again() {
    let (mut chat, _, _) = streaming_chat();
    let before = chat.transcript().clone();
    let request_id = request_stop(&mut chat);
    chat.on_stop_result(2, &request_id, Err("stale".into()));
    chat.on_stop_result(1, "another-turn", Err("stale".into()));
    assert!(chat.snapshot().stopping, "only this turn's answer counts");

    let reason = "The connection to the engine closed.\nmore detail";
    chat.on_stop_result(1, &request_id, Err(reason.into()));
    assert!(!chat.snapshot().stopping);
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    assert_eq!(chat.transcript(), &before);
    assert_eq!(
        chat.last_error(),
        Some("Could not stop the reply. The connection to the engine closed.")
    );
    let retry = request_stop(&mut chat);
    assert_ne!(retry, request_id);
    chat.on_stop_result(1, &request_id, Err("late refusal".into()));
    assert!(chat.snapshot().stopping);
    assert_eq!(chat.last_error(), None);
    chat.on_stop_result(1, &retry, Err("retry refused".into()));
    assert!(!chat.snapshot().stopping);
    assert_eq!(
        chat.last_error(),
        Some("Could not stop the reply. retry refused")
    );
}
