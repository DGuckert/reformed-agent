//! Saved conversations. Only request catalogue previews until a user opens a chat.
use eframe::egui::{self, Ui};
use serde::Deserialize;

use super::{button, focus_once, go, styled_button, AppState, Screen, SessionLifecycle, UiAction};

#[derive(Debug, Deserialize)]
pub(crate) struct Entry {
    pub id: String,
    title: String,
    preview: String,
    source: String,
    updated_at: i64,
}

impl Entry {
    fn name(&self) -> &str {
        [&self.title, &self.preview]
            .into_iter()
            .find(|text| !text.trim().is_empty())
            .map_or("Untitled chat", String::as_str)
    }

    fn matches(&self, needle: &str) -> bool {
        needle.is_empty()
            || [&self.title, &self.preview, &self.source, &self.id]
                .iter()
                .any(|text| text.to_lowercase().contains(needle))
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Page {
    pub sessions: Vec<Entry>,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Default)]
pub(crate) struct Chats {
    pub page: Page,
    pub busy: bool,
    pub error: Option<&'static str>,
    filter: String,
}

impl Chats {
    pub fn load(&mut self, offset: usize, page: Page) -> Result<(), &'static str> {
        if page.next_offset.is_some_and(|next| next <= offset)
            || page.sessions.iter().any(|entry| entry.id.is_empty())
        {
            return Err("The engine returned an invalid chat list.");
        }
        if offset == 0 {
            self.page.sessions.clear();
        }
        // A new chat may have shifted an earlier row to the next page.
        for entry in page.sessions {
            if matches!(entry.source.as_str(), "desktop" | "cli" | "tui")
                && !self.page.sessions.iter().any(|old| old.id == entry.id)
            {
                self.page.sessions.push(entry);
            }
        }
        self.page.next_offset = page.next_offset;
        Ok(())
    }
}

pub(super) fn show(ui: &mut Ui, state: &mut AppState) {
    ui.horizontal_wrapped(|ui| {
        let back = button(ui, "Back");
        focus_once(state, &back);
        if back.clicked() {
            go(state, Screen::Home);
        }
        ui.heading("Saved chats");
        if ui
            .add_enabled(!state.chats.busy, styled_button("Refresh"))
            .clicked()
        {
            state.actions.push(UiAction::ListChats(0));
        }
        if state.chats.busy {
            ui.spinner();
        }
    });
    if state.screen != Screen::Chats {
        return;
    }
    let ready = state
        .chat
        .as_ref()
        .is_some_and(|chat| chat.can_submit() && !chat.defaults.updating);
    let switch = ready && state.composer.is_empty() && !state.chats.busy;
    if !state.composer.is_empty() {
        ui.label("Send or clear your draft before switching chats.");
    } else if !ready {
        ui.label("Wait for the current turn to finish and the engine to connect.");
    }
    if let Some(error) = state.chats.error {
        ui.label(error);
    }
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(switch, styled_button("New chat")).clicked() {
            state.actions.push(UiAction::NewChat);
        }
        let label = ui.label("Search");
        ui.add(
            egui::TextEdit::singleline(&mut state.chats.filter).hint_text("Filter loaded chats"),
        )
        .labelled_by(label.id);
        if !state.chats.filter.is_empty() && ui.button("Clear").clicked() {
            state.chats.filter.clear();
        }
    });
    let current = state.chat.as_ref().and_then(|chat| match &chat.lifecycle {
        SessionLifecycle::Ready { session_id, .. } => Some(session_id),
        _ => None,
    });
    let needle = state.chats.filter.trim().to_lowercase();
    ui.separator();
    egui::ScrollArea::vertical()
        .id_salt("saved-chats")
        .show(ui, |ui| {
            let mut found = false;
            for entry in state
                .chats
                .page
                .sessions
                .iter()
                .filter(|row| row.matches(&needle))
            {
                found = true;
                let selected = current == Some(&entry.id);
                ui.push_id(&entry.id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let label = if selected { "Current chat" } else { "Open" };
                        if ui
                            .add_enabled(switch && !selected, styled_button(label))
                            .clicked()
                        {
                            state.actions.push(UiAction::OpenChat(entry.id.clone()));
                        }
                        ui.strong(entry.name());
                    });
                    if !entry.title.is_empty() && !entry.preview.is_empty() {
                        ui.label(&entry.preview);
                    }
                    ui.weak(format!("{} · {}", entry.source, age(entry.updated_at)));
                });
                ui.separator();
            }
            if !found && !state.chats.busy && state.chats.error.is_none() {
                ui.label(if needle.is_empty() {
                    "No saved chats here. Your first reply saves a conversation."
                } else {
                    "No matches in the loaded chats."
                });
            }
            if let Some(offset) = state.chats.page.next_offset {
                if ui
                    .add_enabled(!state.chats.busy, styled_button("Load more chats"))
                    .clicked()
                {
                    state.actions.push(UiAction::ListChats(offset));
                }
            }
        });
}

fn age(updated: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    match now.saturating_sub(updated) {
        ..=59 => "just now".into(),
        seconds @ 60..=3599 => format!("{} min ago", seconds / 60),
        seconds @ 3600..=86399 => format!("{} h ago", seconds / 3600),
        86400..=172799 => "yesterday".into(),
        seconds => format!("{} days ago", seconds / 86400),
    }
}
