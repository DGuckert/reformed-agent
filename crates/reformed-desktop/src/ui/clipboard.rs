//! The Copy button on finished transcript rows, and the rules for text pasted into any field.

use eframe::egui::{
    accesskit::Live, vec2, Align, Align2, Area, Event, Frame, Layout, Order, TextStyle, Ui,
    WidgetText,
};

use crate::chat::{ChatMessage, MessageStatus, Role, MAX_MESSAGE_BYTES};

/// Seconds a copied row's button reads 'Copied'.
const CONFIRM_SECS: f64 = 2.0;
/// Seconds the notice about a refused paste stays.
const NOTICE_SECS: f64 = 5.0;

/// The row copied last, by role and id, and the egui time of the copy.
#[derive(Debug)]
pub(super) struct Copied {
    role: Role,
    id: String,
    at: f64,
}

/// Shows one transcript row, with a Copy button at its right once it is final and has text.
pub(super) fn row(
    ui: &mut Ui,
    msg: &ChatMessage,
    speaker: &str,
    suffix: &str,
    copied: &mut Option<Copied>,
) {
    let text = format!("{speaker}: {}{suffix}", msg.content);
    let finished = msg.status != MessageStatus::Streaming;
    let has_text = msg.content.chars().any(|c| kept(c) && !c.is_whitespace());
    if !(finished && has_text) {
        ui.label(text);
        return;
    }
    let now = ui.input(|i| i.time);
    let left = copied
        .as_ref()
        .filter(|c| c.role == msg.role && c.id == msg.id)
        .map_or(0.0, |c| CONFIRM_SECS - (now - c.at));
    let confirming = left > 0.0;
    if confirming {
        ui.ctx().request_repaint_after_secs(left as f32);
    }
    // As wide as 'Copied' in both states, so the text beside it never reflows.
    let longer = WidgetText::from("Copied");
    let galley = longer.into_galley(ui, None, f32::INFINITY, TextStyle::Button);
    let width = galley.size().x.ceil() + 2.0 * ui.spacing().button_padding.x;
    ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
        let word = if confirming { "Copied" } else { "Copy" };
        let button = super::styled_button(word).min_size(vec2(width, 0.0));
        let response = ui.add(button);
        let name = match msg.role {
            _ if confirming => "Copied",
            Role::User => "Copy your message",
            Role::Assistant => "Copy the reply",
            Role::System => "Copy the notice",
            Role::Error => "Copy the error",
        };
        ui.ctx()
            .accesskit_node_builder(response.id, |node| node.set_label(name));
        if response.clicked() {
            let clean = msg.content.chars().filter(|&c| kept(c));
            ui.ctx().copy_text(clean.collect());
            *copied = Some(Copied {
                role: msg.role,
                id: msg.id.clone(),
                at: now,
            });
            ui.ctx().request_repaint();
        }
        ui.with_layout(Layout::top_down(Align::Min), |ui| ui.label(text));
    });
}

/// Lets through at most a message's worth of pasted text a frame, dropping with a notice each
/// paste that would pass it, and strips control characters from the rest.
pub(super) fn screen_pastes(ui: &mut Ui, refused: &mut Option<f64>) {
    ui.input_mut(|input| {
        let now = input.time;
        let mut left = MAX_MESSAGE_BYTES;
        input.events.retain_mut(|event| {
            let (Event::Paste(text) | Event::MiddleClickPaste { text, .. }) = event else {
                return true;
            };
            if text.len() > left {
                *refused = Some(now);
                return false;
            }
            left -= text.len();
            text.retain(kept);
            true
        });
    });
    paste_notice(ui, *refused);
}

/// Says that a paste was refused, until 5 seconds after the refusal.
fn paste_notice(ui: &mut Ui, refused: Option<f64>) {
    let Some(at) = refused else {
        return;
    };
    let left = NOTICE_SECS - (ui.input(|i| i.time) - at);
    if left > 0.0 {
        // Drawn over the window: a label in the layout would move every widget below it and
        // renumber their ids, which takes keyboard focus from the field being typed in.
        Area::new(ui.scope_id().with("paste_notice"))
            .order(Order::Tooltip)
            .anchor(Align2::CENTER_TOP, vec2(0.0, 8.0))
            .interactable(false)
            .show(ui.ctx(), |ui| {
                Frame::popup(ui.style()).show(ui, |ui| {
                    let response = ui.label("That is too much text to paste at once.");
                    ui.ctx()
                        .accesskit_node_builder(response.id, |node| node.set_live(Live::Polite));
                });
            });
        ui.ctx().request_repaint_after_secs(left as f32);
    }
}

/// False for control characters other than new line, carriage return and tab.
fn kept(c: char) -> bool {
    !c.is_control() || matches!(c, '\n' | '\r' | '\t')
}
