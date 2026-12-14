//! The tool calls line under a reply: what it says, what opening it lists, and that it leaves
//! the message box and Copy as they were.

use eframe::egui::{self, accesskit, Event, Key, OutputCommand};
use egui_kittest::kittest::{NodeT, Queryable};
use egui_kittest::{Harness, Node};
use reformed_desktop::chat::{
    ChatMessage, ChatState, MessageStatus, Role, SessionLifecycle, SubmitState, ToolCall,
    ToolOutcome, MAX_TOOL_CALLS,
};
use reformed_desktop::ui::{self, AppState};

const DRAFT: &str = "next draft";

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

/// A call named `name` whose id is its name.
fn call(name: &str, context: &str, outcome: ToolOutcome) -> ToolCall {
    ToolCall {
        id: name.into(),
        name: name.into(),
        context: context.into(),
        outcome,
    }
}

fn done(summary: &str) -> ToolOutcome {
    ToolOutcome::Done(summary.into())
}

/// Reply `adm-1` with `content`, in `status`, holding `tools`.
fn reply(content: &str, status: MessageStatus, tools: Vec<ToolCall>) -> ChatMessage {
    ChatMessage {
        id: "adm-1".into(),
        role: Role::Assistant,
        content: content.into(),
        status,
        tools,
    }
}

/// A ready chat showing `message`, with a draft in the composer.
fn open(message: ChatMessage) -> Harness<'static, Window> {
    let mut chat = ChatState::new().snapshot();
    chat.lifecycle = SessionLifecycle::Ready {
        run: 1,
        session_id: "s-tools".into(),
        epoch: "ep-1".into(),
    };
    chat.submit = SubmitState::Idle;
    chat.transcript = vec![message];
    let mut app = AppState::default();
    app.chat = Some(chat);
    app.composer = DRAFT.into();
    let window = Window {
        app,
        copied: Vec::new(),
    };
    let mut harness = Harness::builder()
        .with_size(egui::vec2(800.0, 600.0))
        .allow_missing_glyphs()
        .build_ui_state(frame, window);
    harness.run();
    harness
}

/// The tool calls line, if the window shows one.
fn header<'h>(harness: &'h Harness<'static, Window>) -> Option<Node<'h>> {
    harness.query_by_role(accesskit::Role::DisclosureTriangle)
}

fn header_text(harness: &Harness<'static, Window>) -> String {
    header(harness).unwrap().accesskit_node().label().unwrap()
}

fn is_open(harness: &Harness<'static, Window>) -> bool {
    let node = header(harness).unwrap();
    let expanded = node.accesskit_node().data().is_expanded();
    assert!(expanded.is_some(), "the line must say whether it is open");
    expanded == Some(true)
}

fn click_header(harness: &mut Harness<'static, Window>) {
    header(harness).unwrap().click();
    harness.run();
}

fn shown(harness: &Harness<'static, Window>, label: &str) -> bool {
    harness.query_by_label(label).is_some()
}

/// Adds `call` to the reply, as a new event would.
fn arrive(harness: &mut Harness<'static, Window>, call: ToolCall) {
    let chat = harness.state_mut().app.chat.as_mut().unwrap();
    chat.transcript[0].tools.push(call);
    harness.run();
}

/// Types `text` into the focused field.
fn type_text(harness: &mut Harness<'static, Window>, text: &str) {
    harness.input_mut().events.push(Event::Text(text.into()));
    harness.run();
}

#[test]
fn a_reply_without_calls_shows_no_tool_calls_line() {
    let harness = open(reply("Answer", MessageStatus::Complete, Vec::new()));
    assert!(header(&harness).is_none());
}

#[test]
fn a_reply_with_calls_shows_a_closed_line_with_their_count() {
    let tools = vec![
        call("read_file", "notes.md", done("12 lines")),
        call("search_files", "TODO", done("4 matches")),
    ];
    let harness = open(reply("Answer", MessageStatus::Complete, tools));
    assert_eq!(header_text(&harness), "Tool calls: 2");
    assert!(!is_open(&harness));
    assert!(!shown(&harness, "read_file: notes.md"));
    assert!(!shown(&harness, "Done: 12 lines"));
}

#[test]
fn a_streaming_reply_whose_calls_have_finished_counts_none_running() {
    let tools = vec![call("read_file", "notes.md", done("12 lines"))];
    let harness = open(reply("Partial", MessageStatus::Streaming, tools));
    assert_eq!(header_text(&harness), "Tool calls: 1");
}

