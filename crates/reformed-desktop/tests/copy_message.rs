//! Copy on transcript rows: which rows offer it, what reaches the clipboard, how the button
//! confirms and that it stays in place and within reach.

use std::time::Duration;

use eframe::egui::{self, accesskit, Key, OutputCommand, ViewportId};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::{Harness, Node};
use reformed_desktop::chat::{
    ChatMessage, ChatState, MessageStatus, Role, SessionLifecycle, SubmitState,
};
use reformed_desktop::onboarding::OnboardingFlow;
use reformed_desktop::ui::{self, AppState};

const DRAFT: &str = "next draft";
const YOU: &str = "Copy your message";
const REPLY: &str = "Copy the reply";
const NOTICE: &str = "Copy the notice";
const ERROR: &str = "Copy the error";
const COPIED: &str = "Copied";
const STOP: &str = "Stop the reply";
const CONFIRMATION: Duration = Duration::from_secs(2);

/// The app and every text it put on the clipboard.
struct Window {
    app: AppState,
    copied: Vec<String>,
}

/// Draws a frame and keeps its clipboard commands, which the next frame's output replaces.
fn frame(ui: &mut egui::Ui, window: &mut Window) {
    ui::show(ui, &mut window.app);
    ui.ctx().output(|output| {
        for command in &output.commands {
            if let OutputCommand::CopyText(text) = command {
                window.copied.push(text.clone());
            }
        }
    });
}

fn streaming() -> SubmitState {
    SubmitState::Streaming {
        op_id: "op-1".into(),
        run: 1,
        session_id: "s-copy".into(),
        epoch: "ep-1".into(),
        prompt: "hello".into(),
        admission_id: Some("adm-1".into()),
    }
}

/// A ready chat showing `transcript`, with a draft in the composer.
fn app(submit: SubmitState, transcript: Vec<ChatMessage>) -> AppState {
    let mut chat = ChatState::new().snapshot();
    chat.lifecycle = SessionLifecycle::Ready {
        run: 1,
        session_id: "s-copy".into(),
        epoch: "ep-1".into(),
    };
    chat.submit = submit;
    chat.transcript = transcript;
    let mut state = AppState::default();
    state.chat = Some(chat);
    state.composer = DRAFT.into();
    state
}

/// A transcript row whose id is its text.
fn message(role: Role, content: &str, status: MessageStatus) -> ChatMessage {
    ChatMessage {
        id: content.into(),
        role,
        content: content.into(),
        status,
        tools: Vec::new(),
    }
}

fn reply(content: &str) -> ChatMessage {
    message(Role::Assistant, content, MessageStatus::Complete)
}

fn open(state: AppState) -> Harness<'static, Window> {
    open_sized(state, egui::vec2(800.0, 600.0))
}

fn open_sized(state: AppState, size: egui::Vec2) -> Harness<'static, Window> {
    let window = Window {
        app: state,
        copied: Vec::new(),
    };
    let mut harness = Harness::builder()
        .with_size(size)
        .allow_missing_glyphs()
        .build_ui_state(frame, window);
    harness.run();
    harness
}

/// Every Copy or Copied button in the window.
fn copy_buttons<'h>(harness: &'h Harness<'static, Window>) -> Vec<Node<'h>> {
    harness
        .query_all_by(|node| {
            node.role() == accesskit::Role::Button
                && node.label().is_some_and(|label| label.starts_with("Cop"))
        })
        .collect()
}

/// The Copy or Copied button level with the row whose text is `row`.
fn button_beside<'h>(harness: &'h Harness<'static, Window>, row: &str) -> Option<Node<'h>> {
    let top = harness.get_by_label(row).rect().top();
    copy_buttons(harness)
        .into_iter()
        .find(|button| (button.rect().top() - top).abs() <= 2.0)
}

/// The accessible name of the button beside `row`, if the row has one.
fn copy_beside(harness: &Harness<'static, Window>, row: &str) -> Option<String> {
    let button = button_beside(harness, row)?;
    button.accesskit_node().label()
}

fn repaint_delay(harness: &Harness<'static, Window>) -> Duration {
    let viewports = &harness.output().viewport_output;
    viewports[&ViewportId::ROOT].repaint_delay
}

#[test]
fn copy_is_offered_only_on_rows_that_have_stopped_changing() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        reply("Answer"),
        message(Role::Assistant, "Half an answer", MessageStatus::Failed),
        message(Role::Error, "It broke.", MessageStatus::Failed),
        message(Role::System, "Stopped", MessageStatus::Complete),
        message(Role::Assistant, "Still typing", MessageStatus::Streaming),
    ];
    let harness = open(app(SubmitState::Idle, transcript));
    for (row, offered) in [
        ("You: Question", Some(YOU)),
        ("Assistant: Answer", Some(REPLY)),
        ("Assistant: Half an answer (failed)", Some(REPLY)),
        ("Error: It broke. (failed)", Some(ERROR)),
        ("System: Stopped", Some(NOTICE)),
        ("Assistant: Still typing ...", None),
    ] {
        assert_eq!(copy_beside(&harness, row).as_deref(), offered, "{row}");
    }
    assert_eq!(copy_buttons(&harness).len(), 5);
}

