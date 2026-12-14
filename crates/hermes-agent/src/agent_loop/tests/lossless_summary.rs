/// How a context summary request's policy shows its nonce.
const SUMMARY_NONCE_MARK: &str = "<context-summary nonce=\"";

/// One request a [`SummaryScript`] saw.
#[derive(Clone, Debug)]
struct ScriptedRequest {
    messages: Vec<Message>,
    tools: usize,
    max_tokens: Option<u32>,
}

impl ScriptedRequest {
    /// The nonce of a context summary request; `None` for any other request.
    fn nonce(&self) -> Option<String> {
        let policy = self.messages.first()?.content.as_deref()?;
        let rest = policy.split_once(SUMMARY_NONCE_MARK)?.1;
        Some(rest.split_once('"')?.0.to_string())
    }
}

/// Answers a context summary request with what `summarise` makes of its
/// nonce, and any other request with "done", plain or streamed; with `tool`
/// set, the first other request calls that tool instead. Records each request.
struct SummaryScript {
    summarise: fn(&str) -> Result<String, AgentError>,
    tool: Option<&'static str>,
    seen: Mutex<Vec<ScriptedRequest>>,
}

impl SummaryScript {
    fn new(
        summarise: fn(&str) -> Result<String, AgentError>,
        tool: Option<&'static str>,
    ) -> Arc<Self> {
        Arc::new(Self {
            summarise,
            tool,
            seen: Mutex::new(Vec::new()),
        })
    }

    /// Record a request. Returns its nonce, and the tool it should call.
    fn record(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
    ) -> (Option<String>, Option<&'static str>) {
        let request = ScriptedRequest {
            messages: messages.to_vec(),
            tools: tools.len(),
            max_tokens,
        };
        let nonce = request.nonce();
        let mut seen = self.seen.lock().expect("seen lock");
        seen.push(request);
        let turns = seen.iter().filter(|r| r.nonce().is_none()).count();
        let tool = self.tool.filter(|_| nonce.is_none() && turns == 1);
        (nonce, tool)
    }

    /// The summary requests, or with `summary` false the others.
    fn requests(&self, summary: bool) -> Vec<ScriptedRequest> {
        self.seen
            .lock()
            .expect("seen lock")
            .iter()
            .filter(|r| r.nonce().is_some() == summary)
            .cloned()
            .collect()
    }
}

fn scripted_tool_call(tool: &str) -> ToolCall {
    ToolCall {
        id: "scripted-1".into(),
        function: hermes_core::FunctionCall {
            name: tool.into(),
            arguments: "{}".into(),
        },
        extra_content: None,
    }
}

#[async_trait::async_trait]
impl LlmProvider for SummaryScript {
    async fn chat_completion(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let (nonce, tool) = self.record(messages, tools, max_tokens);
        let (message, finish) = match (nonce, tool) {
            (Some(nonce), _) => (Message::assistant((self.summarise)(&nonce)?), "stop"),
            (None, Some(tool)) => (
                Message::assistant_with_tool_calls(None, vec![scripted_tool_call(tool)]),
                "tool_calls",
            ),
            (None, None) => (Message::assistant("done"), "stop"),
        };
        Ok(hermes_core::LlmResponse {
            message,
            usage: None,
            model: "dummy".into(),
            finish_reason: Some(finish.into()),
        })
    }

    fn chat_completion_stream(
        &self,
        messages: &[Message],
        tools: &[ToolSchema],
        max_tokens: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        let (_, tool) = self.record(messages, tools, max_tokens);
        let (delta, finish) = match tool {
            Some(tool) => (
                hermes_core::StreamDelta {
                    content: None,
                    tool_calls: Some(vec![hermes_core::ToolCallDelta {
                        index: 0,
                        id: Some("scripted-1".into()),
                        function: Some(hermes_core::FunctionCallDelta {
                            name: Some(tool.into()),
                            arguments: Some("{}".into()),
                        }),
                    }]),
                    extra: None,
                },
                "tool_calls",
            ),
            None => (
                hermes_core::StreamDelta {
                    content: Some("done".into()),
                    tool_calls: None,
                    extra: None,
                },
                "stop",
            ),
        };
        let chunks = vec![
            Ok(StreamChunk {
                delta: Some(delta),
                finish_reason: None,
                usage: None,
            }),
            Ok(StreamChunk {
                delta: None,
                finish_reason: Some(finish.into()),
                usage: None,
            }),
        ];
        futures::stream::iter(chunks).boxed()
    }
}

