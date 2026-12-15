use super::*;

#[tokio::test]
async fn continue_resumes_a_finished_child_on_its_own_conversation() {
    let provider = Script::new(|call| match call {
        0 => text("first answer"),
        _ => text("second answer"),
    });
    let fx = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let mut req = request("draft the summary", false);
    req.model = Some("child-model".into());
    let (id, first) = spawn(&fx.orch, req).await;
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
    assert_eq!(
        conversation(&messages),
        [
            (MessageRole::User, "draft the summary".to_string()),
            (MessageRole::Assistant, "first answer".to_string()),
            (MessageRole::User, "add the totals".to_string()),
        ]
    );
}

#[tokio::test]
async fn a_second_continue_runs_in_the_background_on_the_whole_conversation() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => text("first answer"),
        1 => text("second answer"),
        _ => held.hold(Message::assistant("third answer")),
    });
    let mut fx = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let (id, _) = spawn(&fx.orch, request("draft the summary", false)).await;
    let follow_up = |message: &str, background: bool| json!({"action": "continue", "subagent_id": id, "message": message, "background": background});
    act(&fx.orch, follow_up("add the totals", false))
        .await
        .unwrap();
    let dispatched = parse(
        &act(&fx.orch, follow_up("now the chart", true))
            .await
            .unwrap(),
    );
    assert_eq!(dispatched["status"], "dispatched");
    assert_eq!(dispatched["sub_agent_id"], id.as_str());

    gate.reached().await;
    let list = parse(&act(&fx.orch, json!({"action": "list"})).await.unwrap());
    let entry = &list["subagents"][0];
    assert_eq!(entry["subagent_id"], id.as_str());
    assert_eq!(entry["goal"], "now the chart");
    assert_eq!(entry["background"], true);
    assert_eq!(entry["status"], "running");
    gate.open();
    let done = completion(&mut fx).await;
    assert!(done.contains("Task: now the chart"));
    assert!(done.contains("Result:\nthird answer"));
    assert_eq!(
        conversation(&provider.seen(2).0),
        [
            (MessageRole::User, "draft the summary".to_string()),
            (MessageRole::Assistant, "first answer".to_string()),
            (MessageRole::User, "add the totals".to_string()),
            (MessageRole::Assistant, "second answer".to_string()),
            (MessageRole::User, "now the chart".to_string()),
        ]
    );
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

/// `retained` narrowed for a parent turn with `remaining` budget and
/// `max_depth`: its spend cap, the cap its configuration carries, and its
/// depth limit.
fn narrow(
    retained: &Retained,
    remaining: Option<f64>,
    max_depth: u32,
) -> Result<(Option<f64>, Option<f64>, u32), String> {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let turn = ParentTurn {
        tool_schemas: &[],
        max_depth,
        budget_remaining_usd: remaining,
    };
    fx.orch
        .narrow_for_continue("subagent-n", retained, &turn)
        .map(|n| {
            (
                n.budget.max_spend_usd,
                n.config.max_cost_usd,
                n.budget.max_depth,
            )
        })
}

#[test]
fn narrowing_never_widens_spend_or_depth() {
    let own_cap = retained_with(0.4, Some(1.0), 1);
    assert_eq!(narrow(&own_cap, None, 4), Ok((Some(1.0), Some(1.0), 4)));
    assert_eq!(
        narrow(&own_cap, Some(0.1), 2),
        Ok((Some(0.5), Some(0.5), 2))
    );
    assert_eq!(
        narrow(&own_cap, Some(9.0), 9),
        Ok((Some(1.0), Some(1.0), 4))
    );
    let uncapped = retained_with(0.4, None, 1);
    assert_eq!(narrow(&uncapped, None, 0), Ok((None, None, 1)));
}

