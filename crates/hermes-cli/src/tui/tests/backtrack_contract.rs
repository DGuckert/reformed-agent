use super::backtrack::{
    history_fingerprint, BACKTRACK_EDIT_CANCELLED, BACKTRACK_NO_PREVIOUS, BACKTRACK_PRIME_HINT,
    BACKTRACK_STALE_PICK,
};

fn backtrack_key(code: crossterm::event::KeyCode) -> KeyEvent {
    KeyEvent::new(code, crossterm::event::KeyModifiers::NONE)
}

fn backtrack_fixture_app() -> App {
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages = vec![
        Message::system("sys"),
        Message::user("first prompt"),
        Message::assistant("first reply"),
        Message::user("second prompt\nsecond line"),
        Message::assistant("second reply"),
        Message::user("third prompt"),
        Message::assistant("third reply"),
    ];
    app
}

fn backtrack_contents(app: &App) -> Vec<String> {
    app.messages
        .iter()
        .map(|m| m.content.clone().unwrap_or_default())
        .collect()
}

/// The picker value naming the user message at `index` in the current history.
fn backtrack_value(app: &App, index: usize) -> String {
    format!("{index}:{:016x}", history_fingerprint(app))
}

/// Every stored row of the session, oldest first, with whether it is active.
fn backtrack_stored_rows(app: &App) -> Vec<(String, bool)> {
    let conn = rusqlite::Connection::open(app.state_root.join("sessions.db")).unwrap();
    let mut stmt = conn
        .prepare("SELECT content, active FROM messages WHERE session_id = ?1 ORDER BY id")
        .unwrap();
    let rows = stmt
        .query_map([&app.session_id], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, i64>(1)? == 1,
            ))
        })
        .unwrap();
    rows.collect::<Result<_, _>>().unwrap()
}

fn backtrack_persist(app: &App, messages: &[Message]) {
    hermes_agent::SessionPersistence::new(&app.state_root)
        .persist_session(&app.session_id, messages, None, Some("cli"), None, None)
        .unwrap();
}

#[test]
fn esc_esc_on_an_idle_empty_composer_primes_then_opens_the_picker_newest_first() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::esc_esc_on_an_idle_empty_composer_primes_then_opens_the_picker_newest_first",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    let mut state = TuiState::default();

    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.backtrack_primed);
    assert_eq!(state.status_message, BACKTRACK_PRIME_HINT);
    assert!(!state.modal_active());
    // The prime has no time limit: a slow second Esc still opens the picker.
    std::thread::sleep(Duration::from_millis(600));
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(!state.backtrack_primed);
    assert!(state.status_message.is_empty());
    let modal = state.modal.as_ref().expect("picker opens");
    assert!(matches!(modal.kind, PickerKind::Backtrack));
    let labels: Vec<_> = modal.items.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, ["3. third prompt", "2. second prompt", "1. first prompt"]);
    // Each entry names its message's position and the full-history fingerprint.
    let values: Vec<_> = modal.items.iter().map(|item| item.value.as_str()).collect();
    let expected = [
        backtrack_value(&app, 5),
        backtrack_value(&app, 3),
        backtrack_value(&app, 1),
    ];
    assert_eq!(values, expected);
    assert_eq!(backtrack_contents(&app), before);
}

#[test]
fn single_esc_and_other_keys_keep_their_old_behaviour_and_cancel_the_prime() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::single_esc_and_other_keys_keep_their_old_behaviour_and_cancel_the_prime",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    // Esc with a draft only clears it, as before.
    let mut state = TuiState {
        input: "draft".into(),
        cursor_position: 5,
        ..TuiState::default()
    };
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.input.is_empty());
    assert!(!state.backtrack_primed);
    assert!(!state.modal_active());

    // A typed key between the two presses cancels the prime and its hint.
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert_eq!(state.status_message, BACKTRACK_PRIME_HINT);
    assert!(!state.handle_key(backtrack_key(KeyCode::Char('x')), &mut app));
    assert!(!state.backtrack_primed);
    assert!(state.status_message.is_empty());
    assert!(!state.handle_key(backtrack_key(KeyCode::Backspace), &mut app));
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.backtrack_primed);
    assert!(!state.modal_active());

    // Esc that clears a draft drops a pending prime.
    state.input = "y".into();
    state.cursor_position = 1;
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(!state.backtrack_primed);

    // Esc leaving command mode is not part of the gesture.
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    state.mode = InputMode::Command;
    state.status_message = "kept".into();
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(!state.backtrack_primed);
    assert_eq!(state.status_message, "kept");
    assert_eq!(state.mode, InputMode::Insert);
    assert!(!state.modal_active());
    assert_eq!(backtrack_contents(&app), before);
}

