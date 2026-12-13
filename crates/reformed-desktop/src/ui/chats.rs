//! Saved conversations. Only request catalogue previews until a user opens a chat.
use eframe::egui::{self, Ui};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

use super::{button, focus_once, go, styled_button, AppState, Screen, SessionLifecycle, UiAction};

mod matched;
mod projects;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum View {
    #[default]
    Active,
    Pinned,
    Archived,
}

#[derive(Debug, Deserialize)]
struct Organisation {
    revision: i64,
    pinned: bool,
    archived: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Entry {
    pub id: String,
    pub session_instance: Option<String>,
    title: String,
    preview: String,
    source: String,
    updated_at: i64,
    #[serde(default)]
    project: String,
    organisation: Option<Organisation>,
    #[serde(default)]
    message_match: bool,
}

impl Entry {
    fn in_view(&self, view: Option<View>) -> bool {
        let Some(flags) = &self.organisation else {
            return view.is_none();
        };
        (0..i64::MAX).contains(&flags.revision)
            && match view {
                Some(View::Active) => !flags.archived,
                Some(View::Pinned) => !flags.archived && flags.pinned,
                Some(View::Archived) => flags.archived,
                None => false,
            }
    }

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
    chat_view: Option<View>,
    search_messages: Option<bool>,
    #[serde(default)]
    search_incomplete: bool,
    pub sessions: Vec<Entry>,
    pub next_offset: Option<usize>,
    pub next_cursor: Option<(String, String)>,
    // Absent on an engine that only knows the original session.list.
    projects: Option<Vec<String>>,
    next_project: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Replies {
    pub session_id: String,
    points: Vec<Point>,
    next_before: Option<(i64, String)>,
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
    pub view: View,
    pub page: Page,
    pub replies: Option<Replies>,
    pub retries: BTreeMap<String, (UiAction, String)>,
    labels: HashMap<String, String>,
    pub new_chat: Option<String>,
    pub busy: bool,
    pub error: Option<&'static str>,
    pub editing: Option<projects::Editor>,
    pub query: String,
    pub search_messages: bool,
    pub project: Option<String>,
    pub found: Option<matched::SavedMatch>,
    filter: String,
}

impl Chats {
    pub fn forget_page(&mut self) {
        self.page = Page::default();
        self.labels.clear();
        self.replies = None;
        self.editing = None;
        self.filter.clone_from(&self.query);
        self.busy = false;
        self.error = None;
    }

    pub fn load_replies(
        &mut self,
        id: &str,
        before: Option<(i64, String)>,
        mut page: Replies,
    ) -> Result<(), &'static str> {
        let mut previous = before.as_ref().map_or(i64::MAX, |(id, _)| *id);
        if page.session_id != id
            || (before.is_some() && page.points.is_empty())
            || page.points.iter().any(|point| {
                let valid = point.through_message_id > 0
                    && point.through_message_id < previous
                    && point.prefix_sha256.len() == 64
                    && point.prefix_sha256.bytes().all(|b| b.is_ascii_hexdigit());
                previous = point.through_message_id;
                !valid
            })
            || page.next_before.as_ref().is_some_and(|(id, digest)| {
                *id != previous
                    || page
                        .points
                        .last()
                        .is_none_or(|p| p.prefix_sha256 != *digest)
            })
        {
            return Err("The saved replies changed. Refresh the chat.");
        }
        if let Some(cursor) = before {
            let current = self
                .replies
                .as_mut()
                .filter(|r| r.session_id == id && r.next_before.as_ref() == Some(&cursor))
                .ok_or("Refresh before loading earlier replies.")?;
            current.points.append(&mut page.points);
            current.next_before = page.next_before;
        } else {
            self.replies = Some(page);
        }
        Ok(())
    }

