//! The Send row (Send, Stop, the Model and Effort selectors and 'Applies next turn') stays inside
//! the default 720x480 window and the smallest one the app allows, drawn with the app's own
//! spacing, whatever the draft and transcript. The composer's measured height settles, and the
//! other screens keep their main actions inside the smallest window too.

use eframe::egui::{self, accesskit};
use egui_kittest::kittest::{By, NodeT, Queryable};
use egui_kittest::Harness;
use reformed_desktop::app::native_options;
use reformed_desktop::bridge::Status;
use reformed_desktop::chat::{
    ChatMessage, ChatSnapshot, MessageStatus, Role, SessionLifecycle, SubmitState,
};
use reformed_desktop::onboarding::{OnboardingFlow, ProviderChoice};
use reformed_desktop::session_controls::{
    SessionDefaultsPatch, SessionDefaultsState, DEFAULT_REASONING_EFFORTS,
};
use reformed_desktop::ui::{self, AppState, Screen, UiAction};

#[path = "send_row/lists.rs"]
mod lists;

const SIZE: egui::Vec2 = egui::vec2(720.0, 480.0);
const ONE_LINE: &str = "one line";
const SIX_LINES: &str = "l1\nl2\nl3\nl4\nl5\nl6";

/// A `size` window at `scale` with the app's spacing, a ready chat of 30 replies and `draft`.
/// When `streaming`, the last reply streams as this window's own turn; when `busy_toolbar`,
/// the toolbar shows a connected engine and the selectors carry long model and effort names.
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

/// Asserts that Send and the selectors, and whilst this window's reply streams also Stop and
/// 'Applies next turn', lie wholly inside the window on Send's line.
fn assert_send_row_inside(harness: &Harness<'static, AppState>, streaming: bool) {
    let bounds = harness.ctx.viewport_rect();
    let send = harness.get_by_label("Send").rect();
    let mut exact = vec!["Send"];
    if streaming {
        exact.extend(["Stop the reply", "Applies next turn"]);
    }
    let rects = exact
        .into_iter()
        .map(|label| (label, harness.get_by_label(label).rect()))
        .chain(
            ["Model", "Effort"]
                .into_iter()
                .map(|label| (label, harness.get_by_label(label).rect())),
        );
    for (label, rect) in rects {
        assert!(
            bounds.contains_rect(rect),
            "{label} at {rect:?} falls outside the window {bounds:?}"
        );
        assert!(
            rect.top() < send.bottom() && rect.bottom() > send.top(),
            "{label} at {rect:?} is not on Send's line {send:?}"
        );
    }
}

/// The width of a selector showing `text` uncut: the text on one line in the body font (egui
/// 0.38's button font), plus the padding, gap and arrow icon a `ComboBox` adds.
fn natural_selector_width(harness: &Harness<'static, AppState>, text: &str) -> f32 {
    let style = harness.ctx.global_style();
    let font = egui::TextStyle::Body.resolve(&style);
    let galley = harness
        .ctx
        .fonts_mut(|fonts| fonts.layout_no_wrap(text.into(), font, egui::Color32::WHITE));
    let spacing = &style.spacing;
    galley.size().x + 2.0 * spacing.button_padding.x + spacing.icon_spacing + spacing.icon_width
}

/// Hovers the node labelled `hover` with no tooltip delay and returns how many nodes then carry
/// the label `text`.
fn text_shown_after_hovering(
    harness: &mut Harness<'static, AppState>,
    hover: &str,
    text: &str,
) -> usize {
    harness
        .ctx
        .all_styles_mut(|style| style.interaction.tooltip_delay = 0.0);
    harness.get_by_label(hover).hover();
    harness.run();
    harness.query_all_by_label(text).count()
}

