use super::super::actions::MAX_CONTROL_MESSAGE_BYTES;
use super::*;
use crate::agent_loop::AgentLoop;

fn delegate_call(id: &str, args: Value) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: FunctionCall {
            name: "delegate_task".into(),
            arguments: args.to_string(),
        },
        extra_content: None,
    }
}

/// S1: running background children count against `max_concurrent_delegates`.
#[tokio::test]
async fn cap_delegates_counts_running_background_children() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |_| held.hold(Message::assistant("done")));
    let mut fx = fixture(None, "m", provider.clone(), ToolRegistry::new());
    let cfg = AgentConfig {
        max_concurrent_delegates: 1,
        code_index_enabled: false,
        session_id: Some(fx.session.clone()),
        ..AgentConfig::default()
    };
    let parent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), provider)
        .with_sub_agent_orchestrator(fx.orch.clone());

    let (_id, _) = spawn(&fx.orch, request("blocked", true)).await;
    gate.reached().await;
    assert_eq!(fx.orch.running_children_count(), 1);

    let mut calls = vec![
        delegate_call("c1", json!({"task": "second"})),
        delegate_call("c2", json!({"action": "list"})),
    ];
    parent.cap_delegates(&mut calls);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "c2");

    gate.open();
    completion(&mut fx).await;
    assert_eq!(fx.orch.running_children_count(), 0);

    let mut next = vec![delegate_call("c3", json!({"task": "after"}))];
    parent.cap_delegates(&mut next);
    assert_eq!(next.len(), 1);
}

/// S2: a timed-out child task is aborted and awaited before returning.
#[tokio::test]
async fn timed_out_child_task_is_aborted_before_return() {
    struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }
    let (dropped_tx, dropped_rx) = tokio::sync::oneshot::channel();
    let dropped_tx = Arc::new(Mutex::new(Some(dropped_tx)));
    let provider = Script::new(move |_| {
        let guard = DropSignal(dropped_tx.lock().unwrap().take());
        Box::pin(async move {
            let _guard = guard;
            futures::future::pending::<Result<LlmResponse, AgentError>>().await
        })
    });
    let home = tempfile::tempdir().unwrap();
    let cfg = AgentConfig {
        model: "m".into(),
        code_index_enabled: false,
        ..AgentConfig::default()
    };
    let orch = Arc::new(SubAgentOrchestrator::new(SubAgentOrchestratorConfig {
        parent_config: cfg,
        tool_registry: Arc::new(ToolRegistry::new()),
        llm_provider: provider,
        parent_credential_pool: None,
        parent_interrupt: InterruptController::new(),
        hermes_home: home.path().to_path_buf(),
        parent_session_id: Some("timeout-abort-test".into()),
        timeout: Duration::from_millis(80),
        background_delegation_callback: None,
        code_index: None,
    }));
    let out = parse(&orch.execute(request("hang", false)).await);
    assert_eq!(out["status"], "timeout");
    assert!(
        dropped_rx.await.is_ok(),
        "timed-out child task was not aborted before execute returned"
    );
}

#[tokio::test]
async fn cancelled_foreground_delegation_aborts_the_child() {
    let started = Arc::new(Notify::new());
    let (lifetime, mut closed) = mpsc::unbounded_channel::<()>();
    let lifetime = Mutex::new(Some(lifetime));
    let provider_started = Arc::clone(&started);
    let provider = Script::new(move |_| {
        let lifetime = lifetime.lock().unwrap().take();
        let started = Arc::clone(&provider_started);
        Box::pin(async move {
            let _lifetime = lifetime;
            started.notify_one();
            futures::future::pending::<Result<LlmResponse, AgentError>>().await
        })
    });
    let fx = fixture(None, "m", provider, ToolRegistry::new());
    let orchestrator = Arc::clone(&fx.orch);
    let parent = tokio::spawn(async move { orchestrator.execute(request("hang", false)).await });

    tokio::time::timeout(HANG, started.notified())
        .await
        .unwrap();
    parent.abort();
    assert!(parent.await.unwrap_err().is_cancelled());
    assert_eq!(
        tokio::time::timeout(HANG, closed.recv()).await.unwrap(),
        None
    );
}

