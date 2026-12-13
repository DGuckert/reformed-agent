//! One outstanding navigation request per window. Poll the existing non-blocking
//! client rather than starting a thread or waiting for the engine during paint.
use serde_json::{json, Value};

use super::{DesktopApp, UiAction};
use crate::chat::{SavedChat, SessionLifecycle};
use crate::client::Reply;
use crate::ui::Screen;

pub(super) struct Pending {
    action: UiAction,
    source: SessionLifecycle,
    last_seq: u64,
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
                let mut id = [0u8; 16];
                if getrandom::fill(&mut id).is_err() {
                    browser.error = Some("Could not create a request ID. Try again.");
                    return;
                }
                (
                    "session.create",
                    json!({"request_id": format!("{:032x}", u128::from_be_bytes(id)), "source": "gui"}),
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
            source: chat.lifecycle.clone(),
            last_seq: chat.last_seq,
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
        let Some(result) = request.reply.poll() else {
            return;
        };
        let request = self.chat_request.take().expect("polled a request");
        self.state.chats.busy = false;
        let result = result
            .map_err(|_| "Could not load the chat. Refresh and try again.")
            .and_then(|value| self.apply_chat_reply(request, value));
        self.state.chats.error = result.err();
    }

    fn apply_chat_reply(&mut self, request: Pending, value: Value) -> Result<(), &'static str> {
        let bridge = self.bridge.as_ref().ok_or("The engine disconnected.")?;
        if let UiAction::ListChats(offset) = request.action {
            if bridge.chat_snapshot().lifecycle != request.source {
                return Err("The current chat changed. Refresh the list.");
            }
            let page =
                serde_json::from_value(value).map_err(|_| "Could not read the saved chats.")?;
            return self.state.chats.load(offset, page);
        }
        let target: SavedChat =
            serde_json::from_value(value).map_err(|_| "Could not read the saved conversation.")?;
        if !self.state.composer.is_empty()
            || matches!(request.action, UiAction::OpenChat(ref id) if id != &target.session_id)
        {
            return Err("The selected chat changed. Refresh and try again.");
        }
        bridge.open_chat(&request.source, request.last_seq, target)?;
        self.state.screen = Screen::Home;
        Ok(())
    }
}
