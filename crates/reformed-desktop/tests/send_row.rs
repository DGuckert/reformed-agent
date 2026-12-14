//! The Send row (Send, Stop, the Model and Effort selectors and 'Applies next turn') stays inside
//! the default 720x480 window and the smallest one the app allows, drawn with the app's own
//! spacing, whatever the draft and transcript.

use eframe::egui::{self, accesskit};
use egui_kittest::kittest::{By, NodeT, Queryable};
use egui_kittest::Harness;
use reformed_desktop::app::native_options;
use reformed_desktop::bridge::Status;
use reformed_desktop::chat::{
    ChatMessage, ChatSnapshot, MessageStatus, Role, SessionLifecycle, SubmitState,
};
use reformed_desktop::session_controls::{
    SessionDefaultsPatch, SessionDefaultsState, DEFAULT_REASONING_EFFORTS,
};
use reformed_desktop::ui::{self, AppState, UiAction};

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
