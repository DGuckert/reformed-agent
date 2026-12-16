//! Compact mid-reply Model and Reasoning Effort selectors for the desktop composer bar.
//!
//! Selectors stay interactive whilst a turn is streaming; selecting a new model or effort updates
//! session defaults for subsequent prompt admissions (`applies_from: "next_admission"`) without
//! interrupting the in-flight turn or clearing the composer draft.

use eframe::egui::{self, AtomExt, Ui};

/// Standard reasoning-effort choices surfaced in the effort selector.
pub const DEFAULT_REASONING_EFFORTS: &[&str] =
    &["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Confirmed server session defaults and selector options for the active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDefaultsState {
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub settings_revision: u64,
    pub available_models: Vec<String>,
    pub available_efforts: Vec<String>,
    pub loaded: bool,
    pub updating: bool,
    pub last_error: Option<String>,
}

impl Default for SessionDefaultsState {
    fn default() -> Self {
        Self {
            model: None,
            reasoning_effort: None,
            settings_revision: 0,
            available_models: Vec::new(),
            available_efforts: DEFAULT_REASONING_EFFORTS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            loaded: false,
            updating: false,
            last_error: None,
        }
    }
}

/// Partial-update patch sent to `session.defaults.update`.
///
/// `None` leaves the field unchanged (omitted on the wire), `Some(None)` clears the override
/// (`null` on the wire), and `Some(Some(val))` sets a new value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDefaultsPatch {
    pub model: Option<Option<String>>,
    pub reasoning_effort: Option<Option<String>>,
}

impl SessionDefaultsPatch {
    pub fn set_model(model: String) -> Self {
        Self {
            model: Some(Some(model)),
            reasoning_effort: None,
        }
    }

    pub fn clear_model() -> Self {
        Self {
            model: Some(None),
            reasoning_effort: None,
        }
    }

    pub fn set_effort(effort: Option<String>) -> Self {
        Self {
            model: None,
            reasoning_effort: Some(effort),
        }
    }
}

/// Server-confirmed defaults returned by `session.defaults.get` or `session.defaults.update`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDefaultsReply {
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub settings_revision: u64,
    pub supported_efforts: Option<Vec<String>>,
}

/// The short label on the selectors' line reveals the error on hover or keyboard focus.
const SETTINGS_ERROR: &str = "Settings error";

/// Renders compact Model and Reasoning Effort selectors, each a `ComboBox` like the project
/// selectors, on one line.
///
/// Returns `Some(patch)` when the user selects a new model or effort.
pub fn show_session_controls(
    ui: &mut Ui,
    defaults: &SessionDefaultsState,
    interactive: bool,
    streaming: bool,
) -> Option<SessionDefaultsPatch> {
    let enabled = interactive && defaults.loaded && !defaults.updating;
    let mut model = defaults.model.clone().filter(|s| !s.is_empty());
    let mut effort = defaults.reasoning_effort.clone().filter(|s| !s.is_empty());

    ui.horizontal_wrapped(|ui| {
        // A settings error takes the note's place: the setting did not apply, and the row then
        // needs no more room than with the note.
        let error = defaults.last_error.as_ref().filter(|_| !defaults.updating);
        let note = if defaults.updating {
            Some("Saving...")
        } else if error.is_some() {
            Some(SETTINGS_ERROR)
        } else if streaming {
            Some("Applies next turn")
        } else {
            None
        };
        // The Model selector gets what the Effort selector and the note leave on this line (less
        // a point for rounding), so a long name is cut rather than wrapping the row.
        let gap = ui.spacing().item_spacing.x;
        let chrome = selector_chrome(ui);
        let effort_text = format!("Effort: {}", effort.as_deref().unwrap_or("Auto"));
        // The widest standard effort in this font: each fits, and a longer name is cut.
        let max_effort_text_width = DEFAULT_REASONING_EFFORTS
            .iter()
            .map(|effort| text_width(ui, &format!("Effort: {effort}")))
            .fold(0.0, f32::max);
        let max_effort_width = max_effort_text_width + chrome;
        let effort_width = (text_width(ui, &effort_text) + chrome).min(max_effort_width);
        let note_width = note.map_or(0.0, |note| gap + text_width(ui, note));
        let model_width = ui.available_size_before_wrap().x - gap - effort_width - note_width - 1.0;

        let models = &defaults.available_models;
        let efforts = &defaults.available_efforts;
        let model_on = enabled && !models.is_empty();
        selector(
            ui,
            model_on,
            "Model",
            model_width,
            &mut model,
            "Default",
            models,
        );
        let effort_on = enabled && !efforts.is_empty();
        selector(
            ui,
            effort_on,
            "Effort",
            max_effort_width,
            &mut effort,
            "Auto",
            efforts,
        );

        if let Some(err) = error {
            let label = ui
                .add(
                    egui::Label::new(SETTINGS_ERROR).sense(egui::Sense::focusable_noninteractive()),
                )
                .on_hover_text(err.as_str());
            if label.has_focus() && !label.hovered() {
                label.show_tooltip_text(err.as_str());
            }
        } else if let Some(note) = note {
            ui.label(note);
        }
    });

    let non_empty = |s: &&str| !s.is_empty();
    if model.as_deref() != defaults.model.as_deref().filter(non_empty) {
        Some(model.map_or_else(
            SessionDefaultsPatch::clear_model,
            SessionDefaultsPatch::set_model,
        ))
    } else if effort.as_deref() != defaults.reasoning_effort.as_deref().filter(non_empty) {
        Some(SessionDefaultsPatch::set_effort(effort))
    } else {
        None
    }
}