    pub fn load(&mut self, offset: usize, page: Page) -> Result<(), &'static str> {
        if self.search_messages != page.search_messages.unwrap_or_default()
            || (page.search_messages.is_some() && page.chat_view.is_none())
            || (!self.search_messages && page.search_incomplete)
        {
            return Err("The engine did not confirm the search. Clear it and try again.");
        }
        let catalogue = if offset == 0 {
            page.projects.is_some()
        } else {
            self.page.projects.is_some()
        };
        if page.next_offset.is_some_and(|next| next <= offset)
            || page
                .chat_view
                .is_some_and(|view| !catalogue || view != self.view)
            || (offset != 0 && self.page.chat_view != page.chat_view)
            || (offset != 0 && self.page.next_offset != Some(offset))
            || (catalogue && page.next_cursor.is_some() != page.next_offset.is_some())
            || page.next_cursor.as_ref().is_some_and(|cursor| {
                // A search may stop at the last chat examined, even on a
                // page with no matches. Its cursor must still move back.
                (!self.search_messages && page.sessions.last().is_none_or(|row| row.id != cursor.1))
                    || cursor.1.is_empty()
                    || (offset > 0
                        && self
                            .page
                            .next_cursor
                            .as_ref()
                            .is_some_and(|old| cursor >= old))
            })
            || page.sessions.iter().any(|entry| {
                entry.id.is_empty()
                    || !entry.in_view(page.chat_view)
                    || (entry.message_match && !self.search_messages)
                    || (catalogue && entry.session_instance.as_ref().is_none_or(|s| s.is_empty()))
            })
        {
            return Err("The engine returned an invalid chat list.");
        }
        if offset == 0 {
            if let Some(names) = &page.projects {
                projects::validate(names, page.next_project.as_deref(), "")?;
            } else {
                self.project = None;
            }
            self.page.projects = page.projects;
            self.page.search_messages = page.search_messages;
            self.page.search_incomplete = false;
            self.page.chat_view = page.chat_view;
            self.view = page.chat_view.unwrap_or_default();
            self.page.next_project = page.next_project;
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
        self.page.search_incomplete |= page.search_incomplete;
        self.page.next_offset = page.next_offset;
        self.page.next_cursor = page.next_cursor;
        // Two deliberate branches of the same reply have the same title.
        // Number collisions in stable ID order, independent of sorting or search.
        self.labels.clear();
        let mut groups = HashMap::<_, Vec<_>>::new();
        for entry in &self.page.sessions {
            groups.entry(entry.name()).or_default().push(&entry.id);
        }
        let raw_names: std::collections::HashSet<_> = groups.keys().copied().collect();
        for (name, mut ids) in groups.into_iter().filter(|(_, ids)| ids.len() > 1) {
            ids.sort_unstable();
            let mut suffix = 0;
            for id in ids {
                let label = loop {
                    suffix += 1;
                    let candidate = format!("{name} ({suffix})");
                    if !raw_names.contains(candidate.as_str()) {
                        break candidate;
                    }
                };
                self.labels.insert(id.clone(), label);
            }
        }
        Ok(())
    }

    fn label<'a>(&'a self, entry: &'a Entry) -> &'a str {
        self.labels
            .get(&entry.id)
            .map_or_else(|| entry.name(), String::as_str)
    }
}

pub(super) fn show(ui: &mut Ui, state: &mut AppState) {
    if state.chats.editing.is_some() {
        projects::edit(ui, state);
        return;
    }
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
    if !state.chats.busy {
        show_retries(ui, state, switch);
    }
    if state.chats.replies.is_some() {
        show_replies(ui, state, switch);
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(switch, styled_button("New chat")).clicked() {
            state.actions.push(UiAction::NewChat);
        }
        projects::search(ui, state);
    });
    projects::filter(ui, state);
    let current = state.chat.as_ref().and_then(|chat| match &chat.lifecycle {
        SessionLifecycle::Ready { session_id, .. } => Some(session_id),
        _ => None,
    });
    let searchable = state.chats.page.projects.is_some();
    let needle = if searchable {
        String::new()
    } else {
        state.chats.filter.trim().to_lowercase()
    };
    let mut editing = None;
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
                let name = state.chats.label(entry);
                ui.push_id(&entry.id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let label = if selected { "Current chat" } else { "Open" };
                        let open = ui.add_enabled(switch && !selected, styled_button(label));
                        let branch = ui.add_enabled(switch, egui::Button::new("Branch"));
                        ui.ctx().accesskit_node_builder(open.id, |node| {
                            node.set_label(format!("{label} {name}"));
                        });
                        ui.ctx().accesskit_node_builder(branch.id, |node| {
                            node.set_label(format!("Branch from {name}"));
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
                        if searchable {
                            let assign =
                                ui.add_enabled(!state.chats.busy, egui::Button::new("Project"));
                            ui.ctx().accesskit_node_builder(assign.id, |node| {
                                node.set_label(format!("Set project for {name}"));
                            });
                            if assign.clicked() {
                                editing = Some(projects::Editor::new(entry, name));
                            }
                        }
                        if let Some(flags) = &entry.organisation {
                            let mut change = |label, action| {
                                let control =
                                    ui.add_enabled(!state.chats.busy, egui::Button::new(label));
                                ui.ctx().accesskit_node_builder(control.id, |node| {
                                    node.set_label(format!("{label} {name}"));
                                });
                                if control.clicked() {
                                    state.actions.push(UiAction::OrganizeChat {
                                        id: entry.id.clone(),
                                        revision: flags.revision,
                                        action,
                                    });
                                }
                            };
                            if flags.archived {
                                change("Restore", "restore");
                            } else {
                                if flags.pinned {
                                    change("Unpin", "unpin");
                                } else {
                                    change("Pin", "pin");
                                }
                                change("Archive", "archive");
                            }
                        }
                        ui.strong(name).on_hover_text(&entry.id);
                    });
                    if !entry.title.is_empty() && !entry.preview.is_empty() {
                        ui.label(&entry.preview);
                    }
                    if entry.message_match {
                        ui.label("Match in a saved message");
                    }
                    let info = format!("{} · {}", entry.source, age(entry.updated_at));
                    if entry.project.is_empty() {
                        ui.weak(info);
                    } else {
                        ui.weak(format!("{} · {info}", entry.project));
                    }
                });
                ui.separator();
            }
            if state.chats.page.search_incomplete {
                ui.label("Some messages could not be searched.");
            }
            if !found
                && !state.chats.busy
                && state.chats.error.is_none()
                && !state.chats.page.search_incomplete
            {
                // The shell starts a queued reload after painting this frame.
                if state
                    .actions
                    .iter()
                    .any(|a| matches!(a, UiAction::ListChats(_)))
                {
                    ui.spinner();
                    return;
                }
                ui.label(
                    if state.chats.search_messages && state.chats.page.next_offset.is_some() {
                        "No matches in this group. Search older chats to continue."
                    } else if !state.chats.query.is_empty() || state.chats.project.is_some() {
                        "No chats match. Clear the search or choose another project."
                    } else if state.chats.page.chat_view == Some(View::Pinned) {
                        "No pinned chats. Choose Pin beside an active chat."
                    } else if state.chats.page.chat_view == Some(View::Archived) {
                        "No archived chats."
                    } else if state.chats.page.chat_view.is_some() {
                        "No active chats. Check Archived or start a new chat."
                    } else if needle.is_empty() {
                        "No saved chats here. Your first reply saves a conversation."
                    } else {
                        "No matches in the loaded chats."
                    },
                );
            }
            if let Some(offset) = state.chats.page.next_offset {
                let label = if state.chats.search_messages {
                    "Search older chats"
                } else {
                    "Load more chats"
                };
                if ui
                    .add_enabled(!state.chats.busy, styled_button(label))
                    .clicked()
                {
                    state.actions.push(UiAction::ListChats(offset));
                }
            }
        });
    if let Some(editor) = editing {
        state.chats.error = None;
        state.chats.editing = Some(editor);
    }
}

