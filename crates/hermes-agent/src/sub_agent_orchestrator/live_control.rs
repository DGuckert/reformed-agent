//! Live control of delegated sub-agents through `delegate_task`'s `action`
//! parameter: `list` this parent's running children, `steer` one, `stop` one,
//! or `continue` a finished one with a follow-up.
//!
//! Children live in one process-wide registry keyed by sub-agent id, so an
//! orchestrator rebuilt for the same session (a model switch, a narrowed tool
//! surface) still reaches them. Each entry names its owner: the parent session
//! id or, without one, the orchestrator that spawned it. Every action refuses
//! an id the caller does not own, with the same text as an unknown id.
//!
//! A steer is the child's own [`InterruptController::steer`](crate::interrupt::InterruptController::steer), the mechanism
//! behind the main agent's `/steer`: the child sees the text with its next
//! tool result, after its current tool calls finish. A stop interrupts only
//! the child's controller; the child ends at its next turn boundary and its
//! partial answer returns as its result. A finished child keeps its
//! conversation, configuration and budgets, so `continue` runs it again on
//! them, narrowed to what the parent may grant now.

mod actions;
mod registry;
mod resume;
mod schema;

pub(crate) use actions::{starts_run, ParentTurn};
pub(super) use registry::LiveRun;
pub(crate) use schema::fit_delegate_schema;

#[cfg(test)]
#[path = "live_control/tests/mod.rs"]
mod tests;

/// The owner an orchestrator's children are registered under: its parent
/// session or, without one, that orchestrator alone.
pub(super) fn owner_for(parent_session_id: Option<&str>) -> String {
    super::clean_config_string(parent_session_id).map_or_else(
        || format!("orchestrator-{}", uuid::Uuid::new_v4()),
        str::to_string,
    )
}
