use super::*;
use crate::agent_loop::ToolRegistry;
use crate::sub_agent_orchestrator::{
    format_background_delegation_notification, SubAgentLineage, SubAgentOrchestratorConfig,
    SubAgentStatus,
};
use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use hermes_core::{
    AgentError, FunctionCall, JsonSchema, LlmProvider, LlmResponse, StreamChunk, ToolCall,
    UsageStats,
};
use std::sync::atomic::AtomicUsize;
use std::sync::OnceLock;
use std::time::Duration;
use tokio::sync::{mpsc, Notify, Semaphore};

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
    let session = session
        .map(str::to_string)
        .unwrap_or_else(|| format!("live-{}", uuid::Uuid::new_v4()));
    let home = tempfile::tempdir().unwrap();
    let (completed, completions) = mpsc::unbounded_channel();
    let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: AgentConfig {
            max_turns: 2,
            model: model.into(),
            max_concurrent_delegates: 3,
            ..AgentConfig::default()
        },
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

#[tokio::test]
async fn a_spawn_runs_as_before_and_unknown_actions_are_refused() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    for spawn_args in [
        json!({"task": "t"}),
        json!({"action": "spawn", "task": "t"}),
        json!({"action": " Spawn "}),
        json!({"action": 7}),
    ] {
        assert!(fx.orch.live_control(&spawn_args, turn(&[])).is_none());
    }
    assert_eq!(
        act(&fx.orch, json!({"action": " Pause "})).await,
        Err("Unknown action 'pause'. Use spawn (default), list, steer, stop, or continue.".into())
    );
}

#[tokio::test]
async fn list_shows_only_this_parents_running_children() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => held.hold(Message::assistant("first answer")),
        _ => text("done"),
    });
    let mut mine = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let other = fixture(None, "m", provider, ToolRegistry::new());

    let empty = parse(&act(&other.orch, json!({"action": "list"})).await.unwrap());
    assert_eq!(empty["count"], 0);
    assert!(empty["note"]
        .as_str()
        .unwrap()
        .starts_with("No live subagents"));

    let mut req = request("survey the fixtures", true);
    req.model = Some("child-model".into());
    let (id, dispatched) = spawn(&mine.orch, req).await;
    assert_eq!(dispatched["status"], "dispatched");
    let list = parse(&act(&mine.orch, json!({"action": "list"})).await.unwrap());
    assert_eq!(list["action"], "list");
    assert_eq!(list["count"], 1);
    assert!(list.get("note").is_none());
    let entry = &list["subagents"][0];
    assert_eq!(entry["subagent_id"], id.as_str());
    assert_eq!(entry["goal"], "survey the fixtures");
    assert_eq!(entry["model"], "child-model");
    assert_eq!(entry["status"], "running");
    assert_eq!(entry["background"], true);
    assert_eq!(entry["accepting_steer"], true);
    assert!(entry["running_seconds"].as_f64().unwrap() >= 0.0);
    assert!(listed_ids(&act(&other.orch, json!({"action": "list"})).await.unwrap()).is_empty());

    gate.reached().await;
    gate.open();
    assert!(completion(&mut mine).await.contains("Status: completed"));
    assert_eq!(
        parse(&act(&mine.orch, json!({"action": "list"})).await.unwrap())["count"],
        0
    );
}

#[tokio::test]
async fn a_rebuilt_orchestrator_for_the_same_session_lists_the_child_in_start_order() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |_| held.hold(Message::assistant("done")));
    let mut first = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let rebuilt = fixture(
        Some(&first.session.clone()),
        "m",
        provider,
        ToolRegistry::new(),
    );
    let (older, _) = spawn(&first.orch, request("older", true)).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let (newer, _) = spawn(&first.orch, request("newer", true)).await;
    let list = act(&rebuilt.orch, json!({"action": "list"})).await.unwrap();
    assert_eq!(listed_ids(&list), [older, newer]);
    gate.open();
    gate.open();
    completion(&mut first).await;
    completion(&mut first).await;
}

