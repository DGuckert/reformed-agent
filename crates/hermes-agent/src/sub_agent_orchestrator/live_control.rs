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
//! A steer is the child's own [`InterruptController::steer`], the mechanism
//! behind the main agent's `/steer`: the child sees the text with its next
//! tool result, after its current tool calls finish. A stop interrupts only
//! the child's controller; the child ends at its next turn boundary and its
//! partial answer returns as its result. A finished child keeps its
//! conversation, configuration and budgets, so `continue` runs it again on
//! them, narrowed to what the parent may grant now.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use hermes_core::{AgentResult, Message, MessageRole, ToolSchema};
use serde_json::{json, Value};

use super::continuation::{
    IterationPolicy, SubAgentBudgetUsage, SubAgentExecutionBudget, SubAgentResumeError,
};
use super::{
    initial_messages, BoxSendFuture, SubAgentError, SubAgentOrchestrator, SubAgentRequest,
};
use crate::agent_loop::AgentConfig;
use crate::interrupt::InterruptController;

#[cfg(test)]
#[path = "live_control_tests.rs"]
mod tests;

const DELEGATE_TASK: &str = "delegate_task";
/// Finished children each owner keeps for `continue`; the oldest goes first.
const FINISHED_KEPT_PER_OWNER: usize = 64;

static CHILDREN: LazyLock<Mutex<HashMap<String, Child>>> = LazyLock::new(Mutex::default);
static FINISH_ORDER: AtomicU64 = AtomicU64::new(0);

/// The owner an orchestrator's children are registered under: its parent
/// session or, without one, that orchestrator alone.
pub(super) fn owner_for(parent_session_id: Option<&str>) -> String {
    super::clean_config_string(parent_session_id).map_or_else(
        || format!("orchestrator-{}", uuid::Uuid::new_v4()),
        str::to_string,
    )
}

fn children() -> MutexGuard<'static, HashMap<String, Child>> {
    CHILDREN.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Child {
    owner: String,
    task: String,
    model: Option<String>,
    background: bool,
    started: Instant,
    state: State,
}

enum State {
    Running {
        interrupt: InterruptController,
        stop_requested: bool,
    },
    Finished {
        order: u64,
        /// `None` when the run left no conversation to continue.
        retained: Option<Box<Retained>>,
    },
}

/// What one run of a child is given, and what it keeps for `continue`.
#[derive(Clone, Default)]
pub(super) struct Retained {
    pub(super) config: AgentConfig,
    /// The conversation the run starts from; once finished, the one it left.
    pub(super) messages: Vec<Message>,
    pub(super) inherited_tools: Option<Vec<ToolSchema>>,
    /// The `model` the spawn asked for, from which its route was built.
    requested_model: Option<String>,
    toolset: Option<String>,
    budget: SubAgentExecutionBudget,
    pub(super) usage: SubAgentBudgetUsage,
}

/// One run of a registered child. Dropped without [`Self::finish`] (the
/// run was abandoned), the child is recorded as finished with nothing to
/// continue.
pub(super) struct LiveRun {
    id: String,
    pub(super) interrupt: InterruptController,
    pub(super) retained: Retained,
    finished: bool,
}

impl LiveRun {
    /// Register a new child as running.
    pub(super) fn spawn(orch: &SubAgentOrchestrator, req: &SubAgentRequest, id: &str) -> Self {
        let config = orch.build_child_config(req, id);
        let budget = SubAgentExecutionBudget {
            iteration_policy: IterationPolicy::Unlimited,
            // Each run keeps the orchestrator's per-run timeout, as a spawn
            // does; time spent finished is not execution.
            max_wall_clock_secs: orch.cfg.timeout.as_secs().max(1),
            max_total_tokens: None,
            max_spend_usd: config.max_cost_usd,
            max_concurrency: config.max_concurrent_delegates.max(1) as usize,
            max_depth: req.max_depth.max(1),
        };
        let retained = Retained {
            messages: initial_messages(&req.task, req.context.as_deref()),
            inherited_tools: (req.toolset.is_none() && !req.inherited_tool_schemas.is_empty())
                .then(|| req.inherited_tool_schemas.clone()),
            requested_model: req.model.clone(),
            toolset: req.toolset.clone(),
            usage: SubAgentBudgetUsage {
                depth: req.child_depth,
                ..SubAgentBudgetUsage::default()
            },
            config,
            budget,
        };
        let interrupt = InterruptController::new();
        children().insert(
            id.to_string(),
            Child {
                owner: orch.owner.clone(),
                task: req.task.clone(),
                model: req.model.clone(),
                background: req.background,
                started: Instant::now(),
                state: State::Running {
                    interrupt: interrupt.clone(),
                    stop_requested: false,
                },
            },
        );
        Self {
            id: id.to_string(),
            interrupt,
            retained,
            finished: false,
        }
    }

    /// Whether the parent asked this run to stop.
    pub(super) fn stop_requested(&self) -> bool {
        matches!(
            children().get(&self.id).map(|child| &child.state),
            Some(State::Running {
                stop_requested: true,
                ..
            })
        )
    }

