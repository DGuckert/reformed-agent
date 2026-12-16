//! One outstanding navigation request per window. Poll the existing non-blocking
//! client rather than starting a thread or waiting for the engine during paint.
use serde_json::{json, Value};
use std::time::Instant;

use super::{DesktopApp, UiAction};
use crate::chat::{SavedChat, SessionLifecycle};
use crate::client::Reply;
use crate::ui::Screen;

fn request_id() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("the OS random source is available");
    format!("{:032x}", u128::from_be_bytes(bytes))
}

pub(super) struct Pending {
    action: UiAction,
    phase: Phase,
    instance: Option<String>,
    message_query: Option<String>,
    source: SessionLifecycle,
    last_seq: u64,
    started: Instant,
    reply: Reply<Value>,
}

enum Phase {
    Action,
    Cursor(String),
    Resume { id: String, seq: u64 },
}

// A turn in a second window can finish between the server's transcript read
// and its status snapshot. Measure the cursor first, without fetching events.
fn cursor(id: &str) -> (&'static str, Value) {
    (
        "session.events.since",
        json!({"session_id": id, "last_seen": u64::MAX}),
    )
}

impl DesktopApp {
    pub(super) fn request_chat(&mut self, action: UiAction) {
        if self.chat_request.is_some() || self.state.screen != Screen::Chats {
            return;
        }
        let browser = &mut self.state.chats;
        let (Some(bridge), Some(chat)) = (&self.bridge, &self.state.chat) else {
            browser.error = Some("Connect to the engine to see saved chats.");
            return;
        };
        if !matches!(chat.lifecycle, SessionLifecycle::Ready { .. }) {
            browser.error = Some("Wait for the engine to connect, then refresh.");
            return;
        }
        if !matches!(
            action,
            UiAction::ListChats(_)
                | UiAction::MoreProjects(_)
                | UiAction::SetProject { .. }
                | UiAction::OrganizeChat { .. }
        ) && (!chat.can_submit() || chat.defaults.updating || !self.state.composer.is_empty())
        {
            browser.error = Some("Finish the current turn and clear your draft first.");
            return;
        }
        if matches!(
            action,
            UiAction::NewChat | UiAction::BranchChat { .. } | UiAction::OpenChat(_)
        ) {
            if let Err(reason) = bridge.check_chat_switch() {
                browser.error = Some(reason);
                return;
            }
        }
        let mut message_query = None;
        let instance = match &action {
            UiAction::OpenChat(id)
            | UiAction::ListReplies { id, .. }
            | UiAction::OrganizeChat { id, .. }
            | UiAction::SetProject { id, .. } => {
                let Some(entry) = browser.page.sessions.iter().find(|row| row.id == *id) else {
                    browser.error = Some("That chat changed. Refresh the list.");
                    return;
                };
                if matches!(action, UiAction::OpenChat(_)) {
                    message_query = browser.message_query(entry).map(str::to_owned);
                }
                entry.session_instance.clone()
            }
            _ => None,
        };
        let (method, params) = match &action {
            UiAction::ListChats(offset) => {
                let mut options = json!({"query":browser.query, "project":browser.project,
                    "before": if *offset == 0 { None } else { browser.page.next_cursor.as_ref() }});
                // Gateways with the original catalogue reject unknown nested fields.
                if browser.search_messages {
                    options["search_messages"] = true.into();
                }
                (
                    "session.list",
                    json!({"offset":offset,"limit":30,
                    "chat_view":browser.view,"catalogue":options}),
                )
            }
            UiAction::MoreProjects(after) => {
                ("session.list", json!({"catalogue":{"after_project":after}}))
            }
            UiAction::SetProject {
                id,
                previous,
                project,
            } => (
                "session.project.set",
                json!({"session_id":id, "session_instance":instance, "previous":previous, "project":project}),
            ),
            UiAction::OrganizeChat {
                id,
                revision,
                action,
            } => (
                "session.organize",
                json!({"session_id":id, "session_instance":instance, "revision":revision, "action":action}),
            ),
            UiAction::OpenChat(id) => cursor(id),
            UiAction::NewChat => {
                let id = browser.new_chat.clone().unwrap_or_else(request_id);
                browser.new_chat = Some(id.clone());
                ("session.create", json!({"request_id": id, "source": "gui"}))
            }
            UiAction::ListReplies { id, before } => (
                "session.branch_points",
                json!({"session_id":id, "session_instance":instance, "before":before}),
            ),
            UiAction::BranchChat {
                id,
                through,
                digest,
                ..
            } => {
                // A subsequent save can replace every row of the original chat.
                // A retry must still send the original row, digest and request ID.
                let key = match browser.retries.get(id) {
                    Some((previous, key)) if *previous == action => key.clone(),
                    Some(_) => {
                        browser.error = Some("Retry or dismiss the earlier branch first.");
                        return;
                    }
                    None => {
                        let key = request_id();
                        browser
                            .retries
                            .insert(id.clone(), (action.clone(), key.clone()));
                        key
                    }
                };
                (
                    "session.branch",
                    json!({"session_id": id, "through_message_id": through, "prefix_sha256": digest, "request_id": key}),
                )
            }
            _ => return,
        };
        let Some(reply) = bridge.request(method, params) else {
            browser.error = Some("The engine disconnected. Reconnect and try again.");
            return;
        };
        browser.busy = true;
        browser.error = None;
        self.chat_request = Some(Pending {
            phase: match &action {
                UiAction::OpenChat(id) => Phase::Cursor(id.clone()),
                _ => Phase::Action,
            },
            action,
            instance,
            message_query,
            source: chat.lifecycle.clone(),
            last_seq: chat.last_seq,
            started: Instant::now(),
            reply,
        });
    }

