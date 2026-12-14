use super::*;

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
        .map(|m| (m.role, m.content.clone().unwrap_or_default()))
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