#[test]
fn opening_the_line_lists_each_call_in_order_with_its_state_in_words() {
    let tools = vec![
        call("terminal", "ls -la", ToolOutcome::Running),
        call("read_file", "notes.md", done("12 lines")),
        call("todo", "", done("")),
        call(
            "web_search",
            "rust",
            ToolOutcome::Failed("stopped before it finished".into()),
        ),
    ];
    let mut harness = open(reply("Partial", MessageStatus::Streaming, tools));
    assert_eq!(header_text(&harness), "Tool calls: 4, 1 running, 1 failed");
    click_header(&mut harness);
    assert!(is_open(&harness));
    let lines = [
        "terminal: ls -la",
        "Running",
        "read_file: notes.md",
        "Done: 12 lines",
        "todo",
        "Done",
        "web_search: rust",
        "Failed: stopped before it finished",
    ];
    let tops: Vec<f32> = lines
        .iter()
        .map(|line| harness.get_by_label(line).rect().top())
        .collect();
    assert!(tops.windows(2).all(|pair| pair[0] < pair[1]), "{tops:?}");
}

#[test]
fn a_call_still_running_in_a_finished_reply_reads_no_result_reported() {
    let tools = vec![
        call("terminal", "make", ToolOutcome::Running),
        call("read_file", "notes.md", done("12 lines")),
        call("web_search", "rust", ToolOutcome::Failed("stopped".into())),
    ];
    let mut harness = open(reply("Answer", MessageStatus::Complete, tools));
    assert_eq!(header_text(&harness), "Tool calls: 3, 1 failed");
    click_header(&mut harness);
    assert!(shown(&harness, "No result reported"));
    assert!(!shown(&harness, "Running"));
}

#[test]
fn a_reply_at_the_limit_counts_its_first_calls() {
    let tools = (0..MAX_TOOL_CALLS)
        .map(|i| call(&format!("tool-{i}"), "", done("ok")))
        .collect();
    let harness = open(reply("Answer", MessageStatus::Complete, tools));
    assert_eq!(header_text(&harness), "Tool calls: first 100");
}

#[test]
fn long_call_text_wraps_within_the_window() {
    let context = ["a long argument"; 30].join(" ");
    let tools = vec![call("terminal", &context, done("ok"))];
    let mut harness = open(reply("Answer", MessageStatus::Complete, tools));
    click_header(&mut harness);
    let line = harness.get_by_label(&format!("terminal: {context}")).rect();
    let one = harness.get_by_label("Done: ok").rect();
    assert!(line.right() <= 800.0, "{line:?}");
    assert!(line.height() > 2.0 * one.height(), "{line:?}");
}

#[test]
fn the_list_stays_open_when_another_call_arrives() {
    let tools = vec![call("terminal", "make", ToolOutcome::Running)];
    let mut harness = open(reply("Partial", MessageStatus::Streaming, tools));
    click_header(&mut harness);
    arrive(
        &mut harness,
        call("read_file", "notes.md", ToolOutcome::Running),
    );
    assert_eq!(header_text(&harness), "Tool calls: 2, 2 running");
    assert!(is_open(&harness));
    assert!(shown(&harness, "read_file: notes.md"));
}

#[test]
fn text_typed_in_the_message_box_keeps_landing_when_a_call_arrives() {
    let mut harness = open(reply("Partial", MessageStatus::Streaming, Vec::new()));
    harness
        .get_by_role(accesskit::Role::MultilineTextInput)
        .focus();
    harness.run();
    type_text(&mut harness, " a");
    arrive(&mut harness, call("terminal", "make", ToolOutcome::Running));
    assert!(header(&harness).is_some());
    type_text(&mut harness, "b");
    arrive(
        &mut harness,
        call("read_file", "notes.md", ToolOutcome::Running),
    );
    type_text(&mut harness, "c");
    assert_eq!(harness.state().app.composer, format!("{DRAFT} abc"));
}

#[test]
fn the_line_is_reached_by_tab_and_toggled_by_enter_and_space() {
    let tools = vec![call("read_file", "notes.md", done("12 lines"))];
    let mut harness = open(reply("Answer", MessageStatus::Complete, tools));
    harness.get_by_label("Copy the reply").focus();
    harness.run();
    for _ in 0..8 {
        if header(&harness).unwrap().is_focused() {
            break;
        }
        harness.key_press(Key::Tab);
        harness.run();
    }
    assert!(
        header(&harness).unwrap().is_focused(),
        "Tab never reached the line"
    );
    harness.key_press(Key::Enter);
    harness.run();
    assert!(is_open(&harness));
    assert!(shown(&harness, "Done: 12 lines"));
    harness.key_press(Key::Space);
    harness.run();
    assert!(!is_open(&harness));
    let window = harness.state_mut();
    assert_eq!(window.app.composer, DRAFT);
    assert!(window.copied.is_empty(), "{:?}", window.copied);
    let actions = window.app.take_actions();
    assert!(actions.is_empty(), "{actions:?}");
}

#[test]
fn copy_on_a_reply_with_calls_copies_the_reply_text_alone() {
    let tools = vec![call("read_file", "notes.md", done("12 lines"))];
    let mut harness = open(reply("Answer", MessageStatus::Complete, tools));
    click_header(&mut harness);
    harness.get_by_label("Copy the reply").click();
    harness.run();
    assert_eq!(harness.state().copied, ["Answer"]);
}