/// Never answers a context summary request; answers any other with "done".
/// Records the others.
#[derive(Default)]
struct SilentSummariser {
    seen: Mutex<Vec<Vec<Message>>>,
}

#[async_trait::async_trait]
impl LlmProvider for SilentSummariser {
    async fn chat_completion(
        &self,
        messages: &[Message],
        _tools: &[ToolSchema],
        _: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> Result<hermes_core::LlmResponse, AgentError> {
        let request = ScriptedRequest {
            messages: messages.to_vec(),
            tools: 0,
            max_tokens: None,
        };
        if request.nonce().is_some() {
            return std::future::pending::<Result<hermes_core::LlmResponse, AgentError>>().await;
        }
        self.seen.lock().expect("seen lock").push(request.messages);
        Ok(hermes_core::LlmResponse {
            message: Message::assistant("done"),
            usage: None,
            model: "dummy".into(),
            finish_reason: Some("stop".into()),
        })
    }

    fn chat_completion_stream(
        &self,
        _messages: &[Message],
        _tools: &[ToolSchema],
        _: Option<u32>,
        _temperature: Option<f64>,
        _model: Option<&str>,
        _extra_body: Option<&serde_json::Value>,
    ) -> BoxStream<'static, Result<StreamChunk, AgentError>> {
        futures::stream::empty().boxed()
    }
}

fn summary_envelope(nonce: &str, body: &str) -> String {
    format!("<context-summary nonce=\"{nonce}\">\n{body}\n</context-summary>")
}

fn good_summary(nonce: &str) -> Result<String, AgentError> {
    Ok(summary_envelope(nonce, "Model summary."))
}

fn summary_config(session_id: &str, lossless: bool) -> AgentConfig {
    AgentConfig {
        skip_memory: true,
        skip_context_files: true,
        session_id: Some(session_id.to_string()),
        lossless_context: lossless,
        ..AgentConfig::default()
    }
}

fn summary_agent(
    mut config: AgentConfig,
    registry: ToolRegistry,
    provider: Arc<dyn LlmProvider>,
) -> (AgentLoop, tempfile::TempDir) {
    let home = isolate_route_learning_home(&mut config);
    (AgentLoop::new(config, Arc::new(registry), provider), home)
}

/// A history after one lossless compaction of `session_id` under `home`,
/// its summary not yet rewritten.
fn compacted_context(session_id: &str, home: &tempfile::TempDir) -> ContextManager {
    let mut ctx =
        ContextManager::with_compressor(1_000_000, crate::context::ContextCompressor::new(2));
    ctx.set_lossless_context(session_id, home.path().join(tool_result_prune::PRUNED_SUBDIR));
    ctx.add_message(Message::system("System prompt"));
    for i in 0..4 {
        ctx.add_message(Message::user(format!("question {i}")));
        ctx.add_message(Message::assistant(format!("answer {i}")));
    }
    ctx.compress_now();
    ctx
}

/// The text of the lossless summary in `messages`.
fn lossless_summary_text(messages: &[Message]) -> String {
    messages
        .iter()
        .filter_map(|m| m.content.clone())
        .find(|c| c.starts_with(LOSSLESS_HEADER_START))
        .expect("a lossless summary")
}

fn run_in_loop(agent: &AgentLoop, history: Vec<Message>, stream: bool) -> AgentResult {
    let result = if stream {
        block_on(agent.run_stream(history, None, Some(Box::new(|_| {}))))
    } else {
        block_on(agent.run(history, None))
    };
    result.expect("run")
}

