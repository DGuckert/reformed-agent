use std::time::Instant;

use hermes_core::Message;

use super::actions::ParentTurn;
use super::registry::{children, Child, LiveRun, Retained, State};
use crate::agent_loop::AgentConfig;
use crate::interrupt::InterruptController;
use crate::sub_agent_orchestrator::continuation::SubAgentResumeError;
use crate::sub_agent_orchestrator::{SubAgentOrchestrator, SubAgentRequest};

fn not_continuable(id: &str) -> String {
    format!(
        "No finished subagent '{id}' in this conversation's spawn tree can be continued \
         (unknown id, not yours, or no longer retained). Spawn a new task instead."
    )
}

impl SubAgentOrchestrator {
    /// Take a finished child for `continue`: check it is this parent's and
    /// can run, narrow what it keeps to what the parent may grant now, and
    /// mark it running so no second `continue` takes it.
    pub(super) fn claim_for_continue(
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
        super::actions::check_message_size("continue", message)?;
        let mut children = children();
        let child = children
            .get_mut(id)
            .filter(|child| child.owner == self.owner)
            .ok_or_else(|| not_continuable(id))?;
        let mut retained =
            self.narrow_for_continue(id, finished_retained(id, &child.state)?, turn)?;
        retained.messages.push(Message::user(message));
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
        Ok((req, rerun(child, id, message, background, retained)))
    }

    /// What a continued child may use: its own route, tools, depth and spend
    /// cap, each narrowed to what the parent grants now and never wider, on
    /// the parent's configuration now.
    /// Mirrors [`crate::sub_agent_orchestrator::continuation::revalidate_subagent_resume`] on the
    /// controls a child here has: the parent turn has no execution
    /// authority of its own to intersect, so its tools stand in for it.
    pub(super) fn narrow_for_continue(
        &self,
        id: &str,
        retained: &Retained,
        turn: &ParentTurn<'_>,
    ) -> Result<Retained, String> {
        let refuse =
            |error: SubAgentResumeError| format!("Could not continue subagent '{id}': {error}");
        let mut narrowed = retained.clone();
        narrowed.config = self.config_for_continue(id, retained)?;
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

        let config = &mut narrowed.config;
        config.max_cost_usd = budget.max_spend_usd;
        // The child's own delegation gate reads this, not the budget.
        config.max_delegate_depth = config.max_delegate_depth.min(budget.max_depth);
        let mut tools = narrowed
            .inherited_tools
            .take()
            .unwrap_or_else(|| std::mem::take(&mut narrowed.spawn_registry_tools));
        tools.retain(|tool| turn.tool_schemas.iter().any(|now| now.name == tool.name));
        narrowed.inherited_tools = Some(tools);
        Ok(narrowed)
    }

    /// The child configuration this session would build now, refused when
    /// it would move the child to another model route.
    fn config_for_continue(&self, id: &str, retained: &Retained) -> Result<AgentConfig, String> {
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
        Ok(now)
    }
}

/// The conversation a finished child kept, or why it cannot be continued.
fn finished_retained<'a>(id: &str, state: &'a State) -> Result<&'a Retained, String> {
    match state {
        State::Running { .. } => Err(format!(
            "Subagent '{id}' is still running: use action='steer' to send it this message."
        )),
        State::Finished { retained: None, .. } => Err(format!(
            "Subagent '{id}' has no saved transcript to continue from. Spawn a new task instead."
        )),
        State::Finished {
            retained: Some(retained),
            ..
        } => Ok(retained),
    }
}

/// Mark `child` running again for `message` and start its run.
fn rerun(
    child: &mut Child,
    id: &str,
    message: &str,
    background: bool,
    retained: Retained,
) -> LiveRun {
    let interrupt = InterruptController::new();
    child.state = State::Running {
        interrupt: interrupt.clone(),
        stop_requested: false,
    };
    child.task = message.to_string();
    child.background = background;
    child.started = Instant::now();
    LiveRun {
        id: id.to_string(),
        interrupt,
        retained,
        finished: false,
    }
}