/// A `ComboBox` named `{name}: {choice}` at most `max_width` wide, listing `first` (no choice)
/// and then `options`, with the current choice selected. Its text beyond the width is cut; a
/// cut selector shows its full text on hover. Its accessible name is `name`, and egui gives the
/// full text as its value.
fn selector(
    ui: &mut Ui,
    enabled: bool,
    name: &str,
    max_width: f32,
    current: &mut Option<String>,
    first: &str,
    options: &[String],
) {
    let text = format!("{name}: {}", current.as_deref().unwrap_or(first));
    ui.add_enabled_ui(enabled, |ui| {
        let chrome = selector_chrome(ui);
        let text_cap = (max_width - chrome).max(0.0);
        let natural = text_width(ui, &text);
        let selector = egui::ComboBox::from_id_salt(name)
            .width(0.0)
            .selected_text(egui::RichText::new(text.as_str()).atom_max_width(text_cap))
            .show_ui(ui, |ui| {
                // egui does not disable an open list with its selector.
                if !enabled {
                    ui.disable();
                }
                // egui lets the list widen to its longest option; keep it inside the window and
                // wrap a longer name instead.
                let room = ui.ctx().content_rect().width()
                    - egui::Frame::menu(ui.style()).total_margin().sum().x
                    - ui.spacing().scroll.allocated_width();
                ui.set_max_width(room);
                ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                let mut picked = ui.selectable_value(current, None, first).clicked();
                for option in options.iter().filter(|option| !option.is_empty()) {
                    picked |= ui
                        .selectable_value(current, Some(option.clone()), option)
                        .clicked();
                }
                if picked {
                    ui.close();
                }
            })
            .response;
        ui.ctx()
            .accesskit_node_builder(selector.id, |node| node.set_label(name));
        // egui cuts text only when it is more than half a point wider than its room.
        if natural > text_cap + 0.5 {
            let full = |ui: &mut Ui| {
                ui.label(text.as_str());
            };
            selector.on_hover_ui(full).on_disabled_hover_ui(full);
        }
    });
}

/// The width a `ComboBox` adds to its text: padding on both sides and the gap and arrow icon.
fn selector_chrome(ui: &Ui) -> f32 {
    let spacing = ui.spacing();
    2.0 * spacing.button_padding.x + spacing.icon_spacing + spacing.icon_width
}

/// Width of `text` on one line in the font a selector or label uses.
fn text_width(ui: &Ui, text: &str) -> f32 {
    let wrap = Some(egui::TextWrapMode::Extend);
    egui::WidgetText::from(text)
        .into_galley(ui, wrap, f32::INFINITY, egui::FontSelection::Default)
        .size()
        .x
}