#[tokio::test]
async fn steer_stop_and_continue_refuse_unknown_foreign_and_incomplete_requests() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => held.hold(Message::assistant("mine")),
        _ => text("done"),
    });
    let mut mine = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let other = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let (id, _) = spawn(&mine.orch, request("task", true)).await;
    gate.reached().await;

    for unknown in ["subagent-unknown", id.as_str()] {
        assert_eq!(
            act(
                &other.orch,
                json!({"action": "steer", "subagent_id": unknown, "message": "m"})
            )
            .await,
            Err(no_live_text(unknown))
        );
        assert_eq!(
            act(
                &other.orch,
                json!({"action": "stop", "subagent_id": unknown})
            )
            .await,
            Err(no_live_text(unknown))
        );
        assert_eq!(
            act(
                &other.orch,
                json!({"action": "continue", "subagent_id": unknown, "message": "m"})
            )
            .await,
            Err(not_continuable_text(unknown))
        );
    }
    for action in ["steer", "stop"] {
        assert_eq!(
            act(&mine.orch, json!({"action": action, "subagent_id": "  "})).await,
            Err(format!(
                "action='{action}' requires subagent_id (from the spawn dispatch response or \
                 action='list')."
            ))
        );
    }
    assert_eq!(
        act(
            &mine.orch,
            json!({"action": "steer", "subagent_id": id, "message": " "})
        )
        .await,
        Err(
            "action='steer' requires a non-empty 'message' describing the course correction."
                .into()
        )
    );
    let continue_usage = "action='continue' requires subagent_id (a finished child of yours) \
                          and a non-empty 'message' (its next instruction).";
    for args in [
        json!({"action": "continue", "subagent_id": id}),
        json!({"action": "continue", "message": "go on"}),
    ] {
        assert_eq!(act(&mine.orch, args).await, Err(continue_usage.into()));
    }
    assert_eq!(
        act(
            &mine.orch,
            json!({"action": "continue", "subagent_id": id, "message": "go on"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' is still running: use action='steer' to send it this message."
        ))
    );

    // The other parent's requests left the child alone.
    gate.open();
    let done = completion(&mut mine).await;
    assert!(done.contains("Status: completed"));
    assert!(done.contains("Result:\nmine"));
    let (messages, _) = provider.seen(0);
    assert!(!messages
        .iter()
        .any(|m| m.content.as_deref().unwrap_or("").contains("\nm\n")));
}

#[tokio::test]
async fn steer_reaches_the_child_after_its_tool_call_as_a_user_message() {
    let orch_cell: Arc<OnceLock<Arc<SubAgentOrchestrator>>> = Arc::default();
    let steered = Arc::new(Mutex::new(None));
    let (cell, sent) = (orch_cell.clone(), steered.clone());
    let registry = probe_registry(move || {
        let orch = cell.get().expect("orchestrator set");
        let id = listed_ids(&orch.list_children()).remove(0);
        *sent.lock().unwrap() = Some(orch.steer_child(Some(&id), Some("prefer the smaller fix")));
        "probe output".to_string()
    });
    let provider = Script::new(|call| match call {
        0 => Box::pin(async { answer(probe_call("checking"), None) }),
        _ => text("fixed it"),
    });
    let fx = fixture(None, "m", provider.clone(), registry);
    assert!(orch_cell.set(fx.orch.clone()).is_ok());

    let (_, out) = spawn(&fx.orch, request("fix the bug", false)).await;
    assert_eq!(out["status"], "completed");
    assert_eq!(out["result"], "fixed it");
    assert!(out.get("missed_steer").is_none());
    let queued = parse(&steered.lock().unwrap().take().unwrap().unwrap());
    assert_eq!(queued["action"], "steer");
    assert_eq!(queued["status"], "queued");

    let (first, _) = provider.seen(0);
    assert!(!first.iter().any(|m| m
        .content
        .as_deref()
        .unwrap_or("")
        .contains("prefer the smaller fix")));
    let (second, _) = provider.seen(1);
    let tool = second
        .iter()
        .find(|m| m.role == MessageRole::Tool)
        .expect("the probe result");
    let content = tool.content.as_deref().unwrap();
    let marker = crate::steer::format_steer_marker("prefer the smaller fix");
    assert!(
        content.ends_with(&format!("probe output{marker}")),
        "{content}"
    );
    assert_eq!(
        second
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .count(),
        1
    );
}