    /// Record the run's end. A run that returned keeps its conversation for
    /// `continue`. Returns steer text the child never received.
    pub(super) fn finish(
        &mut self,
        outcome: &Result<AgentResult, SubAgentError>,
    ) -> Option<String> {
        let missed = self.interrupt.take_leftover_steer();
        let retained = outcome.as_ref().ok().map(|result| {
            let mut retained = std::mem::take(&mut self.retained);
            retained.messages = result
                .messages
                .iter()
                .filter(|message| message.role != MessageRole::System)
                .cloned()
                .collect();
            let usage = &mut retained.usage;
            usage.iterations_completed = usage
                .iterations_completed
                .saturating_add(result.total_turns);
            if let Some(stats) = result.usage.as_ref() {
                usage.total_tokens = usage.total_tokens.saturating_add(stats.total_tokens);
            }
            usage.spend_usd += run_spend_usd(result);
            Box::new(retained)
        });
        self.finished = true;
        mark_finished(&self.id, retained);
        missed
    }
}

impl Drop for LiveRun {
    fn drop(&mut self) {
        if !self.finished {
            self.interrupt.take_leftover_steer();
            mark_finished(&self.id, None);
        }
    }
}

/// What one run spent, as the parent counts a run's cost.
fn run_spend_usd(result: &AgentResult) -> f64 {
    result
        .session_cost_usd
        .or_else(|| result.usage.as_ref().and_then(|usage| usage.estimated_cost))
        .filter(|cost| cost.is_finite() && *cost >= 0.0)
        .unwrap_or(0.0)
}

fn mark_finished(id: &str, retained: Option<Box<Retained>>) {
    let mut children = children();
    let Some(child) = children.get_mut(id) else {
        return;
    };
    child.state = State::Finished {
        order: FINISH_ORDER.fetch_add(1, Ordering::Relaxed),
        retained,
    };
    let owner = child.owner.clone();
    let mut finished: Vec<(u64, String)> = children
        .iter()
        .filter_map(|(id, child)| match child.state {
            State::Finished { order, .. } if child.owner == owner => Some((order, id.clone())),
            _ => None,
        })
        .collect();
    if finished.len() > FINISHED_KEPT_PER_OWNER {
        finished.sort_unstable();
        for (_, id) in &finished[..finished.len() - FINISHED_KEPT_PER_OWNER] {
            children.remove(id);
        }
    }
}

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