#[test]
fn during_a_running_turn_esc_only_clears_the_draft_and_ctrl_c_still_cancels() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::during_a_running_turn_esc_only_clears_the_draft_and_ctrl_c_still_cancels",
    ) {
        return;
    }
    use crossterm::event::{KeyCode, KeyModifiers};
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    let mut state = TuiState::default();
    // A prime from before the turn must not let a later Esc open the picker.
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    state.processing = true;
    state.input = "queued thought".into();
    state.cursor_position = state.input.len();

    // Esc with a draft clears it, as before the gesture existed.
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.input.is_empty());
    for _ in 0..3 {
        assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
        assert!(!state.backtrack_primed);
        assert!(!state.modal_active());
        assert!(state.backtrack_edit.is_none());
    }
    // Esc neither ends nor interrupts the turn, and removes nothing.
    assert!(state.processing);
    assert!(!app.interrupt_controller.is_interrupted());
    assert_eq!(backtrack_contents(&app), before);

    // Ctrl+C still cancels the running turn.
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert!(is_ctrl_c(&ctrl_c));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    assert!(runtime.block_on(maybe_finish_tui_quit(
        Some("ctrl_c"),
        &mut app,
        &mut state,
        &mut None
    )));
    assert!(app.interrupt_controller.is_interrupted());
    assert!(!app.running);
}

#[test]
fn with_no_prompts_esc_primes_silently_then_says_there_is_nothing_to_edit() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::with_no_prompts_esc_primes_silently_then_says_there_is_nothing_to_edit",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = build_test_app(&hermes_config::hermes_home());
    app.messages = vec![Message::system("sys")];
    let mut state = TuiState::default();
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.backtrack_primed);
    assert!(state.status_message.is_empty());
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert_eq!(state.status_message, BACKTRACK_NO_PREVIOUS);
    assert!(!state.modal_active());
}

#[test]
fn sending_the_edit_archives_the_later_turns_in_storage_and_trims_the_conversation() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::sending_the_edit_archives_the_later_turns_in_storage_and_trims_the_conversation",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    backtrack_persist(&app, &app.messages);
    let before = backtrack_contents(&app);
    let stored_before: Vec<_> = before.iter().map(|c| (c.clone(), true)).collect();
    assert_eq!(backtrack_stored_rows(&app), stored_before);
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();

    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_modal_key(backtrack_key(KeyCode::Down));
    assert!(matches!(
        state.handle_modal_key(backtrack_key(KeyCode::Enter)),
        ModalAction::Confirm
    ));
    runtime.block_on(process_modal_confirm(&mut state, &mut app)).unwrap();
    assert!(!state.modal_active());
    assert_eq!(state.input, "second prompt\nsecond line");
    assert_eq!(state.cursor_position, state.input.len());
    assert!(state.status_message.starts_with("↺ Editing prompt 2"));
    // Picking cuts nothing, in memory or in storage.
    assert_eq!(backtrack_contents(&app), before);
    assert_eq!(backtrack_stored_rows(&app), stored_before);

    state.input = "second prompt, edited".into();
    assert!(state.backtrack_settle_submit(&mut app));
    assert!(state.backtrack_edit.is_none());
    assert_eq!(
        backtrack_contents(&app),
        ["sys", "first prompt", "first reply"]
    );
    assert_eq!(app.take_pending_input_prefill(), None);
    assert_eq!(state.input, "second prompt, edited");
    assert!(state
        .recent_activity
        .last()
        .unwrap()
        .ends_with("↺ Rewound to prompt 2; sending the edit."));
    // The rewound turns stay stored but inactive, as with /undo.
    let stored: Vec<_> = before
        .iter()
        .enumerate()
        .map(|(index, c)| (c.clone(), index < 3))
        .collect();
    assert_eq!(backtrack_stored_rows(&app), stored);
    let active = hermes_agent::SessionPersistence::new(&app.state_root)
        .load_session(&app.session_id)
        .unwrap();
    assert_eq!(active.len(), 3);

    // With nothing armed a submission passes straight through.
    assert!(state.backtrack_settle_submit(&mut app));
}