#[test]
fn a_model_summary_replaces_the_heuristic_text_under_the_same_header() {
    let provider = SummaryScript::new(good_summary, None);
    let (agent, home) = summary_agent(
        summary_config("summary-good", true),
        ToolRegistry::new(),
        provider.clone(),
    );
    let mut ctx = compacted_context("summary-good", &home);
    let heuristic = lossless_summary_text(ctx.get_messages());
    block_on(agent.finish_lossless_compaction(&mut ctx));

    let header = heuristic.lines().next().expect("a header line");
    assert_eq!(
        lossless_summary_text(ctx.get_messages()),
        format!("{header}\n> Model summary.")
    );
    let asked = provider.requests(true);
    assert_eq!(asked.len(), 1);
    assert!(provider.requests(false).is_empty());
    assert_eq!(asked[0].tools, 0, "the summariser is offered no tool");
    assert_eq!(asked[0].max_tokens, Some(2_048));
    assert_eq!(asked[0].messages.len(), 2);
    let nonce = asked[0].nonce().expect("a nonce");
    let block = asked[0].messages[1].content.clone().expect("a transcript");
    assert!(block.starts_with(&format!("<untrusted-transcript-{nonce}>\n")));
    assert!(block.ends_with(&format!("\n</untrusted-transcript-{nonce}>")));
    assert!(block.contains("[user]\nquestion 0"));

    // The pending compaction is spent: nothing more is asked.
    block_on(agent.finish_lossless_compaction(&mut ctx));
    assert_eq!(provider.seen.lock().expect("seen lock").len(), 1);
}

#[test]
fn a_failed_summary_keeps_the_heuristic_summary_byte_for_byte() {
    let failures: [(&str, fn(&str) -> Result<String, AgentError>); 7] = [
        ("error", |_| Err(AgentError::LlmApi("provider down".into()))),
        ("empty", |_| Ok(String::new())),
        ("blank", |_| Ok(" \n\t ".into())),
        ("no-envelope", |_| Ok("A plain summary.".into())),
        ("wrong-nonce", |_| Ok(summary_envelope(&"0".repeat(32), "Model summary."))),
        ("blank-body", |nonce| Ok(summary_envelope(nonce, " \n "))),
        ("text-outside", |nonce| {
            Ok(format!("Here it is.\n{}", summary_envelope(nonce, "Model summary.")))
        }),
    ];
    for (case, summarise) in failures {
        let session = format!("summary-fail-{case}");
        let provider = SummaryScript::new(summarise, None);
        let (agent, home) = summary_agent(
            summary_config(&session, true),
            ToolRegistry::new(),
            provider.clone(),
        );
        let mut ctx = compacted_context(&session, &home);
        let before = ctx.get_messages().to_vec();
        block_on(agent.finish_lossless_compaction(&mut ctx));
        assert_eq!(ctx.get_messages(), before.as_slice(), "{case}");
        assert_eq!(provider.requests(true).len(), 1, "{case}: asked once, no retry");
        block_on(agent.finish_lossless_compaction(&mut ctx));
        assert_eq!(provider.requests(true).len(), 1, "{case}: nothing pending");
    }
}

#[test]
fn with_a_spend_cap_no_summary_is_asked_for_and_the_budget_is_untouched() {
    for with_root in [true, false] {
        let session = format!("summary-capped-{with_root}");
        let provider = SummaryScript::new(good_summary, None);
        let config = AgentConfig {
            max_cost_usd: Some(1.0),
            ..summary_config(&session, true)
        };
        let (agent, home) = summary_agent(config, ToolRegistry::new(), provider.clone());
        let root = tempfile::tempdir().expect("tempdir");
        let agent = if with_root {
            agent.with_session_budget_root(root.path().into())
        } else {
            agent
        };

        let mut ctx = compacted_context(&session, &home);
        let before = ctx.get_messages().to_vec();
        block_on(agent.finish_lossless_compaction(&mut ctx));
        assert_eq!(ctx.get_messages(), before.as_slice(), "root {with_root}");
        assert!(
            provider.seen.lock().expect("seen lock").is_empty(),
            "root {with_root}: no summary request"
        );
        assert_eq!(ctx.take_lossless_pending(), None, "root {with_root}: taken");

        // No request was left pending: the session's next one goes through.
        let store = crate::SessionPersistence::new(root.path());
        assert_eq!(store.session_spend_usd(&session).expect("spend"), 0.0);
        store
            .begin_budget_request(&session)
            .expect("no request left pending");
    }
}

