//! Tool activity in the chat state: how `tool.start` and `tool.complete` list a reply's calls.

#[allow(dead_code)]
#[path = "support/chat_helpers.rs"]
mod chat_helpers;

use chat_helpers::{ev, ready_chat};
use reformed_desktop::chat::{
    ChatEffect, ChatState, GatewayEventKind, MessageStatus, Role, SubmitReceipt, SubmitState,
    ToolCall, ToolOutcome, MAX_TOOL_CALLS,
};

fn start(admission: Option<&str>, tool_id: &str) -> GatewayEventKind {
    GatewayEventKind::ToolStart {
        admission_id: admission.map(str::to_owned),
        tool_id: tool_id.into(),
        name: "terminal".into(),
        context: format!("run {tool_id}"),
    }
}

fn complete(
    admission: Option<&str>,
    tool_id: &str,
    result: Result<&str, &str>,
) -> GatewayEventKind {
    GatewayEventKind::ToolComplete {
        admission_id: admission.map(str::to_owned),
        tool_id: tool_id.into(),
        name: "terminal".into(),
        result: result.map(str::to_owned).map_err(str::to_owned),
    }
}

fn reply_start(admission: &str) -> GatewayEventKind {
    GatewayEventKind::MessageStart {
        turn_id: None,
        admission_id: Some(admission.into()),
    }
}

fn reply_complete(admission: &str) -> GatewayEventKind {
    GatewayEventKind::MessageComplete {
        turn_id: None,
        admission_id: Some(admission.into()),
        text: "Done.".into(),
        status: "complete".into(),
        error: None,
    }
}

/// A ready chat whose reply `adm-1` started streaming at event 1.
fn streaming_reply() -> (ChatState, String) {
    let (mut chat, sid) = ready_chat();
    assert_eq!(chat.on_event(ev(1, &sid, 1, reply_start("adm-1"))), None);
    (chat, sid)
}

/// Applies `kinds` as the events after `first - 1`, each of which must ask for nothing.
fn apply(chat: &mut ChatState, sid: &str, first: u64, kinds: Vec<GatewayEventKind>) {
    for (seq, kind) in (first..).zip(kinds) {
        assert_eq!(chat.on_event(ev(1, sid, seq, kind)), None);
    }
}

/// The calls listed under reply `id`.
fn calls(chat: &ChatState, id: &str) -> Vec<ToolCall> {
    chat.transcript()
        .iter()
        .find(|m| m.role == Role::Assistant && m.id == id)
        .map(|m| m.tools.clone())
        .unwrap_or_default()
}

/// Call `tool_id` as [`start`] lists it, with `outcome`.
fn listed(tool_id: &str, outcome: ToolOutcome) -> ToolCall {
    ToolCall {
        id: tool_id.into(),
        name: "terminal".into(),
        context: format!("run {tool_id}"),
        outcome,
    }
}

#[test]
fn a_started_call_is_listed_under_its_reply_as_running() {
    let (mut chat, sid) = streaming_reply();
    apply(&mut chat, &sid, 2, vec![start(Some("adm-1"), "t-1")]);
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", ToolOutcome::Running)]);
    assert_eq!(chat.transcript().len(), 1);
    assert_eq!(chat.transcript()[0].status, MessageStatus::Streaming);
}

#[test]
fn a_completed_call_carries_its_summary() {
    let (mut chat, sid) = streaming_reply();
    let events = vec![
        start(Some("adm-1"), "t-1"),
        complete(Some("adm-1"), "t-1", Ok("3 files")),
    ];
    apply(&mut chat, &sid, 2, events);
    let done = ToolOutcome::Done("3 files".into());
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", done)]);
}

#[test]
fn a_failed_call_carries_its_error() {
    let (mut chat, sid) = streaming_reply();
    let events = vec![
        start(Some("adm-1"), "t-1"),
        complete(Some("adm-1"), "t-1", Err("stopped before it finished")),
    ];
    apply(&mut chat, &sid, 2, events);
    let failed = ToolOutcome::Failed("stopped before it finished".into());
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", failed)]);
}