#[test]
fn a_row_with_nothing_to_copy_offers_no_copy() {
    let controls = "\u{1b}\u{0}\u{7}\u{7f}\u{85}";
    let transcript = vec![
        message(Role::User, "", MessageStatus::Complete),
        message(Role::System, controls, MessageStatus::Complete),
        message(Role::Assistant, "  \t\n \r\n", MessageStatus::Complete),
        reply("Answer"),
    ];
    let harness = open(app(SubmitState::Idle, transcript));
    assert_eq!(copy_buttons(&harness).len(), 1);
    let answer = copy_beside(&harness, "Assistant: Answer");
    assert_eq!(answer.as_deref(), Some(REPLY));
}

#[test]
fn a_click_on_copy_puts_exactly_that_rows_text_on_the_clipboard_once() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        message(Role::Assistant, "Half an answer", MessageStatus::Failed),
        message(Role::Error, "It broke.", MessageStatus::Failed),
    ];
    let mut harness = open(app(SubmitState::Idle, transcript));
    harness.get_by_label(REPLY).click();
    harness.run();
    assert_eq!(harness.state().copied, ["Half an answer"]);
}

#[test]
fn copy_keeps_new_lines_and_tabs_and_leaves_out_other_control_characters() {
    let stored = [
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
    let mut harness = open(app(SubmitState::Idle, vec![reply(&stored)]));
    harness.get_by_label(REPLY).click();
    harness.run();
    assert_eq!(harness.state().copied, [expected]);
}

#[test]
fn copy_confirms_with_copied_then_offers_copy_again() {
    // Both rows have the id 'Answer', so only the role tells them apart.
    let transcript = vec![
        message(Role::User, "Answer", MessageStatus::Complete),
        reply("Answer"),
    ];
    let mut harness = open(app(SubmitState::Idle, transcript));
    let (mine, theirs) = ("You: Answer", "Assistant: Answer");
    harness.get_by_label(REPLY).click();
    harness.run();
    assert_eq!(copy_beside(&harness, theirs).as_deref(), Some(COPIED));
    assert_eq!(copy_beside(&harness, mine).as_deref(), Some(YOU));
    // Each frame moves the harness clock on by a quarter of a second.
    for _ in 0..9 {
        harness.step();
    }
    assert_eq!(copy_beside(&harness, theirs).as_deref(), Some(REPLY));
    assert_eq!(harness.state().copied, ["Answer"]);
}

#[test]
fn the_window_repaints_itself_when_the_confirmation_ends() {
    let mut harness = open(app(SubmitState::Idle, vec![reply("Answer")]));
    let idle = repaint_delay(&harness);
    assert!(idle > CONFIRMATION, "{idle:?}");
    harness.get_by_label(REPLY).click();
    harness.run();
    let answer = copy_beside(&harness, "Assistant: Answer");
    assert_eq!(answer.as_deref(), Some(COPIED));
    let delay = repaint_delay(&harness);
    assert!(delay > Duration::ZERO, "{delay:?}");
    assert!(delay <= CONFIRMATION, "{delay:?}");
}

#[test]
fn the_message_text_does_not_move_when_copy_becomes_copied() {
    let long = ["Long reply"; 60].join(" ");
    let row = format!("Assistant: {long}");
    let mut harness = open(app(SubmitState::Idle, vec![reply(&long)]));
    let text = harness.get_by_label(&row).rect();
    let button = harness.get_by_label(REPLY).rect();
    assert!(text.height() > 2.0 * button.height(), "{text:?}");
    harness.get_by_label(REPLY).click();
    harness.run();
    assert_eq!(harness.get_by_label(&row).rect(), text);
    assert_eq!(harness.get_by_label(COPIED).rect(), button);
}

#[test]
fn the_desktop_is_built_with_the_system_clipboard() {
    let manifest = include_str!("../Cargo.toml");
    let line = manifest
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("egui-winit"))
        .unwrap();
    assert!(line.contains("features"), "{line}");
    assert!(line.contains("\"arboard\""), "{line}");
    let version = |name: &str| {
        let line = manifest.lines().find(|l| l.starts_with(name)).unwrap();
        let (_, rest) = line.split_once("version = \"").unwrap();
        rest.split('"').next().unwrap()
    };
    assert_eq!(
        version("eframe"),
        version("egui-winit"),
        "egui-winit must match eframe, or the clipboard goes into a second, unused egui-winit"
    );
}

