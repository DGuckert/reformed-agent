//! Paste: what pasted text keeps, the size limit and its notice, and that a paste never sends.

use std::sync::Arc;
use std::time::Duration;

use eframe::egui::{self, accesskit, Event, ImeEvent, Key, Modifiers, ViewportId};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::Harness;
use reformed_desktop::chat::{ChatState, SessionLifecycle, SubmitState, MAX_MESSAGE_BYTES};
use reformed_desktop::onboarding::OnboardingFlow;
use reformed_desktop::ui::{self, AppState, UiAction};

const DRAFT: &str = "next draft";
const TOO_MUCH: &str = "That is too much text to paste at once.";
const NOTICE: Duration = Duration::from_secs(5);

/// A ready chat with `draft` in the composer.
fn app(draft: &str) -> AppState {
    let mut chat = ChatState::new().snapshot();
    chat.lifecycle = SessionLifecycle::Ready {
        run: 1,
        session_id: "s-paste".into(),
        epoch: "ep-1".into(),
    };
    chat.submit = SubmitState::Idle;
    let mut state = AppState::default();
    state.chat = Some(chat);
    state.composer = draft.into();
    state
}

fn open(state: AppState) -> Harness<'static, AppState> {
    let mut harness = Harness::builder()
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    harness.run();
    harness
}

/// Opens `state` with the message box focused.
fn composing(state: AppState) -> Harness<'static, AppState> {
    let mut harness = open(state);
    harness
        .get_by_role(accesskit::Role::MultilineTextInput)
        .focus();
    harness.run();
    harness
}

/// Delivers `events` in one frame, then lets the window settle.
fn send(harness: &mut Harness<'static, AppState>, events: impl IntoIterator<Item = Event>) {
    harness.input_mut().events.extend(events);
    harness.run();
}

fn paste(text: &str) -> Event {
    Event::Paste(text.into())
}