fn show_retries(ui: &mut Ui, state: &mut AppState, switch: bool) {
    let mut dismiss = None;
    for (id, (action, _)) in &state.chats.retries {
        let UiAction::BranchChat { number, .. } = action else {
            continue;
        };
        if state
            .chats
            .replies
            .as_ref()
            .is_some_and(|page| page.session_id != *id)
        {
            continue;
        }
        let name = state
            .chats
            .page
            .sessions
            .iter()
            .find(|entry| &entry.id == id)
            .map_or(id.as_str(), |entry| state.chats.label(entry));
        ui.push_id(("recover", id), |ui| {
            ui.label(format!(
                "Unconfirmed branch from {name}. Retrying checks for an existing copy first."
            ));
            ui.horizontal_wrapped(|ui| {
                let retry = ui.add_enabled(
                    switch,
                    styled_button(format!("Retry branch at reply {number}")),
                );
                let clear = ui.button("Dismiss retry");
                if state.chats.retries.len() > 1 {
                    ui.ctx().accesskit_node_builder(retry.id, |n| {
                        n.set_label(format!("Retry branch at reply {number} from {name}"))
                    });
                    ui.ctx().accesskit_node_builder(clear.id, |n| {
                        n.set_label(format!("Dismiss retry for {name}"))
                    });
                }
                if retry.clicked() {
                    state.actions.push(action.clone());
                }
                if clear.clicked() {
                    dismiss = Some(id.clone());
                }
            });
        });
    }
    if let Some(id) = dismiss {
        state.chats.retries.remove(&id);
    }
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
                if state.chats.retries.contains_key(&page.session_id) {
                    continue;
                }
                if ui
                    .add_enabled(
                        switch,
                        styled_button(format!("Branch at reply {}", point.number)),
                    )
                    .clicked()
                {
                    state.actions.push(UiAction::BranchChat {
                        id: page.session_id.clone(),
                        through: point.through_message_id,
                        digest: point.prefix_sha256.clone(),
                        number: point.number,
                    });
                }
            }
            if let Some(before) = &page.next_before {
                if ui
                    .add_enabled(!state.chats.busy, styled_button("Load earlier replies"))
                    .clicked()
                {
                    state.actions.push(UiAction::ListReplies {
                        id: page.session_id.clone(),
                        before: Some(before.clone()),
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

#[cfg(test)]
mod tests;