#[tokio::test]
async fn steer_with_no_turn_boundary_left_returns_as_missed_steer() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |_| held.hold(Message::assistant("answered")));
    let mut fx = fixture(None, "m", provider, ToolRegistry::new());
    let (id, _) = spawn(&fx.orch, request("answer at once", true)).await;
    gate.reached().await;
    let queued = act(
        &fx.orch,
        json!({"action": "steer", "subagent_id": id, "message": "  cite sources  "}),
    )
    .await
    .unwrap();
    assert_eq!(parse(&queued)["subagent_id"], id.as_str());
    gate.open();
    let done = completion(&mut fx).await;
    assert!(done.contains("Status: completed"));
    assert!(done.ends_with("Steer it never received:\ncite sources"));

    assert_eq!(
        act(
            &fx.orch,
            json!({"action": "steer", "subagent_id": id, "message": "too late"})
        )
        .await,
        Err(no_live_text(&id))
    );
}

#[tokio::test]
async fn stop_returns_the_partial_result_and_frees_the_child_but_not_the_parent() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => held.hold(probe_call("partial findings")),
        _ => text("resumed answer"),
    });
    let mut fx = fixture(
        None,
        "m",
        provider.clone(),
        probe_registry(|| "probed".into()),
    );
    let (id, _) = spawn(&fx.orch, request("long survey", true)).await;
    gate.reached().await;

    assert_eq!(
        act(
            &fx.orch,
            json!({"action": "stop", "subagent_id": fx.session})
        )
        .await,
        Err(no_live_text(&fx.session))
    );
    let stop = parse(
        &act(&fx.orch, json!({"action": "stop", "subagent_id": id}))
            .await
            .unwrap(),
    );
    assert_eq!(stop["action"], "stop");
    assert_eq!(stop["subagent_id"], id.as_str());
    assert_eq!(stop["status"], "interrupt_requested");
    let list = parse(&act(&fx.orch, json!({"action": "list"})).await.unwrap());
    assert_eq!(list["subagents"][0]["status"], "stopping");
    assert_eq!(list["subagents"][0]["accepting_steer"], false);
    assert_eq!(
        act(
            &fx.orch,
            json!({"action": "steer", "subagent_id": id, "message": "keep going"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' is no longer accepting steering (finishing or already finished). \
             Its result arrives as a normal completion message; once it has, \
             action='continue' with this subagent_id gives it a follow-up."
        ))
    );

    gate.open();
    let done = completion(&mut fx).await;
    assert!(done.contains("Status: stopped"), "{done}");
    assert!(done.contains("Result:\npartial findings"), "{done}");
    assert!(!fx.orch.cfg.parent_interrupt.is_interrupted());
    assert_eq!(provider.call_count(), 1);
    let lineage: SubAgentLineage = serde_json::from_slice(
        &std::fs::read(fx.home.path().join("subagents").join(format!("{id}.json"))).unwrap(),
    )
    .unwrap();
    assert_eq!(lineage.status, SubAgentStatus::Stopped);
    assert_eq!(lineage.result.as_deref(), Some("partial findings"));

    // Its slot is free: it is no longer live, and it can be continued.
    assert_eq!(
        parse(&act(&fx.orch, json!({"action": "list"})).await.unwrap())["count"],
        0
    );
    assert_eq!(
        act(&fx.orch, json!({"action": "stop", "subagent_id": id})).await,
        Err(no_live_text(&id))
    );
    let resumed = parse(
        &act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": "finish up"}),
        )
        .await
        .unwrap(),
    );
    assert_eq!(resumed["status"], "completed");
    assert_eq!(resumed["result"], "resumed answer");
}

