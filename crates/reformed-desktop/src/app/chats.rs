//! One outstanding navigation request per window. Poll the existing non-blocking
//! client rather than starting a thread or waiting for the engine during paint.
use serde_json::{json, Value};
use std::time::Instant;

use super::{DesktopApp, UiAction};
use crate::chat::{SavedChat, SessionLifecycle};
use crate::client::Reply;
use crate::ui::Screen;

fn request_id() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(format!("{:032x}", u128::from_be_bytes(bytes)))
}

pub(super) struct Pending {
    action: UiAction,
    child: Option<String>,
    source: SessionLifecycle,
    last_seq: u64,
    started: Instant,
    reply: Reply<Value>,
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
        if !matches!(action, UiAction::ListChats(_))
            && (!chat.can_submit() || chat.defaults.updating || !self.state.composer.is_empty())
        {
            browser.error = Some("Finish the current turn and clear your draft first.");
            return;
        }
        let (method, params) = match &action {
            UiAction::ListChats(offset) => ("session.list", json!({"offset": offset, "limit": 30})),
            UiAction::OpenChat(id) => ("session.resume", json!({"session_id": id})),
            UiAction::NewChat => {
                let Some(id) = browser.new_chat.clone().or_else(request_id) else {
                    browser.error = Some("Could not create a request ID. Try again.");
                    return;
                };
                browser.new_chat = Some(id.clone());
                ("session.create", json!({"request_id": id, "source": "gui"}))
            }
            UiAction::ListReplies { id, before } => (
                "session.branch_points",
                json!({"session_id": id, "before": before}),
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
                        let Some(key) = request_id() else {
                            browser.error = Some("Could not create a request ID. Try again.");
                            return;
                        };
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
            action,
            child: None,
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
            .map_err(|error| match error {
                crate::client::Error::Rpc { code: 4090, .. } => {
                    if let UiAction::BranchChat { id, .. } = &request.action {
                        self.state.chats.retries.remove(id);
                    }
                    "That saved reply changed. Refresh and choose it again."
                }
                crate::client::Error::Rpc { code: 4009, .. } => {
                    "Wait for the current turn to finish."
                }
                crate::client::Error::Rpc { code: -32601, .. } => {
                    "This engine does not support that chat action."
                }
                _ if matches!(request.action, UiAction::BranchChat { .. }) => {
                    "Could not confirm the branch. Retry the same reply or check All chats."
                }
                _ => "Could not load the chat. Refresh and try again.",
            })
            .and_then(|value| self.apply_chat_reply(request, value));
        self.state.chats.error = result.err();
    }

    fn apply_chat_reply(&mut self, request: Pending, value: Value) -> Result<(), &'static str> {
        let bridge = self.bridge.as_ref().ok_or("The engine disconnected.")?;
        if bridge.chat_snapshot().lifecycle != request.source {
            return Err("The current chat changed. Refresh the list.");
        }
        if let UiAction::ListChats(offset) = request.action {
            let page =
                serde_json::from_value(value).map_err(|_| "Could not read the saved chats.")?;
            return self.state.chats.load(offset, page);
        }
        if let UiAction::ListReplies { id, before } = request.action {
            let page =
                serde_json::from_value(value).map_err(|_| "Could not read the saved replies.")?;
            return self.state.chats.load_replies(&id, before, page);
        }
        if let (UiAction::BranchChat { id, .. }, None) = (&request.action, &request.child) {
            let child = value["branched_session_id"]
                .as_str()
                .filter(|child| !child.is_empty() && *child != id)
                .ok_or("The engine did not confirm the new chat. Check All chats.")?;
            let reply = bridge
                .request("session.resume", json!({"session_id": child}))
                .ok_or("Branch saved. Reconnect to open it from Chats.")?;
            self.state.chats.busy = true;
            self.chat_request = Some(Pending {
                child: Some(child.to_owned()),
                started: Instant::now(),
                reply,
                ..request
            });
            return Ok(());
        }
        let target: SavedChat =
            serde_json::from_value(value).map_err(|_| "Could not read the saved conversation.")?;
        if !self.state.composer.is_empty()
            || request
                .child
                .as_ref()
                .is_some_and(|id| id != &target.session_id)
            || matches!(request.action, UiAction::OpenChat(ref id) if id != &target.session_id)
        {
            return Err("The selected chat changed. Refresh and try again.");
        }
        bridge.open_chat(&request.source, request.last_seq, target)?;
        match request.action {
            UiAction::BranchChat { id, .. } => {
                self.state.chats.retries.remove(&id);
            }
            UiAction::NewChat => self.state.chats.new_chat = None,
            _ => {}
        }
        self.state.chats.replies = None;
        self.state.screen = Screen::Home;
        Ok(())
    }
}
