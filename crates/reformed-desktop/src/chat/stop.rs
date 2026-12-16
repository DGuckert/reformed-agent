//! Stop: this window's streaming turn and the gateway's `session.interrupt`.
//!
//! The turn ends only with the gateway's `interrupted` completion (see `events.rs`); a stop
//! request never marks it stopped here.

use super::{ChatEffect, ChatState, SessionLifecycle, SubmitState};

impl ChatState {
    /// Asks to stop this window's streaming turn: one stop at a time, and none once the turn
    /// has ended.
    pub fn request_stop(&mut self) -> Option<ChatEffect> {
        if !matches!(self.lifecycle, SessionLifecycle::Ready { .. }) || self.stop_pending() {
            return None;
        }
        let SubmitState::Streaming {
            op_id,
            run,
            session_id,
            ..
        } = &self.submit
        else {
            return None;
        };
        let (run, session_id, op_id) = (*run, session_id.clone(), op_id.clone());
        let request_id = self.alloc_id("stop");
        self.stopping = Some(request_id.clone());
        self.last_error = None;
        Some(ChatEffect::StopTurn {
            run,
            session_id,
            op_id,
            request_id,
        })
    }

    /// An accepted Stop waits for the turn's completion. A refusal allows a retry.
    pub fn on_stop_result(&mut self, run: u64, request_id: &str, result: Result<(), String>) {
        if run == 0 || run != self.active_run || self.stopping.as_deref() != Some(request_id) {
            return;
        }
        let Err(reason) = result else {
            return;
        };
        self.stopping = None;
        if matches!(self.submit, SubmitState::Streaming { .. }) {
            let reason = reason.lines().next().unwrap_or_default();
            self.last_error = Some(format!("Could not stop the reply. {reason}"));
        }
    }

    pub(super) fn stop_pending(&self) -> bool {
        self.stopping.is_some() && matches!(self.submit, SubmitState::Streaming { .. })
    }
}