#[test]
fn a_replayed_start_is_listed_once_and_keeps_the_result() {
    let (mut chat, sid) = streaming_reply();
    // Replay delivers the start again under a new sequence number.
    let events = vec![
        start(Some("adm-1"), "t-1"),
        complete(Some("adm-1"), "t-1", Ok("ok")),
        start(Some("adm-1"), "t-1"),
    ];
    apply(&mut chat, &sid, 2, events);
    let done = ToolOutcome::Done("ok".into());
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", done)]);
}

#[test]
fn a_completion_without_a_start_is_listed_finished() {
    let (mut chat, sid) = streaming_reply();
    apply(
        &mut chat,
        &sid,
        2,
        vec![complete(Some("adm-1"), "t-1", Ok("ok"))],
    );
    let call = ToolCall {
        id: "t-1".into(),
        name: "terminal".into(),
        context: String::new(),
        outcome: ToolOutcome::Done("ok".into()),
    };
    assert_eq!(calls(&chat, "adm-1"), [call]);
}

#[test]
fn a_start_after_its_completion_fills_the_name_and_context_and_keeps_the_result() {
    let (mut chat, sid) = streaming_reply();
    let unnamed = GatewayEventKind::ToolComplete {
        admission_id: Some("adm-1".into()),
        tool_id: "t-1".into(),
        name: String::new(),
        result: Err("stopped before it finished".into()),
    };
    let events = vec![unnamed, start(Some("adm-1"), "t-1")];
    apply(&mut chat, &sid, 2, events);
    let failed = ToolOutcome::Failed("stopped before it finished".into());
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", failed)]);
}

#[test]
fn a_tool_event_for_another_chat_connection_or_replay_epoch_is_ignored() {
    let (mut chat, sid) = streaming_reply();
    let before = chat.snapshot();
    // Another chat's session, an earlier connection, and an earlier gateway's replay epoch.
    let other_chat = ev(1, "sess-2", 2, start(Some("adm-1"), "t-1"));
    let old_run = ev(2, &sid, 2, start(Some("adm-1"), "t-2"));
    let mut old_epoch = ev(1, &sid, 2, start(Some("adm-1"), "t-3"));
    old_epoch.replay_epoch = Some("ep-0".into());
    for event in [other_chat, old_run, old_epoch] {
        assert_eq!(chat.on_event(event), None);
    }
    assert_eq!(chat.snapshot(), before);
}

#[test]
fn a_late_call_of_a_reply_no_longer_tracked_as_completed_is_still_not_listed() {
    let (mut chat, sid) = ready_chat();
    // More finished replies than the completed admissions the chat remembers.
    let finished = (0..40).flat_map(|i| {
        let id = format!("adm-{i}");
        [reply_start(&id), reply_complete(&id)]
    });
    apply(&mut chat, &sid, 1, finished.collect());
    apply(&mut chat, &sid, 81, vec![reply_start("adm-new")]);
    let late = vec![start(Some("adm-0"), "t-1"), start(Some("adm-39"), "t-2")];
    apply(&mut chat, &sid, 82, late);
    apply(&mut chat, &sid, 84, vec![start(Some("adm-new"), "t-3")]);
    assert!(calls(&chat, "adm-0").is_empty());
    assert!(calls(&chat, "adm-39").is_empty());
    let running = listed("t-3", ToolOutcome::Running);
    assert_eq!(calls(&chat, "adm-new"), [running]);
    assert_eq!(chat.transcript().len(), 41);
}

#[test]
fn an_event_for_a_finished_reply_changes_nothing() {
    let (mut chat, sid) = streaming_reply();
    let events = vec![start(Some("adm-1"), "t-1"), reply_complete("adm-1")];
    apply(&mut chat, &sid, 2, events);
    let before = chat.snapshot();
    let late = vec![
        start(Some("adm-1"), "t-2"),
        complete(Some("adm-1"), "t-1", Err("late")),
        start(None, "t-3"),
    ];
    apply(&mut chat, &sid, 4, late);
    let mut expected = before;
    expected.last_seq = 6;
    assert_eq!(chat.snapshot(), expected);
    assert_eq!(calls(&chat, "adm-1"), [listed("t-1", ToolOutcome::Running)]);
    assert_eq!(chat.transcript()[0].status, MessageStatus::Complete);
}

