//! Adopt an idle, saved conversation without replaying a prompt.
use serde::Deserialize;

mod passage;

use super::{
    events::bound_text, ChatEffect, ChatMessage, ChatState, MessageStatus, Role, SessionLifecycle,
};

#[derive(Deserialize)]
pub(crate) struct SavedChat {
    pub session_id: String,
    replay_epoch: String,
    last_sequence: u64,
    running: bool,
    pending: Vec<serde::de::IgnoredAny>,
    message_count: usize,
    messages: Vec<SavedMessage>,
}

#[derive(Deserialize)]
struct SavedMessage {
    session_id: String,
    role: Speaker,
    content: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Speaker {
    User,
    Assistant,
}

impl SavedChat {
    pub(crate) fn check_cursor(&self, id: &str, seq: u64) -> Result<(), &'static str> {
        if self.session_id != id || self.last_sequence != seq {
            return Err("The saved chat changed whilst opening. Try opening it again.");
        }
        Ok(())
    }
}

impl ChatState {
    pub(crate) fn open_chat(
        &mut self,
        source: &SessionLifecycle,
        last_seq: u64,
        target: &SavedChat,
    ) -> Result<ChatEffect, &'static str> {
        let SessionLifecycle::Ready { run, epoch, .. } = source else {
            return Err("Connect to the engine before opening a chat.");
        };
        if self.lifecycle() != source
            || self.last_seq != last_seq
            || !self.can_submit()
            || self.active_assistant_id.is_some()
            || self.defaults.updating
            || target.replay_epoch != *epoch
        {
            return Err("The current chat changed. Refresh and try again.");
        }
        if target.running || !target.pending.is_empty() {
            return Err("That chat has an unfinished turn. Try again when it has settled.");
        }
        if target.session_id.is_empty()
            || target.last_sequence == u64::MAX
            || target.messages.len() != target.message_count
            || target
                .messages
                .iter()
                .any(|m| m.session_id != target.session_id)
        {
            return Err("The engine returned an incomplete chat. Refresh and try again.");
        }

        // Validate first. Keep the operation counter and confirmation sequence monotonic
        // across chats so a late reply cannot acknowledge the next chat's draft.
        self.invalidate_for_new_epoch();
        self.confirmed_prompt = None;
        self.composer.clear();
        // Tool-only assistant rows carry history on the engine. They have no
        // text to render and must not displace a visible message at the limit.
        let latest: Vec<_> = target
            .messages
            .iter()
            .rev()
            .filter(|m| !matches!(m.role, Speaker::Assistant) || !m.content.trim().is_empty())
            .take(self.max_messages)
            .collect();
        self.known_session = Some((target.session_id.clone(), epoch.clone()));
        self.last_seq = target.last_sequence;
        for message in latest.into_iter().rev() {
            let id = self.alloc_id("saved");
            self.push_message(ChatMessage {
                id,
                role: match message.role {
                    Speaker::User => Role::User,
                    Speaker::Assistant => Role::Assistant,
                },
                content: bound_text(&message.content, self.max_message_bytes),
                status: MessageStatus::Complete,
                tools: Vec::new(),
            });
        }
        // Catch events between the server's snapshot and our switch, then load defaults.
        self.lifecycle = SessionLifecycle::Disconnected;
        Ok(self
            .on_connected(*run, epoch.clone())
            .expect("a ready run resumes its saved chat"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn ready() -> ChatState {
        let mut state = ChatState::with_limits(2, 4);
        assert!(state.on_connected(7, "era".into()).is_some());
        let (_, request_id) = state
            .pending_create
            .clone()
            .expect("a new run opens a chat");
        assert!(state.on_session_created(7, "era", &request_id, Ok("first".into())));
        state
    }

    fn saved() -> Value {
        json!({
            "session_id": "second", "replay_epoch": "era", "last_sequence": 8,
            "message_count": 3, "running": false, "pending": [],
            "messages": [
                {"session_id": "second", "role": "user", "content": "old"},
                {"session_id": "second", "role": "user", "content": "abcé"},
                {"session_id": "second", "role": "assistant", "content": "done"}
            ]
        })
    }

    #[test]
    fn a_turn_finishing_during_resume_cannot_advance_past_an_unseen_reply() {
        let snapshot: SavedChat = serde_json::from_value(saved()).unwrap();
        assert!(snapshot.check_cursor("second", 7).is_err());
        assert!(snapshot.check_cursor("second", 9).is_err());
        assert!(snapshot.check_cursor("first", 8).is_err());
        assert!(snapshot.check_cursor("second", 8).is_ok());
    }

    #[test]
    fn a_tool_only_row_does_not_leave_an_empty_bubble_or_displace_a_prompt() {
        let mut state = ready();
        let source = state.lifecycle().clone();
        let mut value = saved();
        value["messages"][1] = json!({"session_id":"second","role":"assistant","content":" "});
        state
            .open_chat(&source, 0, &serde_json::from_value(value).unwrap())
            .unwrap();
        assert_eq!(state.transcript().len(), 2);
        assert_eq!(state.transcript()[0].content, "old");
        assert_eq!(state.transcript()[1].content, "done");
    }

    #[test]
    fn resumes_after_the_saved_cursor_and_bounds_restored_text() {
        let mut state = ready();
        let source = state.lifecycle().clone();
        let target = serde_json::from_value(saved()).unwrap();
        let effect = state.open_chat(&source, 0, &target).unwrap();
        assert!(
            matches!(effect, ChatEffect::ReplayEvents { run: 7, last_seen: 8, ref session_id, .. } if session_id == "second")
        );
        assert_eq!(state.transcript().len(), 2);
        assert_eq!(state.transcript()[0].content, "abc");
        assert_eq!(state.transcript()[1].role, Role::Assistant);
        assert!(!state.can_submit());
    }

    #[test]
    fn refuses_to_replace_a_chat_on_busy_partial_crossed_or_late_replies() {
        let mut state = ready();
        let source = state.lifecycle().clone();
        let before = state.snapshot();
        for (key, value) in [
            ("session_id", json!("")),
            ("session_id", json!("other")),
            ("running", json!(true)),
            ("pending", json!([{"status": "unknown"}])),
            ("replay_epoch", json!("different")),
            ("message_count", json!(4)),
            ("last_sequence", json!(u64::MAX)),
        ] {
            let mut target = saved();
            target[key] = value;
            assert!(state
                .open_chat(&source, 0, &serde_json::from_value(target).unwrap())
                .is_err());
            assert_eq!(state.snapshot(), before);
        }
        let target = serde_json::from_value(saved()).unwrap();
        assert!(state
            .open_chat(&SessionLifecycle::Disconnected, 0, &target)
            .is_err());
        assert!(state.open_chat(&source, 1, &target).is_err());
        state.defaults.updating = true;
        assert!(state.open_chat(&source, 0, &target).is_err());
        state.defaults.updating = false;
        state.set_composer("keep");
        state.submit().unwrap();
        let submitting = state.snapshot();
        assert!(state.open_chat(&source, 0, &target).is_err());
        assert_eq!(state.snapshot(), submitting);
        state.on_disconnected(7, "offline".into());
        assert!(state.open_chat(&source, 0, &target).is_err());
        assert_eq!(state.session_id(), Some("first"));
    }
}