#[tokio::test]
async fn continue_resumes_a_finished_child_on_its_own_conversation() {
    let provider = Script::new(|call| match call {
        0 => text("first answer"),
        1 => text("second answer"),
        _ => text("third answer"),
    });
    let mut fx = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let (id, first) = spawn(&fx.orch, request("draft the summary", false)).await;
    assert_eq!(first["result"], "first answer");

    let out = parse(
        &act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": " add the totals "}),
        )
        .await
        .unwrap(),
    );
    assert_eq!(out["sub_agent_id"], id.as_str());
    assert_eq!(out["status"], "completed");
    assert_eq!(out["task"], "add the totals");
    assert_eq!(out["result"], "second answer");
    let (messages, _) = provider.seen(1);
    assert_eq!(messages[0].role, MessageRole::System);
    let conversation: Vec<_> = messages
        .iter()
        .filter(|m| m.role != MessageRole::System)
        .map(|m| (m.role.clone(), m.content.clone().unwrap_or_default()))
        .collect();
    assert_eq!(
        conversation,
        [
            (MessageRole::User, "draft the summary".to_string()),
            (MessageRole::Assistant, "first answer".to_string()),
            (MessageRole::User, "add the totals".to_string()),
        ]
    );

    let dispatched = parse(
        &act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": "now the chart", "background": true}),
        )
        .await
        .unwrap(),
    );
    assert_eq!(dispatched["status"], "dispatched");
    assert_eq!(dispatched["sub_agent_id"], id.as_str());
    let done = completion(&mut fx).await;
    assert!(done.contains("Task: now the chart"));
    assert!(done.contains("Result:\nthird answer"));
}

#[tokio::test]
async fn a_child_with_no_conversation_cannot_be_continued() {
    let provider = Script::new(|_| {
        Box::pin(std::future::pending::<Result<LlmResponse, AgentError>>()) as Reply
    });
    let fx = timed_fixture(
        None,
        "m",
        provider,
        ToolRegistry::new(),
        Duration::from_millis(50),
    );
    let (id, out) = spawn(&fx.orch, request("doomed", false)).await;
    assert_eq!(out["status"], "timeout");
    assert_eq!(
        act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": "retry"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' has no saved transcript to continue from. Spawn a new task instead."
        ))
    );

    // A run abandoned before it finished keeps nothing either.
    let abandoned_id = format!("{}-abandoned", fx.session);
    let abandoned = LiveRun::spawn(&fx.orch, &request("abandoned", false), &abandoned_id);
    abandoned.interrupt.steer("never read");
    assert!(!abandoned.stop_requested());
    drop(abandoned);
    assert!(listed_ids(&fx.orch.list_children()).is_empty());
    assert!(act(
        &fx.orch,
        json!({"action": "continue", "subagent_id": abandoned_id, "message": "go"})
    )
    .await
    .unwrap_err()
    .contains("has no saved transcript"));
}

#[tokio::test]
async fn continue_keeps_only_the_tools_the_parent_still_offers() {
    let provider = Script::new(|_| text("done"));
    let fx = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let schema = |name: &str| ToolSchema::new(name, name, JsonSchema::new("object"));
    let mut req = request("read and write", false);
    req.inherited_tool_schemas = vec![schema("read_file"), schema("write_file")];
    let (id, _) = spawn(&fx.orch, req).await;
    assert_eq!(provider.seen(0).1, ["read_file", "write_file"]);

    let now = [schema("read_file"), schema("web_search")];
    act_in(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": "again"}),
        turn(&now),
    )
    .await
    .unwrap();
    assert_eq!(provider.seen(1).1, ["read_file"]);
    // Narrowed for good: a parent offering more later does not widen it.
    let wider = [schema("read_file"), schema("write_file")];
    act_in(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": "once more"}),
        turn(&wider),
    )
    .await
    .unwrap();
    assert_eq!(provider.seen(2).1, ["read_file"]);
}

#[tokio::test]
async fn continue_counts_earlier_spend_and_refuses_once_the_cap_is_reached() {
    let provider = Script::new(|call| match call {
        0 => Box::pin(async { answer(Message::assistant("first"), Some(0.6)) }) as Reply,
        _ => Box::pin(async { answer(probe_call("costly"), Some(0.6)) }),
    });
    let fx = fixture(
        None,
        "m",
        provider.clone(),
        probe_registry(|| "probed".into()),
    );
    let mut req = request("priced", false);
    req.parent_budget_remaining_usd = Some(1.0);
    let (id, _) = spawn(&fx.orch, req).await;

    // The earlier 0.6 counts: the next call's 0.6 reaches the 1.0 cap.
    act(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": "more"}),
    )
    .await
    .unwrap();
    assert_eq!(provider.call_count(), 2);

    assert_eq!(
        act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": "even more"})
        )
        .await,
        Err(format!(
            "Could not continue subagent '{id}': subagent budget exhausted: subagent spend \
             budget reached ($1.2000/$1.0000)"
        ))
    );
    assert_eq!(provider.call_count(), 2);
}