/// The start of turn `turn_id`'s reply where the turn has no admission (the gateway's own wire).
fn turn_start(turn_id: &str) -> GatewayEventKind {
    GatewayEventKind::MessageStart {
        turn_id: Some(turn_id.into()),
        admission_id: None,
    }
}

/// The completion of a turn without an admission, which names neither turn nor admission.
fn turn_complete() -> GatewayEventKind {
    GatewayEventKind::MessageComplete {
        turn_id: None,
        admission_id: None,
        text: "Done.".into(),
        status: "complete".into(),
        error: None,
    }
}

#[test]
fn a_call_without_an_admission_joins_the_active_reply_of_its_turn() {
    let (mut chat, sid) = ready_chat();
    let events = vec![
        turn_start("turn-a"),
        start(None, "turn-a-1"),
        complete(None, "turn-a-1", Ok("ok")),
    ];
    apply(&mut chat, &sid, 1, events);
    let done = ToolOutcome::Done("ok".into());
    assert_eq!(calls(&chat, "turn-a"), [listed("turn-a-1", done)]);
}

#[test]
fn a_call_without_an_admission_is_not_listed_under_another_turns_reply() {
    let (mut chat, sid) = streaming_reply();
    let events = vec![
        start(None, "t-1"),
        start(None, "turn-x-1"),
        start(None, "adm-1"),
        start(None, "adm-1-x"),
    ];
    apply(&mut chat, &sid, 2, events);
    assert!(calls(&chat, "adm-1").is_empty());
    assert_eq!(chat.transcript().len(), 1);
}

#[test]
fn a_late_call_of_a_finished_turn_is_not_listed_under_the_next_reply() {
    let (mut chat, sid) = ready_chat();
    let events = vec![
        turn_start("turn-a"),
        start(None, "turn-a-1"),
        turn_complete(),
        turn_start("turn-b"),
        start(None, "turn-b-1"),
    ];
    apply(&mut chat, &sid, 1, events);
    let late = vec![
        complete(None, "turn-a-1", Ok("late")),
        start(None, "turn-a-2"),
    ];
    apply(&mut chat, &sid, 6, late);
    let (a, b) = ("turn-a-1", "turn-b-1");
    assert_eq!(calls(&chat, "turn-b"), [listed(b, ToolOutcome::Running)]);
    assert_eq!(calls(&chat, "turn-a"), [listed(a, ToolOutcome::Running)]);
    assert_eq!(chat.last_seq(), 7);
}

#[test]
fn an_event_without_an_admission_is_ignored_when_no_reply_is_active() {
    let (mut chat, sid) = ready_chat();
    let events = vec![start(None, "t-1"), complete(None, "t-2", Ok("ok"))];
    apply(&mut chat, &sid, 1, events);
    assert!(chat.transcript().is_empty());
    assert_eq!(chat.last_seq(), 2);
}

