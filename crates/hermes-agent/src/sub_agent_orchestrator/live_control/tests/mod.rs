use super::registry::{
    children, evict_oldest, run_spend_usd, Child, Retained, State, FINISHED_KEPT_PER_OWNER,
};
use super::schema::DELEGATE_TASK;
use super::{fit_delegate_schema, LiveRun, ParentTurn};
use crate::agent_loop::{AgentConfig, ToolRegistry};
use crate::interrupt::InterruptController;
use crate::sub_agent_orchestrator::continuation::{SubAgentBudgetUsage, SubAgentExecutionBudget};
use crate::sub_agent_orchestrator::{
    format_background_delegation_notification, SubAgentLineage, SubAgentOrchestrator,
    SubAgentOrchestratorConfig, SubAgentRequest, SubAgentStatus,
};
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use hermes_core::{
    AgentError, AgentResult, FunctionCall, JsonSchema, LlmProvider, LlmResponse, Message,
    MessageRole, StreamChunk, ToolCall, ToolSchema, UsageStats,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::{mpsc, Notify, Semaphore};

mod control;
mod hardening;
mod registry;
mod resume;
mod schema;

/// Bounds only a hang: a loaded host may take seconds to run a child.
const HANG: Duration = Duration::from_secs(60);

type Reply = BoxFuture<'static, Result<LlmResponse, AgentError>>;

/// What one model call was sent.
struct Seen {
    messages: Vec<Message>,
    tools: Vec<String>,
}

/// Answers model call `n` (from 0) with `reply(n)` and records each call.
struct Script<F> {
    calls: AtomicUsize,
    seen: Mutex<Vec<Seen>>,
    reply: F,
}

impl<F: Fn(usize) -> Reply + Send + Sync> Script<F> {
    fn new(reply: F) -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            seen: Mutex::default(),
            reply,
        })
    }

    fn seen(&self, call: usize) -> (Vec<Message>, Vec<String>) {
        let seen = self.seen.lock().unwrap();
        (seen[call].messages.clone(), seen[call].tools.clone())
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl<F: Fn(usize) -> Reply + Send + Sync> LlmProvider for Script<F> {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> Result<LlmResponse, AgentError> {
        self.seen.lock().unwrap().push(Seen {
            messages: messages.to_vec(),
            tools: tools.iter().map(|tool| tool.name.clone()).collect(),
        });
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        (self.reply)(call).await
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

fn answer(message: Message, cost: Option<f64>) -> Result<LlmResponse, AgentError> {
    let finish = if message.tool_calls.is_some() {
        "tool_calls"
    } else {
        "stop"
    };
    Ok(LlmResponse {
        message,
        usage: cost.map(|cost| UsageStats {
            estimated_cost: Some(cost),
            ..UsageStats::default()
        }),
        model: "scripted".into(),
        finish_reason: Some(finish.into()),
    })
}

fn text(content: &'static str) -> Reply {
    Box::pin(async move { answer(Message::assistant(content), None) })
}

/// `content` with one call to the `probe` tool.
fn probe_call(content: &'static str) -> Message {
    Message::assistant_with_tool_calls(
        Some(content.into()),
        vec![ToolCall {
            id: "probe-1".into(),
            function: FunctionCall {
                name: "probe".into(),
                arguments: "{}".into(),
            },
            extra_content: None,
        }],
    )
}

/// The user and assistant turns of what a model call was sent.
fn conversation(messages: &[Message]) -> Vec<(MessageRole, String)> {
    messages
        .iter()
        .filter(|m| m.role != MessageRole::System)
        .map(|m| (m.role, m.content.clone().unwrap_or_default()))
        .collect()
}

/// Holds a model call until the test releases it, telling the test it is
/// waiting.
#[derive(Clone)]
struct Gate {
    reached: Arc<Notify>,
    release: Arc<Semaphore>,
}

impl Gate {
    fn new() -> Self {
        Self {
            reached: Arc::new(Notify::new()),
            release: Arc::new(Semaphore::new(0)),
        }
    }

    fn hold(&self, message: Message) -> Reply {
        let gate = self.clone();
        Box::pin(async move {
            gate.reached.notify_one();
            let _permit = gate.release.acquire().await;
            answer(message, None)
        })
    }

    async fn reached(&self) {
        tokio::time::timeout(HANG, self.reached.notified())
            .await
            .expect("the child reached its model call");
    }

    fn open(&self) {
        self.release.add_permits(1);
    }
}

fn probe_registry(probe: impl Fn() -> String + Send + Sync + 'static) -> ToolRegistry {
    let mut registry = ToolRegistry::new();
    registry.register(
        "probe",
        ToolSchema::new("probe", "Probe", JsonSchema::new("object")),
        Arc::new(move |_| Ok(probe())),
    );
    registry
}

struct Fixture {
    orch: Arc<SubAgentOrchestrator>,
    session: String,
    completions: mpsc::UnboundedReceiver<String>,
    home: tempfile::TempDir,
}

fn fixture(
    session: Option<&str>,
    model: &str,
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
) -> Fixture {
    timed_fixture(session, model, provider, registry, HANG)
}

fn timed_fixture(
    session: Option<&str>,
    model: &str,
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
    timeout: Duration,
) -> Fixture {
    let parent_config = AgentConfig {
        max_turns: 2,
        model: model.into(),
        max_concurrent_delegates: 3,
        ..AgentConfig::default()
    };
    configured_fixture(session, parent_config, provider, registry, timeout)
}

fn configured_fixture(
    session: Option<&str>,
    parent_config: AgentConfig,
    provider: Arc<dyn LlmProvider>,
    registry: ToolRegistry,
    timeout: Duration,
) -> Fixture {
    let session = session
        .map(str::to_string)
        .unwrap_or_else(|| format!("live-{}", uuid::Uuid::new_v4()));
    let home = tempfile::tempdir().unwrap();
    let (completed, completions) = mpsc::unbounded_channel();
    let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config,
        tool_registry: Arc::new(registry),
        llm_provider: provider,
        parent_credential_pool: None,
        parent_interrupt: InterruptController::new(),
        hermes_home: home.path().to_path_buf(),
        parent_session_id: Some(session.clone()),
        timeout,
        background_delegation_callback: Some(Arc::new(move |text: &str| {
            let _ = completed.send(text.to_string());
        })),
        code_index: None,
    }));
    Fixture {
        orch,
        session,
        completions,
        home,
    }
}