fn retained_with(spend_usd: f64, cap: Option<f64>, depth: u32) -> Retained {
    Retained {
        config: AgentConfig {
            model: "m".into(),
            max_cost_usd: cap,
            ..AgentConfig::default()
        },
        budget: SubAgentExecutionBudget {
            max_spend_usd: cap,
            max_depth: 4,
            ..SubAgentExecutionBudget::default()
        },
        usage: SubAgentBudgetUsage {
            spend_usd,
            depth,
            ..SubAgentBudgetUsage::default()
        },
        ..Retained::default()
    }
}

#[test]
fn narrowing_never_widens_spend_or_depth() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let parent = |remaining: Option<f64>, max_depth: u32| ParentTurn {
        tool_schemas: &[],
        max_depth,
        budget_remaining_usd: remaining,
    };
    let narrow = |retained: &Retained, turn: ParentTurn<'_>| {
        fx.orch
            .narrow_for_continue("subagent-n", retained, &turn)
            .map(|n| {
                (
                    n.budget.max_spend_usd,
                    n.config.max_cost_usd,
                    n.budget.max_depth,
                )
            })
    };
    let own_cap = retained_with(0.4, Some(1.0), 1);
    assert_eq!(
        narrow(&own_cap, parent(None, 4)),
        Ok((Some(1.0), Some(1.0), 4))
    );
    assert_eq!(
        narrow(&own_cap, parent(Some(0.1), 2)),
        Ok((Some(0.5), Some(0.5), 2))
    );
    assert_eq!(
        narrow(&own_cap, parent(Some(9.0), 9)),
        Ok((Some(1.0), Some(1.0), 4))
    );
    let uncapped = retained_with(0.4, None, 1);
    assert_eq!(narrow(&uncapped, parent(None, 0)), Ok((None, None, 1)));
    assert_eq!(
        narrow(&uncapped, parent(Some(f64::NAN), 4)),
        Err(
            "Could not continue subagent 'subagent-n': subagent budget exhausted: subagent \
             spend budget reached ($0.4000/$0.4000)"
                .into()
        )
    );
    assert_eq!(
        narrow(&retained_with(0.0, None, 3), parent(None, 2)),
        Err(
            "Could not continue subagent 'subagent-n': subagent budget exhausted: subagent \
             depth limit reached (3/2)"
                .into()
        )
    );
    assert_eq!(
        narrow(&retained_with(f64::NAN, None, 1), parent(None, 4)),
        Err(
            "Could not continue subagent 'subagent-n': invalid subagent budget: observed \
             spend_usd must be finite and >= 0.0"
                .into()
        )
    );
    assert_eq!(
        narrow(&retained_with(0.0, Some(-1.0), 1), parent(None, 4)),
        Err(
            "Could not continue subagent 'subagent-n': invalid subagent budget: \
             max_spend_usd must be finite and >= 0.0"
                .into()
        )
    );
}

#[tokio::test]
async fn continue_refuses_a_child_whose_model_route_the_session_dropped() {
    let provider = Script::new(|_| text("done"));
    let before = fixture(None, "alpha", provider.clone(), ToolRegistry::new());
    let (id, _) = spawn(&before.orch, request("task", false)).await;
    let switched = fixture(
        Some(&before.session.clone()),
        "beta",
        provider.clone(),
        ToolRegistry::new(),
    );
    assert_eq!(
        act(
            &switched.orch,
            json!({"action": "continue", "subagent_id": id, "message": "go"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' ran on a model route this session no longer uses. Spawn a new \
             task instead."
        ))
    );
    // A refused continue leaves the child continuable where its route still is.
    let same = fixture(
        Some(&before.session.clone()),
        "alpha",
        provider,
        ToolRegistry::new(),
    );
    assert!(act(
        &same.orch,
        json!({"action": "continue", "subagent_id": id, "message": "go"})
    )
    .await
    .is_ok());
}

#[test]
fn an_orchestrator_without_a_session_owns_only_its_own_children() {
    let unnamed = |session: Option<&str>| {
        SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
            parent_config: AgentConfig::default(),
            tool_registry: Arc::new(ToolRegistry::new()),
            llm_provider: Script::new(|_| text("done")),
            parent_credential_pool: None,
            parent_interrupt: InterruptController::new(),
            hermes_home: std::env::temp_dir(),
            parent_session_id: session.map(str::to_string),
            timeout: HANG,
            background_delegation_callback: None,
            code_index: None,
        })
        .owner
    };
    let (first, second) = (unnamed(None), unnamed(Some("  ")));
    assert!(first.starts_with("orchestrator-"));
    assert_ne!(first, second);
    assert_eq!(unnamed(Some(" s1 ")), "s1");
}

