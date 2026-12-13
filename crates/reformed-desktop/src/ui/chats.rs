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

#[derive(Debug, Deserialize)]
pub(crate) struct Replies {
    pub session_id: String,
    points: Vec<Point>,
    next_before: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Point {
    through_message_id: i64,
    prefix_sha256: String,
    number: usize,
    question: String,
    answer: String,
}

#[derive(Debug, Default)]
pub(crate) struct Chats {
    pub page: Page,
    pub replies: Option<Replies>,
    pub retries: std::collections::HashMap<String, String>,
    pub new_chat: Option<String>,
    pub busy: bool,
    pub error: Option<&'static str>,
    filter: String,
}

impl Chats {
    pub fn forget_page(&mut self) {
        self.page = Page::default();
        self.replies = None;
        self.busy = false;
        self.error = None;
    }

    pub fn load_replies(
        &mut self,
        id: &str,
        before: Option<i64>,
        mut page: Replies,
    ) -> Result<(), &'static str> {
        let mut previous = before.unwrap_or(i64::MAX);
        if page.session_id != id
            || page.points.iter().any(|point| {
                let valid = point.through_message_id > 0
                    && point.through_message_id < previous
                    && point.prefix_sha256.len() == 64
                    && point.prefix_sha256.bytes().all(|b| b.is_ascii_hexdigit());
                previous = point.through_message_id;
                !valid
            })
            || page
                .next_before
                .is_some_and(|n| page.points.is_empty() || n != previous)
        {
            return Err("The saved replies changed. Refresh the chat.");
        }
        if let Some(cursor) = before {
            let current = self
                .replies
                .as_mut()
                .filter(|r| r.session_id == id && r.next_before == Some(cursor))
                .ok_or("Refresh before loading earlier replies.")?;
            current.points.append(&mut page.points);
            current.next_before = page.next_before;
        } else {
            self.replies = Some(page);
        }
        Ok(())
    }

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
        ui.heading(if state.chats.replies.is_some() {
            "Branch from a reply"
        } else {
            "Saved chats"
        });
        if ui
            .add_enabled(!state.chats.busy, styled_button("Refresh"))
            .clicked()
        {
            state.actions.push(match &state.chats.replies {
                Some(page) => UiAction::ListReplies {
                    id: page.session_id.clone(),
                    before: None,
                },
                None => UiAction::ListChats(0),
            });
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
    if state.chats.replies.is_some() {
        show_replies(ui, state, switch);
        return;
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
                        let open = ui.add_enabled(switch && !selected, styled_button(label));
                        let branch = ui.add_enabled(switch, egui::Button::new("Branch"));
                        ui.ctx().accesskit_node_builder(open.id, |node| {
                            node.set_label(format!("{label} {}", entry.name()));
                        });
                        ui.ctx().accesskit_node_builder(branch.id, |node| {
                            node.set_label(format!("Branch from {}", entry.name()));
                        });
                        if open.clicked() {
                            state.actions.push(UiAction::OpenChat(entry.id.clone()));
                        }
                        if branch.clicked() {
                            state.actions.push(UiAction::ListReplies {
                                id: entry.id.clone(),
                                before: None,
                            });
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

fn show_replies(ui: &mut Ui, state: &mut AppState, switch: bool) {
    if ui
        .add_enabled(!state.chats.busy, egui::Button::new("All chats"))
        .clicked()
    {
        state.chats.replies = None;
        state.actions.push(UiAction::ListChats(0));
        return;
    }
    ui.label("A new chat will include the conversation up to the reply you choose. The original stays unchanged.");
    let Some(page) = &state.chats.replies else {
        return;
    };
    if page.points.is_empty() {
        ui.label("This chat has no completed replies available to branch from.");
    }
    egui::ScrollArea::vertical()
        .id_salt(("branch-points", &page.session_id))
        .show(ui, |ui| {
            for point in &page.points {
                ui.separator();
                ui.strong(&point.question);
                ui.label(&point.answer);
                let action = UiAction::BranchChat {
                    id: page.session_id.clone(),
                    through: point.through_message_id,
                    digest: point.prefix_sha256.clone(),
                };
                let retry = state.chats.retries.contains_key(&point.prefix_sha256);
                let label = if retry {
                    "Retry branch at reply"
                } else {
                    "Branch at reply"
                };
                if ui
                    .add_enabled(switch, styled_button(format!("{label} {}", point.number)))
                    .clicked()
                {
                    state.actions.push(action);
                }
            }
            if let Some(before) = page.next_before {
                if ui
                    .add_enabled(!state.chats.busy, styled_button("Load earlier replies"))
                    .clicked()
                {
                    state.actions.push(UiAction::ListReplies {
                        id: page.session_id.clone(),
                        before: Some(before),
                    });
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
        86400..=172799 => "1 day ago".into(),
        seconds => format!("{} days ago", seconds / 86400),
    }
}