#[test]
fn narrowing_refuses_an_exhausted_or_invalid_budget() {
    let refused = |reason: &str| {
        Err(format!(
            "Could not continue subagent 'subagent-n': {reason}"
        ))
    };
    assert_eq!(
        narrow(&retained_with(0.4, None, 1), Some(f64::NAN), 4),
        refused("subagent budget exhausted: subagent spend budget reached ($0.4000/$0.4000)")
    );
    assert_eq!(
        narrow(&retained_with(0.0, None, 3), None, 2),
        refused("subagent budget exhausted: subagent depth limit reached (3/2)")
    );
    assert_eq!(
        narrow(&retained_with(f64::NAN, None, 1), None, 4),
        refused("invalid subagent budget: observed spend_usd must be finite and >= 0.0")
    );
    assert_eq!(
        narrow(&retained_with(0.0, Some(-1.0), 1), None, 4),
        refused("invalid subagent budget: max_spend_usd must be finite and >= 0.0")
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

#[tokio::test]
async fn continue_narrows_a_toolset_child_to_the_tools_the_parent_offers() {
    let provider = Script::new(|_| text("done"));
    let schema = |name: &str| ToolSchema::new(name, name, JsonSchema::new("object"));
    let mut registry = probe_registry(|| "probed".into());
    registry.register("extra", schema("extra"), Arc::new(|_| Ok(String::new())));
    let fx = fixture(None, "m", provider.clone(), registry);
    let mut req = request("browse", false);
    req.toolset = Some("web".into());
    let (id, _) = spawn(&fx.orch, req).await;
    let mut spawned_with = provider.seen(0).1;
    spawned_with.sort();
    assert_eq!(spawned_with, ["extra", "probe"]);

    // "browse" makes the first run retry for web evidence and then summarise,
    // so the continued run's first call comes after several.
    let continued = provider.call_count();
    let now = [schema("probe"), schema("web_search")];
    act_in(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": "again"}),
        turn(&now),
    )
    .await
    .unwrap();
    assert_eq!(provider.seen(continued).1, ["probe", "web_search"]);
}

/// The model's delegate_task call, at even calls; its final answer at odd.
fn delegating(call: usize) -> Reply {
    if call % 2 == 1 {
        return text("done");
    }
    let message = Message::assistant_with_tool_calls(
        Some("delegating".into()),
        vec![ToolCall {
            id: "delegate-1".into(),
            function: FunctionCall {
                name: DELEGATE_TASK.into(),
                arguments: r#"{"task":"deeper"}"#.into(),
            },
            extra_content: None,
        }],
    );
    Box::pin(async move { answer(message, None) })
}

/// A parent whose children may delegate to `max_delegate_depth`, with a
/// `delegate_task` that reports it ran.
fn depth_fixture(
    session: Option<&str>,
    max_delegate_depth: u32,
    provider: Arc<dyn LlmProvider>,
) -> Fixture {
    let mut registry = ToolRegistry::new();
    registry.register(
        DELEGATE_TASK,
        delegate_tool(),
        Arc::new(|_| Ok("grandchild ran".to_string())),
    );
    let config = AgentConfig {
        max_turns: 2,
        model: "m".into(),
        max_delegate_depth,
        ..AgentConfig::default()
    };
    configured_fixture(session, config, provider, registry, HANG)
}

fn delegate_tool() -> ToolSchema {
    ToolSchema::new(DELEGATE_TASK, "Delegate", JsonSchema::new("object"))
}

#[test]
fn a_continued_child_enforces_a_depth_the_parent_lowered() {
    // Holds the lock tests take to set HERMES_MAX_DELEGATE_DEPTH.
    let _env = crate::agent_loop::tests::env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let provider = Script::new(delegating);
    let offered = [delegate_tool()];
    let spawned = depth_fixture(None, 4, provider.clone());
    let lowered = depth_fixture(Some(&spawned.session.clone()), 1, provider.clone());
    runtime.block_on(async {
        let (id, _) = spawn(&spawned.orch, request("plan", false)).await;
        let go = json!({"action": "continue", "subagent_id": id, "message": "delegate"});
        // The session's configuration lowered since the spawn.
        act_in(&lowered.orch, go.clone(), turn(&offered))
            .await
            .unwrap();
        // This parent turn's depth lowered, on the spawn's configuration.
        let narrowed = ParentTurn {
            max_depth: 1,
            ..turn(&offered)
        };
        act_in(&spawned.orch, go, narrowed).await.unwrap();
    });
    let last_tool_output = |call: usize| {
        let (messages, _) = provider.seen(call);
        let tool = messages.iter().rev().find(|m| m.role == MessageRole::Tool);
        tool.and_then(|m| m.content.clone()).unwrap()
    };
    assert!(last_tool_output(1).contains("grandchild ran"));
    for call in [3, 5] {
        let output = last_tool_output(call);
        assert!(
            output.contains("Delegation depth limit reached (1/1)."),
            "{output}"
        );
    }
}
