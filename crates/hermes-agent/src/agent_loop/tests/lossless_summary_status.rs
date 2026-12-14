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
    "Could not archive turns for lossless context; compaction aborted and original messages were preserved.";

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
            let msgs_before = ctx.get_messages().to_vec();
            agent.compress_with_status(&mut ctx, "Compacting.", true, before);
            if fails {
                assert_eq!(ctx.compressed_transcripts().len(), 0);
                assert_eq!(ctx.get_messages(), msgs_before.as_slice());
            } else {
                assert_eq!(ctx.compressed_transcripts().len(), k + 1);
            }
            assert_eq!(
                count_lines(&lines, NOT_ARCHIVED),
                if fails { k + 1 } else { 0 },
                "fails {fails}, compaction {k}"
            );
        }
        assert!(!ctx.take_lossless_unarchived());
    }
}