fn enter() -> Event {
    Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

/// One byte more than a message may hold.
fn over_the_limit() -> String {
    "a".repeat(MAX_MESSAGE_BYTES + 1)
}

fn notice_shown(harness: &Harness<'static, AppState>) -> bool {
    harness.query_by_label(TOO_MUCH).is_some()
}

fn repaint_delay(harness: &Harness<'static, AppState>) -> Duration {
    let viewports = &harness.output().viewport_output;
    viewports[&ViewportId::ROOT].repaint_delay
}

#[test]
fn pasted_text_reaches_the_draft_without_control_characters() {
    let pasted = [
        "\u{1b}[31mred\u{1b}[0m and \u{1b}]52;c;aGk=\u{7}clip",
        " nul\u{0} del\u{7f} c1\u{85}\r\n",
        "tab\there \u{1f469}\u{200d}\u{1f4bb} \u{5e9}\u{5dc}\u{5d5}\u{5dd}",
        " caf\u{e9} cafe\u{301}",
    ]
    .concat();
    let expected = [
        "[31mred[0m and ]52;c;aGk=clip",
        " nul del c1\r\n",
        "tab\there \u{1f469}\u{200d}\u{1f4bb} \u{5e9}\u{5dc}\u{5d5}\u{5dd}",
        " caf\u{e9} cafe\u{301}",
    ]
    .concat();
    let mut harness = composing(app(""));
    send(&mut harness, [paste(&pasted)]);
    let state = harness.state_mut();
    assert_eq!(state.composer, expected);
    let actions = state.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn a_paste_larger_than_a_message_is_refused_whole_and_says_so() {
    let mut harness = composing(app(DRAFT));
    assert!(!notice_shown(&harness));
    // Over the limit only by a control character that would be left out: size is measured first.
    let pasted = format!("{}\u{1b}", "a".repeat(MAX_MESSAGE_BYTES));
    send(&mut harness, [paste(&pasted)]);
    assert!(harness.state().composer == DRAFT, "the draft changed");
    assert!(notice_shown(&harness));
    let actions = harness.state_mut().take_actions();
    assert!(actions.is_empty(), "{actions:?}");
    // The message box still had focus, so a paste that fits lands.
    send(&mut harness, [paste("!")]);
    assert_eq!(harness.state().composer, format!("{DRAFT}!"));
}

#[test]
fn a_paste_of_exactly_the_limit_is_not_refused() {
    // Two bytes a character, so a limit counted in characters would differ.
    let exact = "\u{e9}".repeat(MAX_MESSAGE_BYTES / 2);
    assert_eq!(exact.len(), MAX_MESSAGE_BYTES);
    let mut harness = open(app(DRAFT));
    send(&mut harness, [paste(&exact)]);
    assert!(!notice_shown(&harness));
    send(&mut harness, [paste(&format!("{exact}a"))]);
    assert!(notice_shown(&harness));
    assert_eq!(harness.state().composer, DRAFT);
}

#[test]
fn the_too_long_notice_goes_away_by_itself() {
    let mut harness = composing(app(DRAFT));
    let message_box = |harness: &Harness<'static, AppState>| {
        harness
            .get_by_role(accesskit::Role::MultilineTextInput)
            .rect()
    };
    let before = message_box(&harness);
    send(&mut harness, [paste(&over_the_limit())]);
    assert!(notice_shown(&harness));
    // The notice lies over the window, so nothing under it moves.
    assert_eq!(message_box(&harness), before);
    // Each frame moves the harness clock on by a quarter of a second.
    for _ in 0..21 {
        harness.step();
    }
    assert!(!notice_shown(&harness));
    assert_eq!(message_box(&harness), before);
    // The message box kept the keyboard throughout.
    send(&mut harness, [paste("!")]);
    assert_eq!(harness.state().composer, format!("{DRAFT}!"));
}

#[test]
fn the_window_repaints_itself_when_the_paste_notice_ends() {
    let mut harness = open(app(DRAFT));
    let idle = repaint_delay(&harness);
    assert!(idle > NOTICE, "{idle:?}");
    send(&mut harness, [paste(&over_the_limit())]);
    assert!(notice_shown(&harness));
    let delay = repaint_delay(&harness);
    assert!(delay > Duration::ZERO, "{delay:?}");
    assert!(delay <= NOTICE, "{delay:?}");
}

#[test]
fn pasting_text_that_ends_in_a_new_line_does_not_send_it() {
    let mut harness = composing(app(""));
    send(&mut harness, [paste("first line\n")]);
    let state = harness.state_mut();
    assert_eq!(state.composer, "first line\n");
    let actions = state.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn a_paste_and_enter_in_one_frame_send_the_draft_as_typed_text_would() {
    // From an empty draft only typed text counts, so there the Enter adds a new line instead.
    let sent = |input: Event| {
        let mut harness = composing(app(DRAFT));
        send(&mut harness, [input, enter()]);
        harness.state_mut().take_actions()
    };
    let expected = [UiAction::Submit(format!("{DRAFT} and more"))];
    assert_eq!(sent(Event::Text(" and more".into())), expected);
    assert_eq!(sent(paste(" and more")), expected);
}

#[test]
fn a_paste_during_input_method_composition_is_inserted_and_sends_nothing() {
    let mut harness = composing(app(""));
    let preedit = ImeEvent::Preedit {
        text: "ni".into(),
        active_range_chars: None,
    };
    send(&mut harness, [Event::Ime(preedit)]);
    send(&mut harness, [paste("pasted\n")]);
    let state = harness.state_mut();
    assert!(state.composer.contains("pasted\n"), "{:?}", state.composer);
    let actions = state.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn a_pasted_image_changes_nothing() {
    let mut harness = composing(app(DRAFT));
    let image = egui::ColorImage::filled([2, 2], egui::Color32::RED);
    send(&mut harness, [Event::PasteImage(Arc::new(image))]);
    assert!(!notice_shown(&harness));
    let state = harness.state_mut();
    assert_eq!(state.composer, DRAFT);
    let actions = state.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn a_paste_too_long_is_refused_in_the_api_key_field_too() {
    let mut state = app("");
    state.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut harness = open(state);
    harness.get_by_label("OpenAI").click();
    harness.run();
    harness
        .get_by_role_and_label(accesskit::Role::PasswordInput, "API key")
        .click();
    harness.run();
    send(&mut harness, [paste(&over_the_limit())]);
    assert_eq!(harness.state().onboarding.api_key(), "");
    assert!(notice_shown(&harness));
    // The key field still had focus, so a paste that fits lands, without its control character.
    send(&mut harness, [paste("sk-test\u{1b}")]);
    assert_eq!(harness.state().onboarding.api_key(), "sk-test");
}

/// Middle-click pastes `text` into the message box, which takes it only under the pointer.
fn middle_click_paste(harness: &mut Harness<'static, AppState>, text: String) {
    let message_box = harness.get_by_role(accesskit::Role::MultilineTextInput);
    let pos = message_box.rect().center();
    message_box.hover();
    harness.run();
    send(harness, [Event::MiddleClickPaste { pos, text }]);
}

#[test]
fn a_middle_click_paste_too_long_is_refused_too() {
    let mut harness = open(app(DRAFT));
    middle_click_paste(&mut harness, over_the_limit());
    assert!(notice_shown(&harness));
    assert_eq!(harness.state().composer, DRAFT);
}

#[test]
fn a_middle_click_paste_loses_control_characters_too() {
    let mut harness = open(app(""));
    middle_click_paste(&mut harness, "mid\u{1b}dle\u{7}".into());
    assert_eq!(harness.state().composer, "middle");
}

#[test]
fn a_pasted_api_key_loses_its_spaces_and_line_breaks() {
    let mut state = app("");
    state.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut harness = open(state);
    harness.get_by_label("OpenAI").click();
    harness.run();
    harness
        .get_by_role_and_label(accesskit::Role::PasswordInput, "API key")
        .click();
    harness.run();
    send(&mut harness, [paste(" sk-abc\r\n def\t")]);
    assert_eq!(harness.state().onboarding.api_key(), "sk-abcdef");
}

#[test]
fn the_paste_notice_is_announced_to_assistive_technology() {
    let mut harness = open(app(DRAFT));
    send(&mut harness, [paste(&over_the_limit())]);
    let notice = harness.get_by_label(TOO_MUCH).accesskit_node();
    assert_eq!(notice.live(), accesskit::Live::Polite);
}

#[test]
fn pastes_in_one_frame_share_the_limit() {
    // Each fits alone; the third would take the frame past the limit.
    let piece = "a".repeat(MAX_MESSAGE_BYTES / 3 + 1);
    let mut harness = composing(app(DRAFT));
    send(&mut harness, [paste(&piece), paste(&piece), paste(&piece)]);
    assert!(notice_shown(&harness));
    assert_eq!(harness.state().composer, format!("{DRAFT}{piece}{piece}"));
}

#[test]
fn pastes_that_fill_the_limit_exactly_in_one_frame_are_not_refused() {
    let half = "a".repeat(MAX_MESSAGE_BYTES / 2);
    let mut harness = open(app(DRAFT));
    send(&mut harness, [paste(&half), paste(&half)]);
    assert!(!notice_shown(&harness));
    send(&mut harness, [paste(&half), paste(&half), paste("a")]);
    assert!(notice_shown(&harness));
}