#[test]
fn a_tool_event_gives_a_running_turn_with_no_row_yet_its_row() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("Look around");
    let Ok(ChatEffect::SubmitPrompt { op_id, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    let receipt = SubmitReceipt {
        admission_id: Some("adm-9".into()),
        terminal: false,
        failed: false,
        error: None,
    };
    assert!(chat.on_submit_result(1, &sid, "ep-1", &op_id, Ok(receipt)));
    let submit = chat.submit_state().clone();
    apply(&mut chat, &sid, 1, vec![start(Some("adm-9"), "t-1")]);
    let row = chat.transcript().back().unwrap();
    assert_eq!((row.role, row.id.as_str()), (Role::Assistant, "adm-9"));
    assert_eq!(row.status, MessageStatus::Streaming);
    assert_eq!(row.tools, [listed("t-1", ToolOutcome::Running)]);
    assert_eq!(chat.submit_state(), &submit);
    // The tool event did not make that reply the active one.
    apply(&mut chat, &sid, 2, vec![start(None, "t-2")]);
    assert_eq!(calls(&chat, "adm-9").len(), 1);
}

#[test]
fn a_tool_event_confirms_a_pending_submission_as_a_reply_event_would() {
    let (mut chat, sid) = ready_chat();
    chat.set_composer("Look around");
    let Ok(ChatEffect::SubmitPrompt { .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    apply(&mut chat, &sid, 1, vec![start(Some("adm-1"), "t-1")]);
    let SubmitState::Streaming { admission_id, .. } = chat.submit_state() else {
        panic!("expected Streaming, got {:?}", chat.submit_state());
    };
    assert_eq!(admission_id.as_deref(), Some("adm-1"));
    assert_eq!(chat.transcript()[0].role, Role::User);
    assert_eq!(chat.composer(), "");
}

#[test]
fn a_tool_event_marks_its_turn_as_seen_so_a_later_prompt_is_not_taken_for_it() {
    let (mut chat, sid) = ready_chat();
    apply(&mut chat, &sid, 1, vec![start(Some("adm-1"), "t-1")]);
    chat.set_composer("Next");
    let Ok(ChatEffect::SubmitPrompt { .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    apply(&mut chat, &sid, 2, vec![start(Some("adm-1"), "t-2")]);
    assert!(matches!(
        chat.submit_state(),
        SubmitState::Submitting { .. }
    ));
}

#[test]
fn no_call_past_the_limit_is_kept() {
    let (mut chat, sid) = streaming_reply();
    let starts = (0..=MAX_TOOL_CALLS).map(|i| start(Some("adm-1"), &format!("t-{i}")));
    apply(&mut chat, &sid, 2, starts.collect());
    let late = MAX_TOOL_CALLS + 1;
    let events = vec![
        complete(Some("adm-1"), &format!("t-{late}"), Ok("ok")),
        complete(Some("adm-1"), "t-0", Ok("ok")),
    ];
    apply(&mut chat, &sid, 2 + late as u64, events);
    let kept = calls(&chat, "adm-1");
    assert_eq!(kept.len(), MAX_TOOL_CALLS);
    assert_eq!(kept.last().unwrap().id, format!("t-{}", MAX_TOOL_CALLS - 1));
    assert_eq!(kept[0].outcome, ToolOutcome::Done("ok".into()));
}

#[test]
fn tool_text_is_kept_without_control_characters_and_cut_to_length() {
    let (mut chat, sid) = streaming_reply();
    let escape = "\u{1b}".repeat(10);
    let started = GatewayEventKind::ToolStart {
        admission_id: Some("adm-1".into()),
        tool_id: "t-1".into(),
        name: format!("{escape}{}", "n".repeat(70)),
        context: format!("{escape}a\nb\u{7}{}", "\u{e9}".repeat(300)),
    };
    let summary = format!("{escape}{}", "s".repeat(500));
    let error = format!("{escape}{}", "e".repeat(500));
    let events = vec![
        started,
        complete(Some("adm-1"), "t-1", Ok(summary.as_str())),
        complete(Some("adm-1"), "t-2", Err(error.as_str())),
        start(Some("adm-1"), &format!("{escape}{}", "i".repeat(200))),
    ];
    apply(&mut chat, &sid, 2, events);
    let kept = calls(&chat, "adm-1");
    assert_eq!(kept[0].name, "n".repeat(64));
    assert_eq!(kept[0].context, format!("ab{}", "\u{e9}".repeat(198)));
    assert_eq!(kept[0].outcome, ToolOutcome::Done("s".repeat(400)));
    assert_eq!(kept[1].outcome, ToolOutcome::Failed("e".repeat(400)));
    assert_eq!(kept[2].id, "i".repeat(128));
}

#[test]
fn tool_events_advance_the_cursor_and_a_gap_asks_for_replay() {
    let (mut chat, sid) = streaming_reply();
    apply(&mut chat, &sid, 2, vec![start(Some("adm-1"), "t-1")]);
    assert_eq!(chat.last_seq(), 2);
    let effect = chat.on_event(ev(1, &sid, 5, start(Some("adm-1"), "t-5")));
    assert!(
        matches!(effect, Some(ChatEffect::ReplayEvents { last_seen: 2, .. })),
        "{effect:?}"
    );
    assert_eq!(chat.last_seq(), 2);
    assert_eq!(calls(&chat, "adm-1").len(), 1);
}