#[test]
fn each_parent_keeps_its_newest_finished_children() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let other = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let finish = |orch: &Arc<SubAgentOrchestrator>, id: &str| {
        let mut run = LiveRun::spawn(orch, &request("t", false), id);
        assert_eq!(run.finish(&Ok(AgentResult::default())), None);
    };
    let other_id = format!("{}-kept", other.session);
    finish(&other.orch, &other_id);
    let ids: Vec<String> = (0..=FINISHED_KEPT_PER_OWNER)
        .map(|n| format!("{}-{n}", fx.session))
        .collect();
    for id in &ids {
        finish(&fx.orch, id);
    }
    let children = children();
    let owned = children
        .values()
        .filter(|child| child.owner == fx.orch.owner)
        .count();
    assert_eq!(owned, FINISHED_KEPT_PER_OWNER);
    assert!(!children.contains_key(&ids[0]));
    assert!(children.contains_key(&ids[1]));
    assert!(children.contains_key(&other_id));
}

#[test]
fn a_run_counts_its_own_spend_once() {
    let run = |session: Option<f64>, estimated: Option<f64>| {
        run_spend_usd(&AgentResult {
            session_cost_usd: session,
            usage: Some(UsageStats {
                estimated_cost: estimated,
                ..UsageStats::default()
            }),
            ..AgentResult::default()
        })
    };
    assert_eq!(run(Some(0.25), Some(9.0)), 0.25);
    assert_eq!(run(None, Some(0.5)), 0.5);
    assert_eq!(run(None, None), 0.0);
    assert_eq!(run(Some(f64::NAN), None), 0.0);
    assert_eq!(run(Some(-1.0), None), 0.0);
    assert_eq!(run_spend_usd(&AgentResult::default()), 0.0);
}

#[test]
fn a_finished_run_keeps_its_conversation_turns_and_tokens() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let id = format!("{}-tally", fx.session);
    let mut run = LiveRun::spawn(&fx.orch, &request("tally", false), &id);
    run.retained.usage.iterations_completed = 2;
    run.retained.usage.total_tokens = 10;
    run.finish(&Ok(AgentResult {
        messages: vec![
            Message::system("prompt"),
            Message::user("tally"),
            Message::assistant("42"),
        ],
        total_turns: 3,
        usage: Some(UsageStats {
            total_tokens: 5,
            estimated_cost: Some(0.5),
            ..UsageStats::default()
        }),
        ..AgentResult::default()
    }));
    let children = children();
    let Some(State::Finished {
        retained: Some(retained),
        ..
    }) = children.get(&id).map(|child| &child.state)
    else {
        panic!("a retained child");
    };
    let roles: Vec<_> = retained.messages.iter().map(|m| m.role.clone()).collect();
    assert_eq!(roles, [MessageRole::User, MessageRole::Assistant]);
    assert_eq!(retained.usage.iterations_completed, 5);
    assert_eq!(retained.usage.total_tokens, 15);
    assert_eq!(retained.usage.spend_usd, 0.5);
    assert_eq!(retained.usage.depth, 1);
    assert_eq!(retained.budget.max_depth, 4);
    assert_eq!(retained.budget.max_wall_clock_secs, HANG.as_secs());
    assert_eq!(retained.budget.max_concurrency, 3);
}

#[test]
fn a_finished_run_without_usage_keeps_its_token_count() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let id = format!("{}-plain", fx.session);
    let mut run = LiveRun::spawn(&fx.orch, &request("plain", false), &id);
    run.finish(&Ok(AgentResult::default()));
    let children = children();
    let Some(State::Finished {
        retained: Some(retained),
        ..
    }) = children.get(&id).map(|child| &child.state)
    else {
        panic!("a retained child");
    };
    assert_eq!(retained.usage.total_tokens, 0);
}

