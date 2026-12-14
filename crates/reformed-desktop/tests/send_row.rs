//! The Send row (Send, Stop, the Model and Effort pills and 'Applies next turn') stays inside
//! the default 720x480 window and the smallest one the app allows, drawn with the app's own
//! spacing, whatever the draft and transcript.

use eframe::egui::{self, accesskit};
use egui_kittest::kittest::{By, Queryable};
use egui_kittest::Harness;
use reformed_desktop::app::native_options;
use reformed_desktop::bridge::Status;
use reformed_desktop::chat::{
    ChatMessage, ChatSnapshot, MessageStatus, Role, SessionLifecycle, SubmitState,
};
use reformed_desktop::session_controls::SessionDefaultsState;
use reformed_desktop::ui::{self, AppState};

const SIZE: egui::Vec2 = egui::vec2(720.0, 480.0);
const ONE_LINE: &str = "one line";
const SIX_LINES: &str = "l1\nl2\nl3\nl4\nl5\nl6";

/// A `size` window at `scale` with the app's spacing, a ready chat of 30 replies and `draft`.
/// When `streaming`, the last reply streams as this window's own turn; when `busy_toolbar`,
/// the toolbar shows a connected engine and the pills carry long model and effort names.
fn window(
    draft: &str,
    streaming: bool,
    scale: f32,
    size: egui::Vec2,
    busy_toolbar: bool,
) -> Harness<'static, AppState> {
    let mut transcript: Vec<ChatMessage> = (0..30)
        .map(|i| ChatMessage {
            id: format!("m-{i}"),
            role: Role::Assistant,
            content: format!("Reply {i}"),
            status: MessageStatus::Complete,
            tools: Vec::new(),
        })
        .collect();
    let submit = if streaming {
        transcript[29].status = MessageStatus::Streaming;
        SubmitState::Streaming {
            op_id: "op-1".into(),
            run: 1,
            session_id: "s-send".into(),
            epoch: "ep-1".into(),
            prompt: "hello".into(),
            admission_id: Some("adm-1".into()),
        }
    } else {
        SubmitState::Idle
    };
    let mut state = AppState::default();
    state.composer = draft.into();
    state.engine_status = busy_toolbar.then(|| Status::Connected {
        run: 1,
        version: env!("CARGO_PKG_VERSION").into(),
    });
    state.chat = Some(ChatSnapshot {
        lifecycle: SessionLifecycle::Ready {
            run: 1,
            session_id: "s-send".into(),
            epoch: "ep-1".into(),
        },
        submit,
        transcript,
        last_seq: 0,
        last_error: None,
        confirmed_seq: 0,
        confirmed_prompt: None,
        defaults: if busy_toolbar {
            SessionDefaultsState {
                model: Some("anthropic:claude-opus-4-6".into()),
                reasoning_effort: Some("high".into()),
                ..Default::default()
            }
        } else {
            Default::default()
        },
        stopping: false,
    });
    let mut harness = Harness::builder()
        .with_size(size)
        .with_pixels_per_point(scale)
        .allow_missing_glyphs()
        .build_ui_state(ui::show, state);
    let _ = ui::setup(&harness.ctx, None);
    harness.run();
    harness
}

/// Asserts that Send and the pills, and whilst this window's reply streams also Stop and
/// 'Applies next turn', lie wholly inside the window.
fn assert_send_row_inside(harness: &Harness<'static, AppState>, streaming: bool) {
    let bounds = harness.ctx.viewport_rect();
    let mut exact = vec!["Send"];
    if streaming {
        exact.extend(["Stop the reply", "Applies next turn"]);
    }
    let rects = exact
        .into_iter()
        .map(|label| (label, harness.get_by_label(label).rect()))
        .chain(
            ["Model:", "Effort:"]
                .into_iter()
                .map(|label| (label, harness.get_by_label_contains(label).rect())),
        );
    for (label, rect) in rects {
        assert!(
            bounds.contains_rect(rect),
            "{label} at {rect:?} falls outside the window {bounds:?}"
        );
    }
}

#[test]
fn the_send_row_stays_inside_the_window_with_a_one_line_draft() {
    assert_send_row_inside(&window(ONE_LINE, false, 1.0, SIZE, false), false);
}

#[test]
fn the_send_row_stays_inside_the_window_with_a_six_line_draft() {
    assert_send_row_inside(&window(SIX_LINES, false, 1.0, SIZE, false), false);
}

#[test]
fn the_send_row_stays_inside_the_window_with_a_one_line_draft_whilst_the_reply_streams() {
    assert_send_row_inside(&window(ONE_LINE, true, 1.0, SIZE, false), true);
}

#[test]
fn the_send_row_stays_inside_the_window_with_a_six_line_draft_whilst_the_reply_streams() {
    assert_send_row_inside(&window(SIX_LINES, true, 1.0, SIZE, false), true);
}

#[test]
fn the_send_row_follows_a_growing_draft_within_one_frame() {
    let mut harness = window(ONE_LINE, true, 1.0, SIZE, false);
    harness.state_mut().composer = SIX_LINES.into();
    harness.step();
    assert_send_row_inside(&harness, true);
}

#[test]
fn the_transcript_keeps_a_line_visible_above_a_six_line_draft_whilst_the_reply_streams() {
    let harness = window(SIX_LINES, true, 1.0, SIZE, false);
    let last = harness.get_by_label("Assistant: Reply 29 ...").rect();
    let toolbar = harness.get_by_label("About").rect().bottom();
    let message = By::new()
        .role(accesskit::Role::Label)
        .label("Message")
        .include_labels();
    let composer = harness.get(message).rect().top();
    assert!(
        last.height() > 0.0 && last.top() >= toolbar && last.bottom() <= composer,
        "last reply {last:?} is not between toolbar {toolbar} and composer {composer}"
    );
}

#[test]
fn the_send_row_stays_inside_the_window_and_settles_in_one_pass_at_125_percent_scale() {
    let mut harness = window(SIX_LINES, true, 1.25, SIZE, false);
    assert_send_row_inside(&harness, true);
    harness.step();
    assert_eq!(
        harness.output().platform_output.num_completed_passes,
        1,
        "a steady window needs no second layout pass"
    );
}

#[test]
fn the_send_row_stays_inside_the_smallest_window_with_a_one_line_draft() {
    let smallest = native_options().viewport.min_inner_size;
    let smallest = smallest.expect("the app sets a minimum window size");
    assert_send_row_inside(&window(ONE_LINE, false, 1.0, smallest, true), false);
}

#[test]
fn the_send_row_stays_inside_the_smallest_window_with_a_six_line_draft_whilst_the_reply_streams() {
    let smallest = native_options().viewport.min_inner_size;
    let smallest = smallest.expect("the app sets a minimum window size");
    assert_send_row_inside(&window(SIX_LINES, true, 1.0, smallest, true), true);
}
