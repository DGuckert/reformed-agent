use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use hermes_core::{AgentResult, Message, MessageRole, ToolSchema};

use crate::agent_loop::AgentConfig;
use crate::interrupt::InterruptController;
use crate::sub_agent_orchestrator::continuation::{
    IterationPolicy, SubAgentBudgetUsage, SubAgentExecutionBudget,
};
use crate::sub_agent_orchestrator::{
    initial_messages, SubAgentError, SubAgentOrchestrator, SubAgentRequest,
};

/// Finished children each owner keeps for `continue`; the oldest goes first.
pub(super) const FINISHED_KEPT_PER_OWNER: usize = 64;
/// Finished children kept across all owners, so a long process that serves
/// many sessions holds a bounded registry; the oldest goes first, whoever
/// owns it.
pub(super) const FINISHED_KEPT: usize = 256;

static CHILDREN: LazyLock<Mutex<HashMap<String, Child>>> = LazyLock::new(Mutex::default);
static FINISH_ORDER: AtomicU64 = AtomicU64::new(0);

pub(super) fn children() -> MutexGuard<'static, HashMap<String, Child>> {
    CHILDREN.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Child {
    pub(super) owner: String,
    pub(super) task: String,
    pub(super) model: Option<String>,
    pub(super) background: bool,
    pub(super) started: Instant,
    pub(super) state: State,
}

pub(super) enum State {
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
pub(in crate::sub_agent_orchestrator) struct Retained {
    pub(in crate::sub_agent_orchestrator) config: AgentConfig,
    /// The conversation the run starts from; once finished, the one it left.
    pub(in crate::sub_agent_orchestrator) messages: Vec<Message>,
    pub(in crate::sub_agent_orchestrator) inherited_tools: Option<Vec<ToolSchema>>,
    /// Registry schemas available to a spawn without an explicit inherited list.
    pub(super) spawn_registry_tools: Vec<ToolSchema>,
    /// The `model` the spawn asked for, from which its route was built.
    pub(super) requested_model: Option<String>,
    pub(super) toolset: Option<String>,
    pub(super) budget: SubAgentExecutionBudget,
    pub(in crate::sub_agent_orchestrator) usage: SubAgentBudgetUsage,
}

impl Retained {
    /// What a new child's first run is given.
    fn for_spawn(orch: &SubAgentOrchestrator, req: &SubAgentRequest, id: &str) -> Self {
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
        let inherited_tools = (req.toolset.is_none() && !req.inherited_tool_schemas.is_empty())
            .then(|| req.inherited_tool_schemas.clone());
        let spawn_registry_tools = if inherited_tools.is_none() {
            let mut tools = orch.cfg.tool_registry.schemas();
            tools.sort_by(|a, b| a.name.cmp(&b.name));
            tools
        } else {
            Vec::new()
        };
        Self {
            messages: initial_messages(&req.task, req.context.as_deref()),
            inherited_tools,
            spawn_registry_tools,
            requested_model: req.model.clone(),
            toolset: req.toolset.clone(),
            usage: SubAgentBudgetUsage {
                depth: req.child_depth,
                ..SubAgentBudgetUsage::default()
            },
            config,
            budget,
        }
    }
}

/// One run of a registered child. Dropped without [`Self::finish`] (the
/// run was abandoned), the child is recorded as finished with nothing to
/// continue.
pub(in crate::sub_agent_orchestrator) struct LiveRun {
    pub(super) id: String,
    pub(in crate::sub_agent_orchestrator) interrupt: InterruptController,
    pub(in crate::sub_agent_orchestrator) retained: Retained,
    pub(super) finished: bool,
}

impl LiveRun {
    /// Register a new child as running.
    pub(in crate::sub_agent_orchestrator) fn spawn(
        orch: &SubAgentOrchestrator,
        req: &SubAgentRequest,
        id: &str,
    ) -> Self {
        let retained = Retained::for_spawn(orch, req, id);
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
    pub(in crate::sub_agent_orchestrator) fn stop_requested(&self) -> bool {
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
    pub(in crate::sub_agent_orchestrator) fn finish(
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
pub(super) fn run_spend_usd(result: &AgentResult) -> f64 {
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
    evict_oldest(&mut children, FINISHED_KEPT_PER_OWNER, Some(owner.as_str()));
    evict_oldest(&mut children, FINISHED_KEPT, None);
}

impl SubAgentOrchestrator {
    /// Number of currently running children owned by this orchestrator.
    pub(crate) fn running_children_count(&self) -> u32 {
        let count = children()
            .values()
            .filter(|child| {
                child.owner == self.owner && matches!(child.state, State::Running { .. })
            })
            .count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

/// Remove the oldest finished children beyond `keep`: `owner`'s, or with
/// `None` everyone's. Running children stay.
pub(super) fn evict_oldest(
    children: &mut HashMap<String, Child>,
    keep: usize,
    owner: Option<&str>,
) {
    let mut finished: Vec<(u64, String)> = children
        .iter()
        .filter(|(_, child)| owner.is_none_or(|owner| child.owner == owner))
        .filter_map(|(id, child)| match child.state {
            State::Finished { order, .. } => Some((order, id.clone())),
            State::Running { .. } => None,
        })
        .collect();
    if finished.len() <= keep {
        return;
    }
    finished.sort_unstable();
    for (_, id) in &finished[..finished.len() - keep] {
        children.remove(id);
    }
}