#[test]
fn a_spawn_budget_has_a_floor_of_one_for_time_concurrency_and_depth() {
    let home = tempfile::tempdir().unwrap();
    let orch = SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: AgentConfig {
            max_concurrent_delegates: 0,
            ..AgentConfig::default()
        },
        tool_registry: Arc::new(ToolRegistry::new()),
        llm_provider: Script::new(|_| text("done")),
        parent_credential_pool: None,
        parent_interrupt: InterruptController::new(),
        hermes_home: home.path().to_path_buf(),
        parent_session_id: Some(format!("live-{}", uuid::Uuid::new_v4())),
        timeout: Duration::from_millis(50),
        background_delegation_callback: None,
        code_index: None,
    });
    let mut req = request("floors", false);
    req.max_depth = 0;
    req.toolset = Some("core".into());
    req.inherited_tool_schemas = vec![ToolSchema::new("t", "t", JsonSchema::new("object"))];
    let run = LiveRun::spawn(&orch, &req, &format!("{}-floors", orch.owner));
    let budget = &run.retained.budget;
    assert_eq!(budget.max_wall_clock_secs, 1);
    assert_eq!(budget.max_concurrency, 1);
    assert_eq!(budget.max_depth, 1);
    assert!(run.retained.inherited_tools.is_none());
    assert_eq!(run.retained.toolset.as_deref(), Some("core"));
}

#[test]
fn the_background_notice_names_a_missed_steer_only_when_there_is_one() {
    let plain = format_background_delegation_notification(r#"{"status":"completed"}"#);
    assert!(!plain.contains("Steer it never received"));
    let missed = format_background_delegation_notification(
        r#"{"status":"completed","missed_steer":"cite sources"}"#,
    );
    assert!(missed.ends_with("\n\nSteer it never received:\ncite sources"));
}

fn delegate_schema() -> ToolSchema {
    let mut props = JsonSchema::new("object").properties.unwrap_or_default();
    props.insert("task".to_string(), json!({"type": "string"}));
    props.insert("background".to_string(), json!({"type": "boolean"}));
    ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::object(props, vec!["task".into()]),
    )
}

#[test]
fn live_control_parameters_are_offered_only_with_an_orchestrator() {
    let base = vec![
        ToolSchema::new("read_file", "Read", JsonSchema::new("object")),
        delegate_schema(),
    ];

    let mut live = base.clone();
    fit_delegate_schema(&mut live, true);
    let params = &live[1].parameters;
    let names: Vec<_> = params
        .properties
        .as_ref()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        names,
        ["task", "background", "action", "subagent_id", "message"]
    );
    assert_eq!(params.required, None);
    let action = &params.properties.as_ref().unwrap()["action"];
    assert_eq!(
        action["enum"],
        json!(["spawn", "list", "steer", "stop", "continue"])
    );
    assert_eq!(action["default"], "spawn");
    assert_eq!(live[0], base[0]);

    // Offering twice changes nothing; removing restores the registered schema.
    let mut again = live.clone();
    fit_delegate_schema(&mut again, true);
    assert_eq!(again, live);
    fit_delegate_schema(&mut live, false);
    assert_eq!(live, base);
    let mut untouched = base.clone();
    fit_delegate_schema(&mut untouched, false);
    assert_eq!(untouched, base);

    // A schema without `task` keeps its own `required` when stripped.
    let mut bare = vec![ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::object(
            JsonSchema::new("object").properties.unwrap_or_default(),
            vec![],
        ),
    )];
    fit_delegate_schema(&mut bare, true);
    fit_delegate_schema(&mut bare, false);
    assert!(bare[0].parameters.properties.as_ref().unwrap().is_empty());
    assert_eq!(bare[0].parameters.required, None);

    // No delegate_task, or one with no properties: nothing to fit.
    let mut others = vec![base[0].clone()];
    fit_delegate_schema(&mut others, true);
    assert_eq!(others, vec![base[0].clone()]);
    let mut opaque = vec![ToolSchema::new(
        DELEGATE_TASK,
        "Delegate",
        JsonSchema::new("object"),
    )];
    let before = opaque.clone();
    fit_delegate_schema(&mut opaque, true);
    assert_eq!(opaque, before);
}