#[tokio::test(start_paused = true)]
async fn a_summary_request_that_never_answers_is_abandoned_at_45_seconds() {
    let (agent, home) = summary_agent(
        summary_config("summary-silent", true),
        ToolRegistry::new(),
        Arc::new(SilentSummariser::default()),
    );
    let mut ctx = compacted_context("summary-silent", &home);
    let before = ctx.get_messages().to_vec();
    {
        let mut finish = std::pin::pin!(agent.finish_lossless_compaction(&mut ctx));
        assert!(
            tokio::time::timeout(Duration::from_secs(44), finish.as_mut())
                .await
                .is_err(),
            "still waiting at 44 s"
        );
        tokio::time::timeout(Duration::from_secs(1), finish.as_mut())
            .await
            .expect("abandoned at 45 s");
    }
    assert_eq!(ctx.get_messages(), before.as_slice());
}

#[tokio::test(start_paused = true)]
async fn a_run_goes_on_with_the_heuristic_summary_after_an_unanswered_summary_request() {
    let provider = Arc::new(SilentSummariser::default());
    let (agent, _home) = summary_agent(
        summary_config("summary-silent-run", true),
        ToolRegistry::new(),
        provider.clone(),
    );
    let started = tokio::time::Instant::now();
    let result = agent
        .run(lossless_history(), Some(Vec::new()))
        .await
        .expect("run");
    assert!(started.elapsed() >= Duration::from_secs(45));
    assert!(result.finished_naturally);
    let seen = provider.seen.lock().expect("seen lock");
    assert_eq!(seen.len(), 1, "the turn after the abandoned request");
    let summary = lossless_summary_text(&seen[0]);
    assert!(summary.contains("\n[Conversation summary]"), "{summary}");
}

#[test]
fn with_lossless_mode_off_a_compacting_run_asks_for_no_summary() {
    for (session, lossless, depth) in [("summary-off", false, 0), ("summary-delegate", true, 1)] {
        for stream in [false, true] {
            let provider = SummaryScript::new(good_summary, None);
            let (agent, _home) = summary_agent(
                summary_config(&format!("{session}-{stream}"), lossless),
                ToolRegistry::new(),
                provider.clone(),
            );
            let agent = agent.with_delegate_depth(depth);
            let result = run_in_loop(&agent, lossless_history(), stream);
            assert!(!result.compressed_transcripts.is_empty(), "{session}: it compacted");
            let seen = provider.seen.lock().expect("seen lock");
            assert_eq!(seen.len(), 1, "{session}, stream {stream}: the turn only");
            assert_eq!(seen[0].nonce(), None);
        }
    }
}

/// Over half the compression threshold of the default 200,000-character
/// budget but under the threshold itself.
fn cold_history() -> Vec<Message> {
    let mut messages = Vec::new();
    for i in 0..20 {
        messages.push(Message::user(format!("question {i} {}", "x".repeat(3_000))));
        messages.push(Message::assistant(format!("answer {i} {}", "y".repeat(3_000))));
    }
    messages.push(Message::user("and now?"));
    messages
}

/// Under the compression threshold until a 100,000-character tool result.
fn tool_history() -> Vec<Message> {
    vec![
        Message::user(format!("first question {}", "x".repeat(35_000))),
        Message::assistant(format!("first answer {}", "y".repeat(35_000))),
        Message::user("second question"),
        Message::assistant("second answer"),
        Message::user("next question"),
    ]
}

#[test]
fn each_compaction_path_asks_for_one_model_summary_in_both_loops() {
    for stream in [false, true] {
        for path in ["preflight", "cold", "tool"] {
            let session = format!("summary-path-{path}-{stream}");
            let provider = SummaryScript::new(good_summary, (path == "tool").then_some("bulky"));
            let mut config = summary_config(&session, true);
            config.prompt_caching.compact_when_cold = path == "cold";
            let mut registry = ToolRegistry::new();
            registry.register(
                "bulky",
                ToolSchema::new("bulky", "Test tool", hermes_core::JsonSchema::new("object")),
                Arc::new(|_args| Ok("z".repeat(170_000))),
            );
            let (agent, home) = summary_agent(config, registry, provider.clone());
            let history = match path {
                "preflight" => lossless_history(),
                "cold" => {
                    let cold = Instant::now()
                        .checked_sub(Duration::from_secs(7_200))
                        .expect("2 hours ago");
                    tool_result_prune::record_cache_touch_at(&session, cold);
                    cold_history()
                }
                _ => tool_history(),
            };
            run_in_loop(&agent, history, stream);

            let label = format!("{path}, stream {stream}");
            assert_eq!(context_archives(&home).len(), 1, "{label}: one compaction");
            assert_eq!(provider.requests(true).len(), 1, "{label}: one summary request");
            let turns = provider.requests(false);
            let last = turns.last().expect("a turn");
            assert_eq!(
                lossless_summary_text(&last.messages).lines().nth(1),
                Some("> Model summary."),
                "{label}: the next turn carries the model summary"
            );
        }
    }
}

