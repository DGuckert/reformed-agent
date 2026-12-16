//! The Model and Effort lists on the Send row: long names, open lists in the smallest window,
//! Esc, errors and choices.
use super::*;

/// A 60-character model name and a 30-character effort name, as a gateway may send.
const LONG_MODEL: &str = "gateway:an-extraordinarily-long-model-name-for-testing-width";
const LONG_EFFORT: &str = "an-unusually-long-effort-level";

#[test]
fn the_send_row_stays_on_one_line_in_the_smallest_window_with_long_names_whilst_the_reply_streams()
{
    let smallest = native_options().viewport.min_inner_size;
    let smallest = smallest.expect("the app sets a minimum window size");
    let mut harness = window(SIX_LINES, true, 1.0, smallest, true);
    enable_selectors(&mut harness, vec![LONG_MODEL.into()]);
    let defaults = &mut harness.state_mut().chat.as_mut().expect("a chat").defaults;
    defaults.model = Some(LONG_MODEL.into());
    defaults.reasoning_effort = Some(LONG_EFFORT.into());
    harness.run();
    assert_send_row_inside(&harness, true);
    for (name, text) in [
        ("Model", format!("Model: {LONG_MODEL}")),
        ("Effort", format!("Effort: {LONG_EFFORT}")),
    ] {
        // A cut name keeps its full text as the selector's screen-reader value.
        let node = harness.get_by_label(name);
        assert!(!node.accesskit_node().is_disabled());
        assert_eq!(node.value().as_deref(), Some(text.as_str()));
        assert_eq!(
            text_shown_after_hovering(&mut harness, name, &text),
            1,
            "hovering the cut selector '{text}' shows its full name"
        );
    }
}

/// A model name that fits beside every standard effort at the default size in any likely font.
const FITTING_MODEL: &str = "gpt-5.4";

#[test]
fn a_model_name_that_fits_and_every_standard_effort_show_in_full_whilst_the_reply_streams() {
    for effort in DEFAULT_REASONING_EFFORTS {
        let mut harness = window(SIX_LINES, true, 1.0, SIZE, false);
        enable_selectors(&mut harness, vec![FITTING_MODEL.into()]);
        let defaults = &mut harness.state_mut().chat.as_mut().expect("a chat").defaults;
        defaults.model = Some(FITTING_MODEL.into());
        defaults.reasoning_effort = Some((*effort).into());
        harness.run();
        for (name, text) in [
            ("Model", format!("Model: {FITTING_MODEL}")),
            ("Effort", format!("Effort: {effort}")),
        ] {
            let width = harness.get_by_label(name).rect().width();
            let full = natural_selector_width(&harness, &text);
            assert!(
                (width - full).abs() < 1.0,
                "'{text}' is {width} wide, not its full {full}"
            );
            assert_eq!(
                text_shown_after_hovering(&mut harness, name, &text),
                0,
                "'{text}' shows in full, so hovering it adds no tooltip"
            );
        }
    }
}

/// 12 long model names, as a gateway may offer; the last is wider than the window.
fn long_models() -> Vec<String> {
    let mut models: Vec<String> = (1..=11)
        .map(|i| format!("gateway:an-extraordinarily-long-model-name-number-{i:02}"))
        .collect();
    models.push(format!(
        "gateway:{}",
        "a-model-name-wider-than-the-window-".repeat(4)
    ));
    models
}

/// The smallest window with a six-line draft whilst the reply streams, its defaults loaded and
/// 12 long model names on offer, with the list behind the selector labelled `selector` opened by a
/// click.
fn smallest_window_with_open_list(selector: &str) -> Harness<'static, AppState> {
    let smallest = native_options().viewport.min_inner_size;
    let smallest = smallest.expect("the app sets a minimum window size");
    let mut harness = window(SIX_LINES, true, 1.0, smallest, true);
    enable_selectors(&mut harness, long_models());
    harness.run();
    harness.get_by_label(selector).click();
    harness.run();
    harness
}

/// Asserts that each of `options` can be scrolled wholly into the window.
fn assert_options_reachable(harness: &mut Harness<'static, AppState>, options: &[String]) {
    let bounds = harness.ctx.viewport_rect();
    for option in options {
        harness.get_by_label(option).scroll_to_me();
        harness.run();
        let rect = harness.get_by_label(option).rect();
        assert!(
            bounds.contains_rect(rect),
            "option {option} at {rect:?} cannot be brought inside the window {bounds:?}"
        );
    }
}

#[test]
fn the_send_row_stays_put_whilst_the_model_list_is_open_in_the_smallest_window() {
    let mut harness = smallest_window_with_open_list("Model");
    assert_send_row_inside(&harness, true);
    let models = long_models();
    let options: Vec<String> = std::iter::once("Default".to_owned())
        .chain(models.iter().cloned())
        .collect();
    assert_options_reachable(&mut harness, &options);
    assert_send_row_inside(&harness, true);

    let last = &models[11];
    harness.get_by_label(last).click();
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::UpdateSessionDefaults(
            SessionDefaultsPatch::set_model(last.clone())
        )],
        "the last option, scrolled to, still selects"
    );
    assert!(
        harness.query_by_label(last).is_none(),
        "choosing closes the list"
    );
}

