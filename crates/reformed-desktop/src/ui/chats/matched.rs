//! Display the requested result only in the chat opened by that search.
use std::fmt;
use tokio::sync::oneshot;

use super::{button, egui, Chats, Entry, SessionLifecycle, Ui};
use crate::chat::{ChatSnapshot, Role, SavedChat, SubmitState};

#[cfg(test)]
mod tests;

pub(crate) struct SavedMatch {
    run: u64,
    epoch: String,
    session_id: String,
    seq: u64,
    pending: Option<oneshot::Receiver<Option<(Role, String)>>>,
    passage: Option<(Role, String)>,
    opened: bool,
    shown: bool,
}

impl fmt::Debug for SavedMatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SavedMatch")
    }
}

impl Chats {
    pub(crate) fn message_query(&self, row: &Entry) -> Option<&str> {
        (self.search_messages
            && !self.query.trim().is_empty()
            && self.page.search_messages == Some(true)
            && row.message_match
            && row.session_instance.as_ref().is_some_and(|s| !s.is_empty()))
        .then_some(self.query.as_str())
    }

    pub(crate) fn opened_match(
        &self,
        source: &SessionLifecycle,
        saved: SavedChat,
        seq: u64,
        instance: Option<&str>,
        query: String,
    ) -> Option<SavedMatch> {
        let SessionLifecycle::Ready { run, epoch, .. } = source else {
            return None;
        };
        let row = self
            .page
            .sessions
            .iter()
            .find(|row| row.id == saved.session_id)?;
        if row.session_instance.as_deref() != instance || self.message_query(row)? != query {
            return None;
        }
        // The verified snapshot can be large. Move it off the UI thread, then
        // keep only the excerpt. Leaving the chat drops this result channel.
        let session_id = saved.session_id.clone();
        let (send, receive) = oneshot::channel();
        let _ = std::thread::Builder::new().spawn(move || {
            let passage = saved.matched_message(&query, || send.is_closed());
            let _ = send.send(passage);
        });
        Some(SavedMatch {
            run: *run,
            epoch: epoch.clone(),
            session_id,
            seq,
            pending: Some(receive),
            passage: None,
            opened: false,
            shown: false,
        })
    }

    pub(crate) fn show_match(&mut self, ui: &mut Ui, chat: Option<&ChatSnapshot>) {
        let Some(found) = &mut self.found else { return };
        let Some(chat) = chat.filter(|chat| found.is_current(chat)) else {
            self.found = None;
            return;
        };
        if matches!(chat.lifecycle, SessionLifecycle::Replaying { .. }) {
            return;
        }
        let first = !found.opened;
        found.opened = true;
        let toggle = button(
            ui,
            if found.shown {
                "Hide match"
            } else {
                "Show match"
            },
        );
        if toggle.clicked() {
            found.shown = !found.shown;
        }
        if should_scroll_toggle(first, toggle.clicked(), found.shown) {
            toggle.scroll_to_me(Some(egui::Align::Max));
        }
        if found.shown {
            let loading = found.pending.is_some();
            if let Some(pending) = &mut found.pending {
                found.passage = match pending.try_recv() {
                    Ok(result) => result,
                    Err(oneshot::error::TryRecvError::Closed) => None,
                    Err(oneshot::error::TryRecvError::Empty) => {
                        ui.spinner();
                        // The spinner repaints only whilst visible. Keep polling when it is not.
                        ui.ctx().request_repaint();
                        return;
                    }
                };
                found.pending = None;
            }
            let card = ui.group(|ui| match &found.passage {
                Some((role, text)) => {
                    ui.strong(if *role == Role::User {
                        "Your saved message"
                    } else {
                        "Saved message from the assistant"
                    });
                    ui.add(egui::Label::new(text.as_str()).wrap());
                }
                None => {
                    ui.label("This match is no longer available.");
                }
            });
            if should_scroll_card(toggle.clicked(), loading) {
                card.response.scroll_to_me(Some(egui::Align::Max));
            }
        }
    }
}

fn should_scroll_toggle(first: bool, clicked: bool, shown: bool) -> bool {
    first || (clicked && !shown)
}

fn should_scroll_card(clicked: bool, loading: bool) -> bool {
    clicked || loading
}

impl SavedMatch {
    fn is_current(&self, chat: &ChatSnapshot) -> bool {
        let (SessionLifecycle::Ready {
            run,
            epoch,
            session_id,
        }
        | SessionLifecycle::Replaying {
            run,
            epoch,
            session_id,
            ..
        }) = &chat.lifecycle
        else {
            return false;
        };
        *run == self.run
            && *epoch == self.epoch
            && *session_id == self.session_id
            && chat.last_seq == self.seq
            && matches!(chat.submit, SubmitState::Idle)
            && (!self.opened || matches!(chat.lifecycle, SessionLifecycle::Ready { .. }))
    }
}

#[cfg(test)]
mod debug_tests {
    use super::*;

    #[test]
    fn saved_match_debug_formats_as_saved_match() {
        let m = SavedMatch {
            run: 1,
            epoch: "e".into(),
            session_id: "s".into(),
            seq: 1,
            pending: None,
            passage: None,
            opened: false,
            shown: false,
        };
        assert_eq!(format!("{m:?}"), "SavedMatch");
    }
}
