use std::sync::Arc;

use hermes_core::ToolSchema;
use serde_json::{json, Value};

use super::registry::{children, Child, State};
use crate::sub_agent_orchestrator::{BoxSendFuture, SubAgentOrchestrator};

/// The parent turn a control action runs in.
pub(crate) struct ParentTurn<'a> {
    /// Tools the parent offers this turn: a continued child keeps only these.
    pub(crate) tool_schemas: &'a [ToolSchema],
    /// The parent's delegation depth limit now.
    pub(crate) max_depth: u32,
    /// The parent's remaining budget now, when known.
    pub(crate) budget_remaining_usd: Option<f64>,
}

fn no_live(id: &str) -> String {
    format!(
        "No live subagent '{id}' in this conversation's spawn tree. It may have already \
         finished (its result arrives as a normal completion message). Use action='list' to \
         see live children."
    )
}

/// `delegate_task`'s `action`, trimmed and lower-cased; empty when absent.
fn action_of(args: &Value) -> String {
    args.get("action")
        .and_then(Value::as_str)
        .map(|action| action.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Whether a `delegate_task` call with these arguments starts a child run (a
/// spawn or a `continue`), which the delegation pause and concurrency cap
/// limit. The other actions act on children already running. Arguments that
/// do not parse count as a spawn.
pub(crate) fn starts_run(arguments: &str) -> bool {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .is_none_or(|args| matches!(action_of(&args).as_str(), "" | "spawn" | "continue"))
}

/// Shared UTF-8 byte-length cap for steering and continuation messages.
pub(super) const MAX_CONTROL_MESSAGE_BYTES: usize = 32 * 1024;

pub(super) fn check_message_size(action: &str, message: &str) -> Result<(), String> {
    if message.len() > MAX_CONTROL_MESSAGE_BYTES {
        return Err(format!(
            "action='{action}' message exceeds the {MAX_CONTROL_MESSAGE_BYTES}-byte limit ({} \
             bytes).",
            message.len()
        ));
    }
    Ok(())
}

fn text_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

impl SubAgentOrchestrator {
    /// Run `delegate_task`'s live-control `action`. `None` for a spawn (no
    /// action, or `spawn`), which the caller runs as before. Every action
    /// but `continue` returns at once; `continue` returns like a spawn.
    pub(crate) fn live_control(
        self: &Arc<Self>,
        args: &Value,
        turn: ParentTurn<'_>,
    ) -> Option<BoxSendFuture<Result<String, String>>> {
        let action = action_of(args);
        let id = text_arg(args, "subagent_id");
        let message = text_arg(args, "message");
        let result = match action.as_str() {
            "" | "spawn" => return None,
            "list" => Ok(self.list_children()),
            "steer" => self.steer_child(id, message),
            "stop" => self.stop_child(id),
            "continue" => {
                let background = args
                    .get("background")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                match self.claim_for_continue(id, message, background, &turn) {
                    Ok((req, live)) => {
                        let this = self.clone();
                        return Some(Box::pin(async move {
                            let id = live.id.clone();
                            Ok(this.run_request(req, id, live).await)
                        }));
                    }
                    Err(error) => Err(error),
                }
            }
            other => Err(format!(
                "Unknown action '{other}'. Use spawn (default), list, steer, stop, or continue."
            )),
        };
        Some(Box::pin(std::future::ready(result)))
    }

    pub(super) fn list_children(&self) -> String {
        let children = children();
        let mut running: Vec<_> = children
            .iter()
            .filter(|(_, child)| child.owner == self.owner)
            .filter_map(|(id, child)| match child.state {
                State::Running { stop_requested, .. } => {
                    Some((child.started, id, child, stop_requested))
                }
                State::Finished { .. } => None,
            })
            .collect();
        running.sort_by_key(|(started, ..)| *started);
        let entries: Vec<Value> = running
            .into_iter()
            .map(|(started, id, child, stop_requested)| {
                json!({
                    "subagent_id": id,
                    "goal": child.task,
                    "model": child.model,
                    "status": if stop_requested { "stopping" } else { "running" },
                    "background": child.background,
                    "running_seconds": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                    "accepting_steer": !stop_requested,
                })
            })
            .collect();
        let empty = entries.is_empty();
        let mut payload = json!({"action": "list", "count": entries.len(), "subagents": entries});
        if empty {
            payload["note"] = json!(
                "No live subagents right now. Children that already finished have delivered (or \
                 will deliver) their results as normal completion messages; there is nothing to \
                 steer or stop."
            );
        }
        payload.to_string()
    }

    pub(super) fn steer_child(
        &self,
        id: Option<&str>,
        message: Option<&str>,
    ) -> Result<String, String> {
        let id = id.ok_or_else(|| missing_id("steer"))?;
        let children = children();
        let interrupt = match children.get(id) {
            Some(Child {
                owner,
                state: State::Running { interrupt, .. },
                ..
            }) if *owner == self.owner => interrupt,
            _ => return Err(no_live(id)),
        };
        let message = message.ok_or_else(|| {
            "action='steer' requires a non-empty 'message' describing the course correction."
                .to_string()
        })?;
        check_message_size("steer", message)?;
        if !interrupt.steer(message) {
            return Err(format!(
                "Subagent '{id}' is no longer accepting steering (finishing or already \
                 finished). Its result arrives as a normal completion message; once it has, \
                 action='continue' with this subagent_id gives it a follow-up."
            ));
        }
        Ok(json!({
            "action": "steer",
            "subagent_id": id,
            "status": "queued",
            "note": "Steering text queued. The subagent sees it as a user message after its \
                     current tool calls, which are never cut. If the child finishes before a \
                     delivery boundary remains, the text is reported back as missed_steer in \
                     its result.",
        })
        .to_string())
    }

    fn stop_child(&self, id: Option<&str>) -> Result<String, String> {
        let id = id.ok_or_else(|| missing_id("stop"))?;
        let mut children = children();
        let missed = match children.get_mut(id) {
            Some(Child {
                owner,
                state:
                    State::Running {
                        interrupt,
                        stop_requested,
                    },
                ..
            }) if *owner == self.owner => {
                *stop_requested = true;
                // A stop drops a steer the child has not read: hand it back.
                let missed = interrupt.take_leftover_steer();
                interrupt.interrupt(Some("stopped by the parent agent".to_string()));
                missed
            }
            _ => return Err(no_live(id)),
        };
        let mut out = json!({
            "action": "stop",
            "subagent_id": id,
            "status": "interrupt_requested",
            "note": "The subagent stops at its next turn boundary. Its partial result still \
                     returns as its completion message; do not wait or poll. missed_steer, \
                     when present, is steering text it never read.",
        });
        if let Some(text) = missed {
            out["missed_steer"] = json!(text);
        }
        Ok(out.to_string())
    }
}

fn missing_id(action: &str) -> String {
    format!(
        "action='{action}' requires subagent_id (from the spawn dispatch response or \
         action='list')."
    )
}