#[test]
fn a_failed_or_impossible_saved_rewind_changes_nothing_and_keeps_the_edit() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_failed_or_impossible_saved_rewind_changes_nothing_and_keeps_the_edit",
    ) {
        return;
    }
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    let ui_before = app.ui_messages.len();
    let mut state = TuiState::default();
    let refuse = |app: &mut App, state: &mut TuiState| {
        state.backtrack_begin_edit(app, &backtrack_value(app, 3));
        assert!(state.backtrack_edit.is_some());
        state.input = "edited".into();
        assert!(!state.backtrack_settle_submit(app));
        assert!(
            state.status_message.starts_with("Could not rewind to prompt 2"),
            "{}",
            state.status_message
        );
        assert!(state.status_message.contains("Nothing was removed"));
        assert_eq!(state.input, "edited");
        assert!(state.backtrack_edit.is_none());
        assert_eq!(backtrack_contents(app), before);
        assert_eq!(app.ui_messages.len(), ui_before);
        assert_eq!(app.take_pending_input_prefill(), None);
    };

    // The session was never saved.
    let unsaved = tempfile::tempdir().unwrap();
    app.state_root = unsaved.path().to_path_buf();
    refuse(&mut app, &mut state);
    assert!(!app.state_root.join("sessions.db").exists());

    // The store cannot be opened.
    let broken = tempfile::tempdir().unwrap();
    app.state_root = broken.path().to_path_buf();
    std::fs::create_dir(app.state_root.join("sessions.db")).unwrap();
    refuse(&mut app, &mut state);

    // The saved session is behind the conversation (an autosave was skipped):
    // it holds 2 of the 3 prompts, so a count-based rewind would archive the
    // wrong turn.
    let behind = tempfile::tempdir().unwrap();
    app.state_root = behind.path().to_path_buf();
    backtrack_persist(&app, &app.messages[..5]);
    refuse(&mut app, &mut state);
    let stored: Vec<_> = before[..5].iter().map(|c| (c.clone(), true)).collect();
    assert_eq!(backtrack_stored_rows(&app), stored);
}

#[test]
fn cancelling_an_armed_edit_removes_nothing() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::cancelling_an_armed_edit_removes_nothing",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let before = backtrack_contents(&app);
    let mut state = TuiState::default();

    // Esc Esc with the prefill still in the composer: clear it, then cancel.
    state.backtrack_begin_edit(&app, &backtrack_value(&app, 5));
    assert_eq!(state.input, "third prompt");
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.input.is_empty());
    assert!(state.backtrack_primed);
    assert!(state.backtrack_edit.is_some());
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    assert!(state.backtrack_edit.is_none());
    assert_eq!(state.status_message, BACKTRACK_EDIT_CANCELLED);
    assert!(!state.modal_active());

    // An empty submit or a slash command cancels and still submits as usual.
    for submitted in ["   ", "/help"] {
        state.backtrack_begin_edit(&app, &backtrack_value(&app, 1));
        state.input = submitted.into();
        assert!(state.backtrack_settle_submit(&mut app));
        assert!(state.backtrack_edit.is_none());
        assert_eq!(state.status_message, BACKTRACK_EDIT_CANCELLED);
    }
    assert_eq!(backtrack_contents(&app), before);
}