/// S3: oversized steer and continue messages are rejected without changing state.
#[tokio::test]
async fn oversized_steer_and_continue_are_rejected_without_state_change() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => held.hold(Message::assistant("first")),
        _ => text("continued"),
    });
    let mut fx = fixture(None, "m", provider, ToolRegistry::new());
    let (id, _) = spawn(&fx.orch, request("work", true)).await;
    gate.reached().await;

    let big = "x".repeat(MAX_CONTROL_MESSAGE_BYTES + 1);
    let err = act(
        &fx.orch,
        json!({"action": "steer", "subagent_id": id, "message": big}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("exceeds"), "{err}");
    assert_eq!(fx.orch.running_children_count(), 1);

    gate.open();
    completion(&mut fx).await;
    let err = act(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": big}),
    )
    .await
    .unwrap_err();
    assert!(err.contains("exceeds"), "{err}");

    let ok = act(
        &fx.orch,
        json!({"action": "continue", "subagent_id": id, "message": "small follow-up"}),
    )
    .await
    .unwrap();
    assert_eq!(parse(&ok)["status"], "completed");
}

/// G1: dropping the parent AgentLoop interrupts active background children.
#[tokio::test]
async fn dropping_parent_agent_terminates_active_background_child() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |call| match call {
        0 => held.hold(probe_call("step1")),
        _ => panic!("second LLM turn must not run after parent drop"),
    });
    let home = tempfile::tempdir().unwrap();
    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let cfg = AgentConfig {
        model: "m".into(),
        session_id: Some("parent-drop-test".into()),
        code_index_enabled: false,
        max_turns: 4,
        ..AgentConfig::default()
    };
    let callbacks = crate::agent_loop::AgentCallbacks {
        background_delegation_callback: Some(Arc::new(move |summary: &str| {
            let _ = done_tx.send(summary.to_string());
        })),
        ..Default::default()
    };
    let mut tools = ToolRegistry::new();
    tools.register(
        "probe",
        hermes_core::tool_schema("probe", "probe", JsonSchema::new("object")),
        Arc::new(|_| Ok("ok".into())),
    );
    let parent = AgentLoop::new(cfg, Arc::new(tools), provider.clone()).with_callbacks(callbacks);
    let orch = Arc::new(SubAgentOrchestrator::from_parent(
        &parent,
        home.path().to_path_buf(),
    ));

    let (_id, _) = spawn(&orch, request("bg", true)).await;
    gate.reached().await;
    assert_eq!(orch.running_children_count(), 1);
    drop(parent);
    tokio::time::sleep(Duration::from_millis(120)).await;
    gate.open();
    let summary = tokio::time::timeout(HANG, done_rx.recv())
        .await
        .expect("child did not finish after parent drop")
        .expect("completion channel closed");
    assert_eq!(provider.call_count(), 1);
    assert!(summary.contains("Status: cancelled"), "{summary}");
    assert_eq!(orch.running_children_count(), 0);
}

/// G2: three continuations accumulate exact cumulative spend without double-counting.
#[tokio::test]
async fn three_continuations_accumulate_exact_spend_without_double_counting() {
    let provider = Script::new(|call| {
        let cost = match call {
            0 => 0.10,
            1 => 0.20,
            2 => 0.30,
            _ => 0.40,
        };
        Box::pin(async move { answer(Message::assistant("ok"), Some(cost)) })
    });
    let fx = fixture(None, "m", provider, ToolRegistry::new());
    let mut req = request("initial", false);
    req.parent_budget_remaining_usd = Some(1.05);
    let out = parse(&fx.orch.execute(req).await);
    let id = out["sub_agent_id"].as_str().unwrap().to_string();

    for step in ["c1", "c2", "c3"] {
        let res = act(
            &fx.orch,
            json!({"action": "continue", "subagent_id": id, "message": step}),
        )
        .await
        .unwrap();
        assert_eq!(parse(&res)["status"], "completed");
    }

    let spent = match &children().get(&id).unwrap().state {
        State::Finished {
            retained: Some(retained),
            ..
        } => retained.usage.spend_usd,
        _ => panic!("expected finished retained child"),
    };
    assert!(
        (spent - 1.00).abs() < 1e-9,
        "expected exact cumulative spend 1.00, got {spent}"
    );
    // Remaining parent budget 0.00 caps at 1.00, so a 4th continuation is refused.
    let mut turn_zero = turn(&[]);
    turn_zero.budget_remaining_usd = Some(0.0);
    let refused = fx
        .orch
        .live_control(
            &json!({"action": "continue", "subagent_id": id, "message": "c4"}),
            turn_zero,
        )
        .unwrap()
        .await
        .unwrap_err();
    assert!(
        refused.contains("spend") || refused.contains("budget"),
        "{refused}"
    );
}