/// `agent` with its status lines recorded.
fn with_status_lines(agent: AgentLoop) -> (AgentLoop, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = lines.clone();
    let agent = agent.with_callbacks(AgentCallbacks {
        status_callback: Some(Arc::new(move |_kind, msg| {
            sink.lock().expect("status lock").push(msg.to_string());
        })),
        ..Default::default()
    });
    (agent, lines)
}

fn count_lines(lines: &Mutex<Vec<String>>, line: &str) -> usize {
    lines
        .lock()
        .expect("status lock")
        .iter()
        .filter(|l| *l == line)
        .count()
}

const WRITING_SUMMARY: &str = "Writing a summary of the compacted turns.";

#[test]
fn the_user_is_told_once_that_a_summary_is_being_written() {
    for capped in [false, true] {
        let session = format!("summary-status-{capped}");
        let config = AgentConfig {
            max_cost_usd: capped.then_some(1.0),
            ..summary_config(&session, true)
        };
        let provider = SummaryScript::new(good_summary, None);
        let (agent, home) = summary_agent(config, ToolRegistry::new(), provider);
        let (agent, lines) = with_status_lines(agent);
        let mut ctx = compacted_context(&session, &home);
        block_on(agent.finish_lossless_compaction(&mut ctx));
        block_on(agent.finish_lossless_compaction(&mut ctx));
        assert_eq!(
            count_lines(&lines, WRITING_SUMMARY),
            usize::from(!capped),
            "capped {capped}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupt_abandons_the_summary_request_at_once() {
    let (agent, home) = summary_agent(
        summary_config("summary-interrupted", true),
        ToolRegistry::new(),
        Arc::new(SilentSummariser::default()),
    );
    let mut ctx = compacted_context("summary-interrupted", &home);
    let before = ctx.get_messages().to_vec();
    let started = tokio::time::Instant::now();
    {
        let mut finish = std::pin::pin!(agent.finish_lossless_compaction(&mut ctx));
        assert!(
            tokio::time::timeout(Duration::from_secs(10), finish.as_mut())
                .await
                .is_err(),
            "still waiting at 10 s"
        );
        agent.interrupt.interrupt(None);
        tokio::time::timeout(Duration::from_millis(1), finish.as_mut())
            .await
            .expect("abandoned at the interrupt");
    }
    assert!(started.elapsed() < Duration::from_secs(11));
    assert_eq!(ctx.get_messages(), before.as_slice());
}

const NOT_ARCHIVED: &str =
    "The compacted turns were not archived; context_recall cannot return them.";

#[test]
fn each_failed_archive_write_is_reported_once() {
    for fails in [true, false] {
        let session = format!("summary-unarchived-{fails}");
        let (agent, home) = summary_agent(
            summary_config(&session, true),
            ToolRegistry::new(),
            SummaryScript::new(good_summary, None),
        );
        let (agent, lines) = with_status_lines(agent);
        if fails {
            // A file where the `cache` folder should be: the archive folder cannot be made.
            std::fs::write(home.path().join("cache"), "not a folder").expect("a file");
        }
        let mut ctx =
            ContextManager::with_compressor(1_000_000, crate::context::ContextCompressor::new(2));
        ctx.set_lossless_context(&session, home.path().join(tool_result_prune::PRUNED_SUBDIR));
        ctx.add_message(Message::system("System prompt"));
        for k in 0..2 {
            for i in 0..4 {
                ctx.add_message(Message::user(format!("question {k}.{i}")));
                ctx.add_message(Message::assistant(format!("answer {k}.{i}")));
            }
            let before = ctx.total_chars();
            agent.compress_with_status(&mut ctx, "Compacting.", true, before);
            assert_eq!(ctx.compressed_transcripts().len(), k + 1);
            assert_eq!(
                count_lines(&lines, NOT_ARCHIVED),
                if fails { k + 1 } else { 0 },
                "fails {fails}, compaction {k}"
            );
        }
        assert!(!ctx.take_lossless_unarchived());
    }
}
