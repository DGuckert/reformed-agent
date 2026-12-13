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
        let effect = ChatEffect::StopTurn {
            run: *run,
            session_id: session_id.clone(),
            op_id: op_id.clone(),
        };
        self.stopping = Some(op_id.clone());
        self.last_error = None;
        Some(effect)
    }

    /// Applies the gateway's answer to the stop for turn `op_id`. An accepted stop waits for
    /// the turn's completion; a refused or failed one leaves the turn running and can be sent
    /// again.
    pub fn on_stop_result(&mut self, run: u64, op_id: &str, result: Result<(), String>) {
        if run == 0 || run != self.active_run || self.stopping.as_deref() != Some(op_id) {
            return;
        }
        let Err(reason) = result else {
            return;
        };
        self.stopping = None;
        let streaming = matches!(&self.submit, SubmitState::Streaming { op_id: current, .. }
            if current == op_id);
        if streaming {
            let reason = reason.lines().next().unwrap_or_default();
            self.last_error = Some(format!("Could not stop the reply. {reason}"));
        }
    }

    pub(super) fn stop_pending(&self) -> bool {
        matches!(&self.submit, SubmitState::Streaming { op_id, .. }
            if self.stopping.as_deref() == Some(op_id.as_str()))
    }
}