fn not_continuable(id: &str) -> String {
    format!(
        "No finished subagent '{id}' in this conversation's spawn tree can be continued \
         (unknown id, not yours, or no longer retained). Spawn a new task instead."
    )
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
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(|action| action.trim().to_ascii_lowercase())
            .unwrap_or_default();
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

    fn list_children(&self) -> String {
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

    fn steer_child(&self, id: Option<&str>, message: Option<&str>) -> Result<String, String> {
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
        match children.get_mut(id) {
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
                interrupt.interrupt(Some("stopped by the parent agent".to_string()));
            }
            _ => return Err(no_live(id)),
        }
        Ok(json!({
            "action": "stop",
            "subagent_id": id,
            "status": "interrupt_requested",
            "note": "The subagent stops at its next turn boundary. Its partial result still \
                     returns as its completion message; do not wait or poll.",
        })
        .to_string())
    }

    /// Take a finished child for `continue`: check it is this parent's and
    /// can run, narrow what it keeps to what the parent may grant now, and
    /// mark it running so no second `continue` takes it.
    fn claim_for_continue(
        &self,
        id: Option<&str>,
        message: Option<&str>,
        background: bool,
        turn: &ParentTurn<'_>,
    ) -> Result<(SubAgentRequest, LiveRun), String> {
        let (Some(id), Some(message)) = (id, message) else {
            return Err(
                "action='continue' requires subagent_id (a finished child of yours) \
                        and a non-empty 'message' (its next instruction)."
                    .to_string(),
            );
        };
        let mut children = children();
        let child = children
            .get_mut(id)
            .filter(|child| child.owner == self.owner)
            .ok_or_else(|| not_continuable(id))?;
        let retained = match &child.state {
            State::Running { .. } => {
                return Err(format!(
                    "Subagent '{id}' is still running: use action='steer' to send it this \
                     message."
                ))
            }
            State::Finished { retained: None, .. } => {
                return Err(format!(
                    "Subagent '{id}' has no saved transcript to continue from. Spawn a new \
                     task instead."
                ))
            }
            State::Finished {
                retained: Some(retained),
                ..
            } => retained,
        };
        let mut retained = self.narrow_for_continue(id, retained, turn)?;
        retained.messages.push(Message::user(message));
        let interrupt = InterruptController::new();
        child.state = State::Running {
            interrupt: interrupt.clone(),
            stop_requested: false,
        };
        child.task = message.to_string();
        child.background = background;
        child.started = Instant::now();
        let req = SubAgentRequest {
            task: message.to_string(),
            context: None,
            toolset: retained.toolset.clone(),
            inherited_tool_schemas: Vec::new(),
            model: retained.requested_model.clone(),
            child_depth: retained.usage.depth,
            max_depth: retained.budget.max_depth,
            parent_budget_remaining_usd: turn.budget_remaining_usd,
            background,
        };
        Ok((
            req,
            LiveRun {
                id: id.to_string(),
                interrupt,
                retained,
                finished: false,
            },
        ))
    }

    /// What a continued child may use: its own route, tools, depth and spend
    /// cap, each narrowed to what the parent grants now and never wider.
    /// Mirrors [`super::continuation::revalidate_subagent_resume`] on the
    /// controls a child here has: the parent turn has no execution
    /// authority of its own to intersect, so its tools stand in for it.
    fn narrow_for_continue(
        &self,
        id: &str,
        retained: &Retained,
        turn: &ParentTurn<'_>,
    ) -> Result<Retained, String> {
        let refuse =
            |error: SubAgentResumeError| format!("Could not continue subagent '{id}': {error}");
        let probe = SubAgentRequest {
            model: retained.requested_model.clone(),
            child_depth: retained.usage.depth,
            max_depth: retained.budget.max_depth,
            ..SubAgentRequest::default()
        };
        let now = self.build_child_config(&probe, id);
        let before = &retained.config;
        if (&now.provider, &now.model, &now.delegation_base_url)
            != (&before.provider, &before.model, &before.delegation_base_url)
        {
            return Err(format!(
                "Subagent '{id}' ran on a model route this session no longer uses. Spawn a new \
                 task instead."
            ));
        }

        let mut narrowed = retained.clone();
        let budget = &mut narrowed.budget;
        budget.max_depth = budget.max_depth.min(turn.max_depth.max(1));
        let parent_cap = turn
            .budget_remaining_usd
            .map(|remaining| retained.usage.spend_usd + remaining.max(0.0));
        budget.max_spend_usd = match (budget.max_spend_usd, parent_cap) {
            (Some(own), Some(parent)) => Some(own.min(parent)),
            (own, parent) => own.or(parent),
        };
        budget.validate().map_err(refuse)?;
        narrowed.usage.validate().map_err(refuse)?;
        budget
            .check_usage(&narrowed.usage)
            .map_err(|violation| refuse(violation.into()))?;

        narrowed.config.max_cost_usd = budget.max_spend_usd;
        if let Some(tools) = narrowed.inherited_tools.as_mut() {
            tools.retain(|tool| turn.tool_schemas.iter().any(|now| now.name == tool.name));
        }
        Ok(narrowed)
    }
}

fn missing_id(action: &str) -> String {
    format!(
        "action='{action}' requires subagent_id (from the spawn dispatch response or \
         action='list')."
    )
}

/// Offer `delegate_task`'s live-control parameters only where children can
/// still be running when the model next calls it: an agent with a sub-agent
/// orchestrator. Elsewhere (a one-shot query, the gateway, ACP, a delegated
/// child) its children finish inside the call or never run here, so the
/// parameters are removed and the schema is the registered one again.
pub(crate) fn fit_delegate_schema(schemas: &mut [ToolSchema], live: bool) {
    let Some(schema) = schemas
        .iter_mut()
        .find(|schema| schema.name == DELEGATE_TASK)
    else {
        return;
    };
    let parameters = &mut schema.parameters;
    let Some(properties) = parameters.properties.as_mut() else {
        return;
    };
    if live {
        if properties.contains_key("action") {
            return;
        }
        properties.insert(
            "action".into(),
            json!({
                "type": "string",
                "enum": ["spawn", "list", "steer", "stop", "continue"],
                "default": "spawn",
                "description": "Live control of your sub-agents: 'list' = ids, tasks and status \
                    of running children; 'steer' = queue course-correction text into one \
                    running child without stopping it; 'stop' = end one running child early \
                    (its partial result still returns); 'continue' = give a FINISHED child a \
                    follow-up: it resumes its own conversation and returns like a spawn \
                    (honouring 'background'). The other control actions return immediately. \
                    'task' is needed only when spawning.",
            }),
        );
        properties.insert(
            "subagent_id".into(),
            json!({
                "type": "string",
                "description": "Required for action='steer'/'stop'/'continue' (the \
                    sub_agent_id from the spawn response or action='list').",
            }),
        );
        properties.insert(
            "message".into(),
            json!({
                "type": "string",
                "description": "Required for action='steer': the course correction, delivered \
                    to the child as a user message after its current tool calls. Be directive \
                    and specific. For 'continue': the child's next instruction.",
            }),
        );
        parameters.required = None;
    } else if properties.shift_remove("action").is_some() {
        properties.shift_remove("subagent_id");
        properties.shift_remove("message");
        if properties.contains_key("task") {
            parameters.required = Some(vec!["task".into()]);
        }
    }
}