/// Loads the defaults and offers `models`, so the selectors are enabled.
fn enable_selectors(harness: &mut Harness<'static, AppState>, models: Vec<String>) {
    let defaults = &mut harness.state_mut().chat.as_mut().expect("a chat").defaults;
    defaults.loaded = true;
    defaults.available_models = models;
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

fn smallest() -> egui::Vec2 {
    let smallest = native_options().viewport.min_inner_size;
    smallest.expect("the app sets a minimum window size")
}

/// The temp memory key under which the window keeps the composer's measured height.
fn composer_height_id() -> egui::Id {
    egui::Id::unique("composer_height")
}

fn composer_height(harness: &Harness<'static, AppState>) -> Option<f32> {
    harness.ctx.data(|d| d.get_temp(composer_height_id()))
}

fn passes(harness: &Harness<'static, AppState>) -> usize {
    harness.output().platform_output.num_completed_passes
}

/// Asserts that each of `labels` lies wholly inside the window.
fn assert_inside(harness: &Harness<'static, AppState>, labels: &[&str]) {
    let bounds = harness.ctx.viewport_rect();
    for label in labels {
        let rect = harness.get_by_label(label).rect();
        assert!(
            bounds.contains_rect(rect),
            "{label} at {rect:?} falls outside the window {bounds:?}"
        );
    }
}

#[test]
fn at_125_percent_the_smallest_window_fits_the_send_row_the_transcript_and_the_tallest_draft() {
    // Six rows is the most the composer shows; twelve scroll inside it at the same height.
    let twelve_lines = (1..=12).map(|i| format!("l{i}")).collect::<Vec<_>>();
    for draft in [SIX_LINES.to_owned(), twelve_lines.join("\n")] {
        let harness = window(&draft, true, 1.25, smallest(), true);
        assert_send_row_inside(&harness, true);
        let about = harness.get_by_label("About").rect().bottom();
        let toolbar = about.max(harness.get_by_label_contains("Engine:").rect().bottom());
        let message = By::new()
            .role(accesskit::Role::Label)
            .label("Message")
            .include_labels();
        let composer = harness.get(message).rect().top();
        let last = harness.get_by_label("Assistant: Reply 29 ...").rect();
        assert!(
            composer > toolbar
                && last.height() > 0.0
                && last.top() >= toolbar
                && last.bottom() <= composer,
            "last reply {last:?} is not between toolbar {toolbar} and composer {composer}"
        );
    }
}

#[test]
fn the_first_frame_measures_the_composer_and_draws_the_transcript_and_the_next_needs_one_pass() {
    let mut harness = window(ONE_LINE, true, 1.0, SIZE, false);
    // As on the app's first frame: no height measured yet.
    harness
        .ctx
        .data_mut(|d| d.remove::<f32>(composer_height_id()));
    harness.step();
    assert_eq!(passes(&harness), 2, "only the unmeasured pass is discarded");
    let measured = composer_height(&harness).expect("the first frame measures the composer");
    harness.get_by_label("Assistant: Reply 29 ...");
    harness.step();
    assert_eq!(passes(&harness), 1, "a steady window needs no second pass");
    assert_eq!(composer_height(&harness), Some(measured));
    harness.get_by_label("Assistant: Reply 29 ...");
}

#[test]
fn a_growing_draft_is_measured_within_its_frame_and_the_next_frame_needs_one_pass() {
    let mut harness = window(ONE_LINE, true, 1.0, SIZE, false);
    assert_eq!(passes(&harness), 1);
    let one_line = composer_height(&harness).expect("the composer was measured");
    harness.state_mut().composer = SIX_LINES.into();
    harness.step();
    assert_eq!(passes(&harness), 2, "the old height's pass is discarded");
    let grown = composer_height(&harness).expect("the composer was measured");
    assert!(grown > one_line, "{grown} is not taller than {one_line}");
    harness.get_by_label("Assistant: Reply 29 ...");
    harness.step();
    assert_eq!(passes(&harness), 1, "a steady window needs no second pass");
    assert_eq!(composer_height(&harness), Some(grown));
}

#[test]
fn every_other_screen_keeps_its_main_actions_inside_the_smallest_window() {
    let screens: [(Screen, &[&str]); 3] = [
        (Screen::Chats, &["Back", "Refresh", "New chat"]),
        (Screen::About, &["Back"]),
        (Screen::Proposals, &["Back", "Refresh"]),
    ];
    for (screen, actions) in screens {
        let mut harness = window(ONE_LINE, false, 1.25, smallest(), true);
        harness.state_mut().screen = screen;
        harness.run();
        assert_inside(&harness, actions);
    }
}

#[test]
fn the_provider_dialog_keeps_its_actions_inside_the_smallest_window() {
    let providers = ProviderChoice::ALL.map(ProviderChoice::label);
    // A cloud provider the policy blocks, and one whose check failed: the longest forms.
    let mut blocked = OnboardingFlow::open_if_needed(false, true);
    blocked.select_provider(ProviderChoice::OpenAi);
    let mut failed = OnboardingFlow::open_if_needed(false, false);
    failed.select_provider(ProviderChoice::OpenAi);
    failed.set_api_key("sk-test");
    let request = failed.begin_verify().expect("a key can be checked");
    let reason = "the provider refused the key; check it and try again".repeat(3);
    assert!(failed.apply_verification_result(request.request_id(), Err(reason)));
    let flows: [(OnboardingFlow, &[&str]); 3] = [
        (OnboardingFlow::open_if_needed(false, false), &providers),
        (blocked, &["Back", "Verify & continue"]),
        (failed, &["Back", "Verify & continue"]),
    ];
    for (flow, actions) in flows {
        let mut harness = window(ONE_LINE, false, 1.25, smallest(), true);
        harness.state_mut().onboarding = flow;
        harness.run();
        assert_inside(&harness, actions);
    }
}