fn request(task: &str, background: bool) -> SubAgentRequest {
    SubAgentRequest {
        task: task.into(),
        child_depth: 1,
        max_depth: 4,
        background,
        ..SubAgentRequest::default()
    }
}

fn turn(tool_schemas: &[ToolSchema]) -> ParentTurn<'_> {
    ParentTurn {
        tool_schemas,
        max_depth: 4,
        budget_remaining_usd: None,
    }
}

async fn act(orch: &Arc<SubAgentOrchestrator>, args: Value) -> Result<String, String> {
    act_in(orch, args, turn(&[])).await
}

async fn act_in(
    orch: &Arc<SubAgentOrchestrator>,
    args: Value,
    turn: ParentTurn<'_>,
) -> Result<String, String> {
    orch.live_control(&args, turn)
        .expect("a control action")
        .await
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}

async fn spawn(orch: &Arc<SubAgentOrchestrator>, req: SubAgentRequest) -> (String, Value) {
    let out = parse(&orch.execute(req).await);
    (out["sub_agent_id"].as_str().unwrap().to_string(), out)
}

async fn completion(fixture: &mut Fixture) -> String {
    tokio::time::timeout(HANG, fixture.completions.recv())
        .await
        .expect("a background completion")
        .expect("callback kept")
}

fn listed_ids(list: &str) -> Vec<String> {
    parse(list)["subagents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["subagent_id"].as_str().unwrap().to_string())
        .collect()
}

fn no_live_text(id: &str) -> String {
    format!(
        "No live subagent '{id}' in this conversation's spawn tree. It may have already \
         finished (its result arrives as a normal completion message). Use action='list' to \
         see live children."
    )
}

fn not_continuable_text(id: &str) -> String {
    format!(
        "No finished subagent '{id}' in this conversation's spawn tree can be continued \
         (unknown id, not yours, or no longer retained). Spawn a new task instead."
    )
}
