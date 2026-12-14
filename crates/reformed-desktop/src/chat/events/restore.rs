//! Restoring a reopened chat: its saved messages, a turn still running and an interrupted one.

use super::super::types::{ChatMessage, MessageStatus, Role, SubmitState};
use super::super::ChatState;
use super::{bound_text, push_bounded};

impl ChatState {
    pub(crate) fn warn_unsaved_reply(&mut self, visible: bool) {
        self.last_error = Some(if visible {
            "The turn finished but the reply was not saved. Copy it before closing this window."
        } else {
            "The turn finished but its reply could not be recovered. A tool may already have run."
        }.into());
    }

    pub(crate) fn restore_message(&mut self, role: Role, content: String) {
        let id = self.alloc_id("saved");
        self.push_message(ChatMessage {
            id,
            role,
            content: bound_text(&content, self.max_message_bytes),
            status: MessageStatus::Complete,
            tools: Vec::new(),
        });
    }

    pub(crate) fn resume_running_turn(
        &mut self,
        admission: &str,
        prefix: Option<&str>,
        clipped: bool,
    ) {
        self.promote_pending_submission(Some(admission));
        if let Some(text) = prefix.filter(|text| !text.is_empty()) {
            self.append_assistant(admission.to_owned(), text, clipped);
        }
    }

    pub(crate) fn restore_interruption(
        &mut self,
        op_id: String,
        admission_id: Option<String>,
        prompt: String,
        reason: &str,
    ) {
        let Some((session_id, epoch)) = self.known_session.clone() else {
            return;
        };
        if !prompt.is_empty() {
            // Do not treat a restored prompt as a new composer confirmation.
            push_bounded(&mut self.confirmed_ops, op_id.clone());
            self.restore_message(Role::User, prompt.clone());
        }
        self.submit = SubmitState::Uncertain {
            op_id,
            session_id,
            epoch,
            prompt,
            admission_id,
            reason: reason.to_owned(),
        };
    }
}
