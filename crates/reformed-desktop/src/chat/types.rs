//! Data types and constants for the pure Desktop D3b conversation state model.

use crate::session_controls::{SessionDefaultsPatch, SessionDefaultsState};

/// Maximum messages retained in the visible transcript before the oldest is evicted.
pub const MAX_TRANSCRIPT_MESSAGES: usize = 200;
/// Maximum UTF-8 bytes retained per message across streamed deltas or terminal payloads.
pub const MAX_MESSAGE_BYTES: usize = 512 * 1024;
/// Maximum tool calls kept per reply; later calls are not listed.
pub const MAX_TOOL_CALLS: usize = 100;
pub(super) const MAX_COMPLETED_ADMISSIONS: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
    System,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageStatus {
    Streaming,
    Complete,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: String,
    pub role: Role,
    pub content: String,
    pub status: MessageStatus,
    /// The tool calls this reply's turn reported, in arrival order.
    pub tools: Vec<ToolCall>,
}

/// One tool call of a reply's turn, as `tool.start` and `tool.complete` reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub context: String,
    pub outcome: ToolOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolOutcome {
    Running,
    /// Finished, with the gateway's one-line summary.
    Done(String),
    /// Ended by the turn without finishing, with the gateway's error.
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionLifecycle {
    Disconnected,
    CreatingSession {
        run: u64,
        epoch: String,
        request_id: String,
    },
    Replaying {
        run: u64,
        session_id: String,
        epoch: String,
        request_id: String,
    },
    Ready {
        run: u64,
        session_id: String,
        epoch: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitState {
    Idle,
    Submitting {
        op_id: String,
        run: u64,
        session_id: String,
        epoch: String,
        prompt: String,
    },
    Streaming {
        op_id: String,
        run: u64,
        session_id: String,
        epoch: String,
        prompt: String,
        admission_id: Option<String>,
    },
    Uncertain {
        op_id: String,
        session_id: String,
        epoch: String,
        prompt: String,
        admission_id: Option<String>,
        reason: String,
    },
    Failed {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitRejected {
    NotReady,
    InFlight,
    UncertainOutcome,
    Empty,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitError {
    Timeout(String),
    Transport(String),
    Rejected(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitReceipt {
    pub admission_id: Option<String>,
    pub terminal: bool,
    pub failed: bool,
    pub error: Option<String>,
}

/// Off-paint gateway command emitted by a pure state transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEffect {
    CreateSession {
        run: u64,
        epoch: String,
        request_id: String,
    },
    ReplayEvents {
        run: u64,
        session_id: String,
        epoch: String,
        last_seen: u64,
        request_id: String,
    },
    SubmitPrompt {
        run: u64,
        session_id: String,
        epoch: String,
        op_id: String,
        text: String,
    },
    LoadSessionDefaults {
        run: u64,
        session_id: String,
    },
    UpdateSessionDefaults {
        run: u64,
        session_id: String,
        expected_revision: u64,
        patch: SessionDefaultsPatch,
    },
    /// `session.interrupt` for this window's streaming turn `op_id`.
    StopTurn {
        run: u64,
        session_id: String,
        op_id: String,
        request_id: String,
    },
}

impl ChatEffect {
    pub fn run(&self) -> u64 {
        match self {
            ChatEffect::CreateSession { run, .. }
            | ChatEffect::ReplayEvents { run, .. }
            | ChatEffect::SubmitPrompt { run, .. }
            | ChatEffect::LoadSessionDefaults { run, .. }
            | ChatEffect::UpdateSessionDefaults { run, .. }
            | ChatEffect::StopTurn { run, .. } => *run,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayEvent {
    pub run: u64,
    pub session_id: Option<String>,
    pub seq: Option<u64>,
    pub replay_epoch: Option<String>,
    pub kind: GatewayEventKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayEventKind {
    MessageStart {
        turn_id: Option<String>,
        admission_id: Option<String>,
    },
    MessageDelta {
        turn_id: Option<String>,
        admission_id: Option<String>,
        text: String,
    },
    MessageComplete {
        turn_id: Option<String>,
        admission_id: Option<String>,
        text: String,
        status: String,
        error: Option<String>,
    },
    ToolStart {
        admission_id: Option<String>,
        tool_id: String,
        name: String,
        context: String,
    },
    ToolComplete {
        admission_id: Option<String>,
        tool_id: String,
        name: String,
        /// `Ok(summary)`, or `Err(error)` for a call the turn ended without finishing.
        result: Result<String, String>,
    },
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayBatch {
    pub events: Vec<GatewayEvent>,
    pub latest_seq: u64,
    pub truncated: bool,
    pub epoch: Option<String>,
}

/// Read-only view of the conversation state for the UI thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatSnapshot {
    pub lifecycle: SessionLifecycle,
    pub submit: SubmitState,
    pub transcript: Vec<ChatMessage>,
    pub last_seq: u64,
    pub last_error: Option<String>,
    pub confirmed_seq: u64,
    pub confirmed_prompt: Option<String>,
    pub defaults: SessionDefaultsState,
    /// A stop was sent for the streaming turn and its completion has not arrived.
    pub stopping: bool,
}

impl ChatSnapshot {
    pub fn can_submit(&self) -> bool {
        can_submit_pair(&self.lifecycle, &self.submit)
    }
}

pub(super) fn can_submit_pair(lifecycle: &SessionLifecycle, submit: &SubmitState) -> bool {
    matches!(lifecycle, SessionLifecycle::Ready { .. })
        && matches!(submit, SubmitState::Idle | SubmitState::Failed { .. })
}