    pub(super) fn poll_chat_request(&mut self) {
        let Some(request) = &mut self.chat_request else {
            return;
        };
        if self.state.screen != Screen::Chats {
            self.chat_request = None;
            self.state.chats.busy = false;
            return;
        }
        let result = match request.reply.poll() {
            Some(result) => result,
            None if request.started.elapsed() >= self.verify_timeout => {
                Err(crate::client::Error::Timeout)
            }
            None => return,
        };
        let request = self.chat_request.take().expect("polled a request");
        self.state.chats.busy = false;
        let result = result
            .map_err(|error| self.chat_reply_error(&request.action, error))
            .and_then(|value| self.apply_chat_reply(request, value));
        self.state.chats.error = result.err();
    }

    fn chat_reply_error(&mut self, action: &UiAction, error: crate::client::Error) -> &'static str {
        use crate::client::Error::Rpc;
        match (action, error) {
            (_, Rpc { code: 4091, .. }) => {
                self.state.chats.editing = None;
                "That project changed in another window. Refresh before trying again."
            }
            (action, Rpc { code: 4090, .. }) => {
                if let UiAction::BranchChat { id, .. } = action {
                    self.state.chats.retries.remove(id);
                }
                "That saved chat changed. Refresh and choose it again."
            }
            (_, Rpc { code: 4009, .. }) => "Wait for the current turn to finish.",
            (
                _,
                Rpc {
                    code: 4001,
                    message,
                },
            ) if message == "saved_chat_too_large" => "This saved chat is too large to open here.",
            (
                _,
                Rpc {
                    code: 4001,
                    message,
                },
            ) if message == "saved_chat_changed" => {
                "The saved chat changed whilst opening. Try opening it again."
            }
            (_, Rpc { code: -32601, .. }) => "This engine does not support that chat action.",
            (UiAction::BranchChat { .. }, _) => {
                "Could not confirm the branch. Retry the same reply or check All chats."
            }
            (UiAction::SetProject { .. }, _) => {
                "The project change was not confirmed. Retry or cancel and refresh."
            }
            (UiAction::OrganizeChat { .. }, _) => {
                "The change was not confirmed. Refresh to check the saved chat."
            }
            _ => "Could not load the chat. Refresh and try again.",
        }
    }

    fn apply_chat_reply(&mut self, mut request: Pending, value: Value) -> Result<(), &'static str> {
        let bridge = self.bridge.as_ref().ok_or("The engine disconnected.")?;
        if !bridge.is_current_chat(&request.source) {
            return Err("The current chat changed. Refresh the list.");
        }
        if let UiAction::ListChats(offset) = request.action {
            let page =
                serde_json::from_value(value).map_err(|_| "Could not read the saved chats.")?;
            return self.state.chats.load(offset, page);
        }
        if let UiAction::MoreProjects(after) = request.action {
            let page = serde_json::from_value(value).map_err(|_| "Could not read the projects.")?;
            return self.state.chats.load_projects(&after, page);
        }
        let changed = match &request.action {
            UiAction::SetProject { id, project, .. } => {
                if value["session_id"] != *id || value["project"] != *project {
                    return Err("The saved project changed. Refresh and try again.");
                }
                true
            }
            UiAction::OrganizeChat {
                id,
                revision,
                action,
            } => {
                if value["session_id"] != *id
                    || value["action"] != *action
                    || value["session_instance"].as_str() != request.instance.as_deref()
                    || value["revision"].as_i64() != Some(revision + 1)
                {
                    return Err("The saved chat changed. Refresh and try again.");
                }
                true
            }
            _ => false,
        };
        if changed {
            // Drop the previous options too. A filter clicked in the frame
            // before the refreshed list arrives would otherwise be ignored.
            self.state.chats.forget_page();
            self.state.actions.push(UiAction::ListChats(0));
            return Ok(());
        }
        if let UiAction::ListReplies { id, before } = request.action {
            let page =
                serde_json::from_value(value).map_err(|_| "Could not read the saved replies.")?;
            return self.state.chats.load_replies(&id, before, page);
        }
        let next = match (&request.action, &request.phase) {
            (UiAction::BranchChat { id, .. }, Phase::Action) => {
                let child = value["branched_session_id"]
                    .as_str()
                    .filter(|child| !child.is_empty() && *child != id)
                    .ok_or("The engine did not confirm the new chat. Check All chats.")?;
                request.instance = Some(
                    value["session_instance"]
                        .as_str()
                        .filter(|key| !key.is_empty())
                        .ok_or("The engine could not verify this branch. Check All chats.")?
                        .to_owned(),
                );
                Some((Phase::Cursor(child.to_owned()), cursor(child)))
            }
            (_, Phase::Cursor(id)) => {
                let seq = value["latest_seq"].as_u64()
                    .filter(|_| matches!(&request.source, SessionLifecycle::Ready { epoch, .. } if value["epoch"].as_str() == Some(epoch)))
                    .ok_or("The chat connection changed. Refresh and try again.")?;
                let mut params = json!({"session_id": id, "expected_seq": seq});
                if let Some(key) = &request.instance {
                    params["session_instance"] = key.as_str().into();
                }
                Some((
                    Phase::Resume {
                        id: id.clone(),
                        seq,
                    },
                    ("session.resume", params),
                ))
            }
            _ => None,
        };
        if let Some((phase, (method, params))) = next {
            let reply = bridge
                .request(method, params)
                .ok_or("Reconnect to open the saved chat.")?;
            self.state.chats.busy = true;
            self.chat_request = Some(advance_pending(request, phase, reply));
            return Ok(());
        }
        if request
            .instance
            .as_deref()
            .is_some_and(|key| value["session_instance"] != key)
        {
            return Err("The engine could not verify this chat. Refresh the list.");
        }
        let target: SavedChat =
            serde_json::from_value(value).map_err(|_| "Could not read the saved conversation.")?;
        if let Phase::Resume { id, seq } = &request.phase {
            target.check_cursor(id, *seq)?;
        }
        if !self.state.composer.is_empty() {
            return Err("The selected chat changed. Refresh and try again.");
        }
        bridge.open_chat(&request.source, request.last_seq, &target)?;
        self.state.chats.found = match (&request.phase, request.message_query) {
            (Phase::Resume { seq, .. }, Some(query)) => self.state.chats.opened_match(
                &request.source,
                target,
                *seq,
                request.instance.as_deref(),
                query,
            ),
            _ => None,
        };
        clear_completed_action(&mut self.state.chats, request.action);
        self.state.chats.replies = None;
        self.state.screen = Screen::Home;
        Ok(())
    }
}

fn advance_pending(request: Pending, phase: Phase, reply: Reply<Value>) -> Pending {
    Pending {
        phase,
        started: Instant::now(),
        reply,
        ..request
    }
}

fn clear_completed_action(chats: &mut crate::ui::chats::Chats, action: UiAction) {
    match action {
        UiAction::BranchChat { id, .. } => {
            chats.retries.remove(&id);
        }
        UiAction::NewChat => chats.new_chat = None,
        _ => {}
    }
}

#[cfg(test)]
mod tests;