#[test]
fn copying_leaves_the_draft_the_transcript_and_the_turn_untouched() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        reply("Answer"),
    ];
    let mut harness = open(app(SubmitState::Idle, transcript));
    let before = harness.state().app.chat.clone();
    harness.get_by_label(REPLY).click();
    harness.run();
    let window = harness.state_mut();
    assert_eq!(window.copied, ["Answer"]);
    assert_eq!(window.app.composer, DRAFT);
    assert_eq!(window.app.chat, before);
    let actions = window.app.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn copy_works_whilst_another_turn_streams() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        message(Role::Assistant, "Partial", MessageStatus::Streaming),
    ];
    let mut harness = open(app(streaming(), transcript));
    harness.get_by_label(YOU).click();
    harness.run();
    assert!(!harness.get_by_label(STOP).accesskit_node().is_disabled());
    let window = harness.state_mut();
    assert_eq!(window.copied, ["Question"]);
    let actions = window.app.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn enter_or_space_on_a_focused_copy_button_copies_without_sending_the_draft() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        reply("Answer"),
    ];
    let mut harness = open(app(SubmitState::Idle, transcript));
    harness.get_by_label(REPLY).focus();
    harness.run();
    harness.key_press(Key::Enter);
    harness.run();
    assert_eq!(harness.state().copied, ["Answer"]);
    harness.get_by_label(YOU).focus();
    harness.run();
    harness.key_press(Key::Space);
    harness.run();
    let window = harness.state_mut();
    assert_eq!(window.copied, ["Answer", "Question"]);
    assert_eq!(window.app.composer, DRAFT);
    let actions = window.app.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn an_assistive_click_copies_too() {
    let mut harness = open(app(SubmitState::Idle, vec![reply("Answer")]));
    harness.get_by_label(REPLY).click_accesskit();
    harness.run();
    assert_eq!(harness.state().copied, ["Answer"]);
}

#[test]
fn a_long_message_is_copied_whole() {
    let line = "Gr\u{fc}\u{df}e, \u{4e16}\u{754c} \u{1f469}\u{200d}\u{1f4bb}\n";
    let long = line.repeat(2400);
    assert!(long.len() > 64 * 1024);
    let mut harness = open(app(SubmitState::Idle, vec![reply(&long)]));
    // The row is taller than the window and its button is scrolled out of view.
    harness.get_by_label(REPLY).click_accesskit();
    harness.run();
    assert!(harness.state().copied == [long], "the copy differs");
}

#[test]
fn copy_is_unavailable_behind_the_first_run_dialog() {
    let transcript = vec![
        message(Role::User, "Question", MessageStatus::Complete),
        reply("Answer"),
    ];
    let mut blocked = app(SubmitState::Idle, transcript);
    blocked.onboarding = OnboardingFlow::open_if_needed(false, false);
    let mut harness = open(blocked);
    assert_eq!(copy_buttons(&harness).len(), 2);
    for button in copy_buttons(&harness) {
        assert!(button.accesskit_node().is_disabled());
    }
    harness.get_by_label(REPLY).click_accesskit();
    harness.run();
    assert!(harness.state().copied.is_empty());
}

#[test]
fn a_wrapped_row_keeps_its_text_clear_of_the_copy_button() {
    let long = ["Long reply"; 30].join(" ");
    let row = format!("Assistant: {long}");
    let transcript = vec![
        reply(&long),
        message(Role::Assistant, "Still typing", MessageStatus::Streaming),
    ];
    let size = egui::vec2(400.0, 600.0);
    let harness = open_sized(app(SubmitState::Idle, transcript), size);
    let text = harness.get_by_label(&row).rect();
    let button = harness.get_by_label(REPLY).rect();
    let plain = harness.get_by_label("Assistant: Still typing ...").rect();
    assert!(text.height() > 2.0 * plain.height(), "{text:?}");
    assert!(!text.intersects(button), "{text:?} {button:?}");
    for rect in [text, button] {
        assert!(0.0 <= rect.left() && rect.right() <= size.x, "{rect:?}");
    }
    assert!((button.top() - text.top()).abs() <= 2.0, "{button:?}");
    assert!((text.left() - plain.left()).abs() < 0.5, "{plain:?}");
}

#[test]
fn copy_stays_within_reach_in_a_small_window() {
    let size = egui::vec2(400.0, 300.0);
    let transcript = (0..20).map(|i| reply(&format!("Line {i}"))).collect();
    let mut small = app(SubmitState::Idle, transcript);
    small.composer = "l1\nl2\nl3\nl4\nl5\nl6".into();
    let mut harness = open_sized(small, size);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, size);
    let send = harness.get_by_label("Send").rect();
    assert!(screen.contains_rect(send), "Send at {send:?}");
    // The transcript's scroll area has no accessible node; it ends above the composer.
    let composer = harness.get_by_label("Message").rect().top();
    let button = button_beside(&harness, "Assistant: Line 19").unwrap();
    let rect = button.rect();
    assert!(0.0 <= rect.left() && rect.right() <= size.x, "{rect:?}");
    assert!(rect.bottom() > 0.0 && rect.top() < composer, "{rect:?}");
    button.click();
    harness.run();
    assert_eq!(harness.state().copied, ["Line 19"]);
}
