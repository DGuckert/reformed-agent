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
    assert_eq!(modal.selected_item().unwrap().value, "2");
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
fn esc_esc_during_a_running_turn_does_nothing() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::esc_esc_during_a_running_turn_does_nothing",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let mut state = TuiState::default();
    assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
    state.processing = true;
    for _ in 0..3 {
        assert!(!state.handle_key(backtrack_key(KeyCode::Esc), &mut app));
        assert!(!state.backtrack_primed);
        assert!(!state.modal_active());
    }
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
fn picking_a_prompt_prefills_it_and_cuts_nothing_until_the_edit_is_sent() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::picking_a_prompt_prefills_it_and_cuts_nothing_until_the_edit_is_sent",
    ) {
        return;
    }
    use crossterm::event::KeyCode;
    let mut app = backtrack_fixture_app();
    let persistence = hermes_agent::SessionPersistence::new(&app.state_root);
    persistence
        .persist_session(&app.session_id, &app.messages, None, Some("cli"), None, None)
        .unwrap();
    let before = backtrack_contents(&app);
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
    assert_eq!(backtrack_contents(&app), before);
    assert_eq!(persistence.load_session(&app.session_id).unwrap().len(), 7);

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
    // The later turns are archived on disk, as with /undo.
    assert_eq!(persistence.load_session(&app.session_id).unwrap().len(), 3);
    let recent = persistence
        .list_recent_user_messages(&app.session_id, 5)
        .unwrap();
    let recent: Vec<_> = recent.iter().filter_map(|r| r.content.as_deref()).collect();
    assert_eq!(recent, ["first prompt"]);

    // With nothing armed a submission passes straight through.
    assert!(state.backtrack_settle_submit(&mut app));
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
    state.backtrack_begin_edit(&app, 2);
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
        state.backtrack_begin_edit(&app, 0);
        state.input = submitted.into();
        assert!(state.backtrack_settle_submit(&mut app));
        assert!(state.backtrack_edit.is_none());
        assert_eq!(state.status_message, BACKTRACK_EDIT_CANCELLED);
    }
    assert_eq!(backtrack_contents(&app), before);
}

#[test]
fn a_changed_session_refuses_the_rewind_and_keeps_the_edit() {
    if !crate::isolated_test_profile::enter(
        "tui::tests::a_changed_session_refuses_the_rewind_and_keeps_the_edit",
    ) {
        return;
    }
    let mut app = backtrack_fixture_app();
    let mut state = TuiState::default();

    state.backtrack_begin_edit(&app, 1);
    state.input = "edited".into();
    app.messages[3] = Message::user("rewritten elsewhere");
    let before = backtrack_contents(&app);
    assert!(!state.backtrack_settle_submit(&mut app));
    assert!(state.status_message.contains("picked prompt 2; nothing was removed"));
    assert_eq!(state.input, "edited");
    assert!(state.backtrack_edit.is_none());
    assert_eq!(backtrack_contents(&app), before);

    state.backtrack_begin_edit(&app, 0);
    state.input = "edited".into();
    app.session_id = "another-session".into();
    assert!(!state.backtrack_settle_submit(&mut app));
    assert_eq!(backtrack_contents(&app), before);

    // A pick whose prompt vanished arms nothing.
    state.backtrack_begin_edit(&app, 9);
    assert!(state.backtrack_edit.is_none());
    assert_eq!(state.status_message, BACKTRACK_NO_PREVIOUS);
}