#[test]
fn the_send_row_stays_put_whilst_the_effort_list_is_open_in_the_smallest_window() {
    let mut harness = smallest_window_with_open_list("Effort");
    assert_send_row_inside(&harness, true);
    let options: Vec<String> = std::iter::once("Auto")
        .chain(DEFAULT_REASONING_EFFORTS.iter().copied())
        .map(str::to_owned)
        .collect();
    assert_options_reachable(&mut harness, &options);
    assert_send_row_inside(&harness, true);
}

#[test]
fn escape_closes_an_open_list_and_leaves_the_reply_streaming_until_pressed_again() {
    let mut harness = smallest_window_with_open_list("Model");
    assert!(
        harness.query_by_label("Default").is_some(),
        "the list opens"
    );
    // Two presses in one frame, as key repeat can send: both go to the list. (Kittest gives each
    // queued event a frame of its own.)
    let escape = egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    };
    harness.input_mut().events.extend([escape.clone(), escape]);
    harness.run();
    assert!(
        harness.query_by_label("Default").is_none(),
        "Escape closes the list"
    );
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![],
        "closing the list leaves the reply streaming"
    );
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert_eq!(harness.state_mut().take_actions(), vec![UiAction::StopTurn]);
}

/// A settings error longer than the smallest window, as a gateway may send.
const LONG_ERROR: &str = "the gateway rejected the update because the settings revision \
    changed whilst it was saving, so reload the defaults and choose again";

#[test]
fn a_long_settings_error_shows_as_a_short_label_on_the_send_row_in_the_smallest_window() {
    let smallest = native_options().viewport.min_inner_size;
    let smallest = smallest.expect("the app sets a minimum window size");
    let mut harness = window(SIX_LINES, true, 1.0, smallest, true);
    enable_selectors(&mut harness, vec![LONG_MODEL.into()]);
    let defaults = &mut harness.state_mut().chat.as_mut().expect("a chat").defaults;
    defaults.model = Some(LONG_MODEL.into());
    defaults.last_error = Some(LONG_ERROR.into());
    harness.run();
    assert_send_row_inside(&harness, false);
    assert!(
        harness.query_by_label("Applies next turn").is_none(),
        "the error takes the note's place"
    );
    let bounds = harness.ctx.viewport_rect();
    let send = harness.get_by_label("Send").rect();
    for label in ["Stop the reply", "Settings error"] {
        let rect = harness.get_by_label(label).rect();
        assert!(
            bounds.contains_rect(rect) && rect.top() < send.bottom() && rect.bottom() > send.top(),
            "{label} at {rect:?} is not on Send's line {send:?} inside the window {bounds:?}"
        );
    }
    harness.get_by_label("Effort").focus();
    harness.run();
    harness.key_press(egui::Key::Tab);
    harness.run();
    assert!(
        harness.query_by_label(LONG_ERROR).is_some(),
        "tabbing to the error shows the full message without a pointer"
    );
    harness.key_press(egui::Key::Tab);
    harness.run();
    assert!(harness.query_by_label(LONG_ERROR).is_none());
    assert!(harness.state_mut().take_actions().is_empty());
    assert_eq!(
        text_shown_after_hovering(&mut harness, "Settings error", "Settings error"),
        1,
        "the short label stays as it is"
    );
    assert_eq!(
        harness
            .get_by_label("Settings error")
            .accesskit_node()
            .description()
            .as_deref(),
        Some(LONG_ERROR),
        "screen readers can reach the full error"
    );
    assert!(
        harness.query_by_label(LONG_ERROR).is_some(),
        "hovering the label shows the full error"
    );
}

#[test]
fn choosing_the_current_option_sends_nothing() {
    let mut harness = smallest_window_with_open_list("Effort");
    harness.get_by_label("high").click();
    harness.run();
    assert_eq!(harness.state_mut().take_actions(), vec![]);
}

#[test]
fn an_open_list_stops_taking_choices_once_its_selector_is_disabled() {
    let mut harness = smallest_window_with_open_list("Model");
    let defaults = &mut harness.state_mut().chat.as_mut().expect("a chat").defaults;
    defaults.updating = true;
    harness.run();
    harness.get_by_label(&long_models()[0]).click();
    harness.run();
    assert_eq!(harness.state_mut().take_actions(), vec![]);
}