#[test]
fn a_pick_from_a_history_that_changed_while_the_picker_was_open_is_refused() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_pick_from_a_history_that_changed_while_the_picker_was_open_is_refused",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let mut state = TuiState::default();
    let runtime = tokio::runtime::Runtime::new().unwrap();

    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_modal_key(backtrack_key(KeyCode::Down));
    // The first turn goes, so the second user turn is now "third prompt".
    app.messages.drain(1..3);
    let before = backtrack_contents(&app);
    assert!(matches!(
        state.handle_modal_key(backtrack_key(KeyCode::Enter)),
        ModalAction::Confirm
    ));
    runtime.block_on(process_modal_confirm(&mut state, &mut app)).unwrap();
    assert!(!state.modal_active());
    assert_eq!(state.status_message, BACKTRACK_STALE_PICK);
    assert!(state.input.is_empty());
    assert!(state.backtrack_edit.is_none());
    assert_eq!(backtrack_contents(&app), before);

    // Same-length replacement before Enter also invalidates the open picker.
    let mut app = backtrack_fixture_app();
    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_key(backtrack_key(KeyCode::Esc), &mut app);
    state.handle_modal_key(backtrack_key(KeyCode::Down));
    app.messages[3] = Message::user("replaced in place");
    let before = backtrack_contents(&app);
    assert!(matches!(
        state.handle_modal_key(backtrack_key(KeyCode::Enter)),
        ModalAction::Confirm
    ));
    runtime
        .block_on(process_modal_confirm(&mut state, &mut app))
        .unwrap();
    assert!(!state.modal_active());
    assert_eq!(state.status_message, BACKTRACK_STALE_PICK);
    assert!(state.input.is_empty());
    assert!(state.backtrack_edit.is_none());
    assert_eq!(backtrack_contents(&app), before);

    // Values that name no user message in this history arm nothing.
    let app = backtrack_fixture_app();
    let fp = format!("{:016x}", history_fingerprint(&app));
    for (case, value) in [
        format!("2:{fp}"),
        "3:0000000000000000".into(),
        format!("9:{fp}"),
        "3".into(),
        format!("x:{fp}"),
        "3:nothex".into(),
    ]
    .into_iter()
    .enumerate()
    {
        state.backtrack_begin_edit(&app, &value);
        assert!(state.backtrack_edit.is_none(), "case {case}");
        assert_eq!(state.status_message, BACKTRACK_STALE_PICK);
    }
}

#[test]
fn a_history_that_changed_after_the_pick_refuses_the_rewind_and_keeps_the_edit() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_history_that_changed_after_the_pick_refuses_the_rewind_and_keeps_the_edit",
    ) {
        return;
    }
    type HistoryChange = (&'static str, fn(&mut App));
    let changes: [HistoryChange; 5] = [
        // Same text at the same user-turn position, different message.
        ("a duplicate prompt inserted before it", |app| {
            app.messages.splice(
                3..3,
                [
                    Message::user("second prompt\nsecond line"),
                    Message::assistant("dup"),
                ],
            );
        }),
        ("an earlier prompt replaced at the same length", |app| {
            app.messages[1] = Message::user("altered first prompt");
        }),
        ("an earlier message's reasoning changed", |app| {
            app.messages[2].reasoning_content = Some("changed thought".into());
        }),
        ("the picked prompt rewritten", |app| {
            app.messages[3] = Message::user("rewritten elsewhere");
        }),
        ("another session", |app| {
            app.session_id = "another-session".into();
        }),
    ];
    for (label, change) in changes {
        let mut app = backtrack_fixture_app();
        let session_id = app.session_id.clone();
        backtrack_persist(&app, &app.messages);
        let stored_before = backtrack_stored_rows(&app);
        let mut state = TuiState::default();
        state.backtrack_begin_edit(&app, &backtrack_value(&app, 3));
        assert!(state.backtrack_edit.is_some(), "{label}");
        state.input = "edited".into();
        change(&mut app);
        let before = backtrack_contents(&app);
        assert!(!state.backtrack_settle_submit(&mut app), "{label}");
        assert!(
            state
                .status_message
                .contains("picked prompt 2; nothing was removed"),
            "{label}"
        );
        assert_eq!(state.input, "edited", "{label}");
        assert!(state.backtrack_edit.is_none(), "{label}");
        assert_eq!(backtrack_contents(&app), before, "{label}");
        app.session_id = session_id;
        assert_eq!(backtrack_stored_rows(&app), stored_before, "{label}");
    }
}

#[test]
fn can_submit_input_gates_processing_and_backtrack_settlement() {
    let mut app = backtrack_fixture_app();
    let mut state = TuiState {
        processing: true,
        ..TuiState::default()
    };
    assert!(!can_submit_input(&mut app, &mut state));
    assert!(state.status_message.contains("Still processing"));
    state.processing = false;
    state.backtrack_begin_edit(&app, &backtrack_value(&app, 3));
    state.input = "edited".into();
    app.session_id = "other".into();
    assert!(!can_submit_input(&mut app, &mut state));
    assert!(can_submit_input(&mut app, &mut state));
}
