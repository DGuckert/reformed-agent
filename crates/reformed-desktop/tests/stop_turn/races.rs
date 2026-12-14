//! Stop when it crosses something else: a dropped connection, the turn's own end, a prompt sent
//! straight after it and completions of other turns.
use super::*;
use reformed_desktop::chat::SubmitRejected;

/// The streaming chat once the gateway has accepted its stop.
fn accepted_stop() -> (ChatState, String, String) {
    let (mut chat, sid, op_id) = streaming_chat();
    assert!(chat.request_stop().is_some());
    chat.on_stop_result(1, &op_id, Ok(()));
    assert!(chat.snapshot().stopping);
    (chat, sid, op_id)
}

/// Reconnects as run 2 on the same gateway and replays `events`.
fn reconnect_and_replay(chat: &mut ChatState, sid: &str, events: Vec<GatewayEventKind>) {
    chat.on_disconnected(1, "gone".into());
    let stopping = chat.snapshot().stopping;
    assert!(!stopping, "the answer belonged to the old connection");
    let Some(ChatEffect::ReplayEvents { request_id, .. }) = chat.on_connected(2, "ep-1".into())
    else {
        panic!("expected ReplayEvents");
    };
    let events: Vec<_> = (2..).zip(events).map(|(n, e)| ev(2, sid, n, e)).collect();
    let batch = ReplayBatch {
        latest_seq: 1 + events.len() as u64,
        events,
        truncated: false,
        epoch: Some("ep-1".into()),
    };
    assert_eq!(
        chat.on_replay_result(2, sid, "ep-1", &request_id, Ok(batch)),
        None
    );
}

fn stopped_rows() -> [(Role, &'static str); 3] {
    [
        (Role::User, "first"),
        (Role::Assistant, "Partial"),
        (Role::System, "Stopped"),
    ]
}

#[test]
fn an_accepted_stop_is_not_left_pending_across_a_dropped_connection_and_replay() {
    // The gateway ended the turn whilst the window was away: replay brings its end.
    let (mut chat, sid, _) = accepted_stop();
    reconnect_and_replay(&mut chat, &sid, vec![completion("interrupted")]);
    assert!(!chat.snapshot().stopping);
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert!(chat.can_submit());
    assert_eq!(chat.last_error(), None);
    assert_eq!(rows(&chat), stopped_rows());

    // The turn had not ended yet: Stop is offered again and the live end still settles it.
    let (mut chat, sid, op_id) = accepted_stop();
    reconnect_and_replay(&mut chat, &sid, vec![delta(" more")]);
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    assert!(!chat.snapshot().stopping);
    assert!(chat.request_stop().is_some());
    chat.on_stop_result(2, &op_id, Ok(()));
    chat.on_event(ev(2, &sid, 3, completion("interrupted")));
    assert!(!chat.snapshot().stopping);
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
}

#[test]
fn a_late_answer_to_a_stop_leaves_the_next_turn_running() {
    let (mut chat, sid, first) = streaming_chat();
    assert!(chat.request_stop().is_some());
    // The turn ends on its own before the gateway takes the stop.
    chat.on_event(ev(1, &sid, 2, completion("complete")));
    assert!(chat.can_submit());
    chat.set_composer("second");
    let Ok(ChatEffect::SubmitPrompt { op_id: second, .. }) = chat.submit() else {
        panic!("expected SubmitPrompt");
    };
    let receipt = SubmitReceipt {
        admission_id: Some("adm-2".into()),
        terminal: false,
        failed: false,
        error: None,
    };
    assert!(chat.on_submit_result(1, &sid, "ep-1", &second, Ok(receipt)));

    // The first stop's answer comes now, whether accepted or refused.
    chat.on_stop_result(1, &first, Ok(()));
    chat.on_stop_result(1, &first, Err("session not found".into()));
    let SubmitState::Streaming { op_id, .. } = chat.submit_state() else {
        panic!("expected Streaming, got {:?}", chat.submit_state());
    };
    assert_eq!(op_id, &second);
    assert!(!chat.snapshot().stopping);
    assert_eq!(chat.last_error(), None);
    let stop = chat.request_stop();
    assert!(
        matches!(&stop, Some(ChatEffect::StopTurn { op_id, .. }) if op_id == &second),
        "{stop:?}"
    );
}

#[test]
fn other_completions_whilst_a_stop_is_outstanding_never_free_the_chat_for_a_later_turn() {
    let (mut chat, sid, _) = streaming_chat();
    // An earlier turn of the session ends before this window asks to stop.
    chat.on_event(ev(1, &sid, 2, completion_of("adm-0", "Other", "complete")));
    assert!(chat.request_stop().is_some());

    // A copy of that ending, under a new number, does not re-arm Stop.
    chat.on_event(ev(1, &sid, 3, completion_of("adm-0", "Other", "complete")));
    assert!(chat.snapshot().stopping);
    assert_eq!(chat.request_stop(), None);
    assert!(!chat.can_submit());

    // Another turn's end re-arms Stop (the stop may have ended that turn), yet the chat stays
    // busy until its own turn ends, so no later prompt can follow the outstanding stop.
    chat.on_event(ev(1, &sid, 4, completion_of("adm-5", "", "interrupted")));
    assert!(matches!(chat.submit_state(), SubmitState::Streaming { .. }));
    assert!(!chat.can_submit());
    chat.set_composer("later");
    assert_eq!(chat.submit(), Err(SubmitRejected::InFlight));

    chat.on_event(ev(1, &sid, 5, completion("interrupted")));
    assert_eq!(chat.submit_state(), &SubmitState::Idle);
    assert!(!chat.snapshot().stopping);
}