#[test]
fn keyboard_opens_selects_and_dismisses_the_effort_list() {
    let mut harness = window(ONE_LINE, false, 1.0, SIZE, true);
    enable_selectors(&mut harness, vec![FITTING_MODEL.into()]);
    harness.run();

    // Open the Effort list via keyboard focus + Space, then dismiss with Escape.
    harness.get_by_label("Effort").focus();
    harness.run();
    harness.key_press(egui::Key::Space);
    harness.run();
    assert!(
        harness.query_by_label("Auto").is_some(),
        "Space opens the focused Effort list"
    );
    harness.key_press(egui::Key::Escape);
    harness.run();
    assert!(
        harness.query_by_label("Auto").is_none(),
        "Escape dismisses the keyboard-opened list"
    );
    assert_eq!(harness.state_mut().take_actions(), vec![]);

    // Reopen via keyboard, Tab/Arrow into the popup, and press Enter on a different option.
    harness.get_by_label("Effort").focus();
    harness.run();
    harness.key_press(egui::Key::Enter);
    harness.run();
    assert!(harness.query_by_label("low").is_some());
    harness.get_by_label("low").focus();
    harness.run();
    harness.key_press(egui::Key::Enter);
    harness.run();
    assert_eq!(
        harness.state_mut().take_actions(),
        vec![UiAction::UpdateSessionDefaults(
            SessionDefaultsPatch::set_effort(Some("low".into()))
        )],
        "Enter selects the focused option"
    );
    assert!(
        harness.query_by_label("low").is_none(),
        "selecting via keyboard closes the list"
    );
}

#[test]
fn replacing_or_emptying_available_models_while_open_drops_removed_options() {
    let mut harness = window(ONE_LINE, false, 1.0, SIZE, true);
    enable_selectors(&mut harness, vec!["model-a".into(), "model-b".into()]);
    harness.run();
    harness.get_by_label("Model").click();
    harness.run();
    assert!(harness.query_by_label("model-a").is_some());

    // Replace the list whilst the popup stays open: removed options disappear immediately.
    harness
        .state_mut()
        .chat
        .as_mut()
        .expect("a chat")
        .defaults
        .available_models = vec!["model-c".into()];
    harness.run();
    assert!(
        harness.query_by_label("model-a").is_none(),
        "removed option cannot remain selectable"
    );
    assert!(harness.query_by_label("model-c").is_some());

    // Emptying available_models disables the selector and prevents stale patches.
    harness
        .state_mut()
        .chat
        .as_mut()
        .expect("a chat")
        .defaults
        .available_models
        .clear();
    harness.run();
    assert!(harness.query_by_label("model-c").is_none());
    assert!(harness.get_by_label("Model").accesskit_node().is_disabled());
    assert_eq!(harness.state_mut().take_actions(), vec![]);
}

#[test]
fn resizing_the_window_with_an_open_list_keeps_the_send_row_and_options_inside() {
    let smallest = native_options()
        .viewport
        .min_inner_size
        .expect("the app sets a minimum window size");
    let mut harness = window(SIX_LINES, true, 1.0, SIZE, true);
    enable_selectors(&mut harness, vec![FITTING_MODEL.into(), LONG_MODEL.into()]);
    harness.run();
    harness.get_by_label("Model").click();
    harness.run();
    assert!(harness.query_by_label(LONG_MODEL).is_some());

    for target_size in [smallest, egui::vec2(1024.0, 720.0)] {
        harness.set_size(target_size);
        harness.run();
        assert_send_row_inside(&harness, true);
        assert_options_reachable(&mut harness, &[FITTING_MODEL.into(), LONG_MODEL.into()]);
    }
}

#[test]
fn escape_dismissal_preserves_keyboard_submission_and_stop_after_focus_changes() {
    // 1. Idle chat: Escape closes the popup, then Enter in the composer still submits.
    let mut idle = window("hello from keyboard", false, 1.0, SIZE, true);
    enable_selectors(&mut idle, vec![FITTING_MODEL.into()]);
    idle.run();
    idle.get_by_label("Model").click();
    idle.run();
    assert!(idle.query_by_label(FITTING_MODEL).is_some());
    idle.key_press(egui::Key::Escape);
    idle.run();
    assert!(idle.query_by_label(FITTING_MODEL).is_none());
    assert_eq!(idle.state_mut().take_actions(), vec![]);
    idle.get_by_role(accesskit::Role::MultilineTextInput)
        .focus();
    idle.run();
    idle.key_press(egui::Key::Enter);
    idle.run();
    assert_eq!(
        idle.state_mut().take_actions(),
        vec![UiAction::Submit("hello from keyboard".into())],
        "keyboard submission still works after Escape closes a popup"
    );

    // 2. Streaming chat: Escape closes the popup, focus moves to composer, next Escape stops.
    let mut streaming = smallest_window_with_open_list("Effort");
    streaming.key_press(egui::Key::Escape);
    streaming.run();
    assert!(streaming.query_by_label("Auto").is_none());
    assert_eq!(streaming.state_mut().take_actions(), vec![]);
    streaming
        .get_by_role(accesskit::Role::MultilineTextInput)
        .focus();
    streaming.run();
    streaming.key_press(egui::Key::Escape);
    streaming.run();
    assert_eq!(
        streaming.state_mut().take_actions(),
        vec![UiAction::StopTurn],
        "Escape still stops a streaming turn after focus changes"
    );
}
