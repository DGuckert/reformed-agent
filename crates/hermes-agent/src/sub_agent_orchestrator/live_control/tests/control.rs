use super::*;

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
        assert_foreign_refused(&other.orch, unknown).await;
    }
    assert_incomplete_refused(&mine.orch, &id).await;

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

/// Steer, stop and continue on an id this parent does not own.
async fn assert_foreign_refused(orch: &Arc<SubAgentOrchestrator>, unknown: &str) {
    assert_eq!(
        act(
            orch,
            json!({"action": "steer", "subagent_id": unknown, "message": "m"})
        )
        .await,
        Err(no_live_text(unknown))
    );
    assert_eq!(
        act(orch, json!({"action": "stop", "subagent_id": unknown})).await,
        Err(no_live_text(unknown))
    );
    assert_eq!(
        act(
            orch,
            json!({"action": "continue", "subagent_id": unknown, "message": "m"})
        )
        .await,
        Err(not_continuable_text(unknown))
    );
}

/// Steer, stop and continue of a running child, missing what each needs.
async fn assert_incomplete_refused(orch: &Arc<SubAgentOrchestrator>, id: &str) {
    for action in ["steer", "stop"] {
        assert_eq!(
            act(orch, json!({"action": action, "subagent_id": "  "})).await,
            Err(format!(
                "action='{action}' requires subagent_id (from the spawn dispatch response or \
                 action='list')."
            ))
        );
    }
    assert_eq!(
        act(
            orch,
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
        assert_eq!(act(orch, args).await, Err(continue_usage.into()));
    }
    assert_eq!(
        act(
            orch,
            json!({"action": "continue", "subagent_id": id, "message": "go on"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' is still running: use action='steer' to send it this message."
        ))
    );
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
    assert_steer_follows_the_tool_result(&provider.seen(1).0);
}

/// The steer arrives appended to the tool result, not as a user message.
fn assert_steer_follows_the_tool_result(second: &[Message]) {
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
    assert!(stop.get("missed_steer").is_none());
    assert_stopping(&fx.orch, &id).await;

    gate.open();
    let done = completion(&mut fx).await;
    assert!(done.contains("Status: stopped"), "{done}");
    assert!(done.contains("Result:\npartial findings"), "{done}");
    assert!(!fx.orch.cfg.parent_interrupt.is_interrupted());
    assert_eq!(provider.call_count(), 1);
    assert_stopped_and_free(&fx, &id).await;
}

/// A child asked to stop lists as stopping and refuses steering.
async fn assert_stopping(orch: &Arc<SubAgentOrchestrator>, id: &str) {
    let list = parse(&act(orch, json!({"action": "list"})).await.unwrap());
    assert_eq!(list["subagents"][0]["status"], "stopping");
    assert_eq!(list["subagents"][0]["accepting_steer"], false);
    assert_eq!(
        act(
            orch,
            json!({"action": "steer", "subagent_id": id, "message": "keep going"})
        )
        .await,
        Err(format!(
            "Subagent '{id}' is no longer accepting steering (finishing or already finished). \
             Its result arrives as a normal completion message; once it has, \
             action='continue' with this subagent_id gives it a follow-up."
        ))
    );
}

/// A stopped child is recorded as stopped, is no longer live, and can be
/// continued.
async fn assert_stopped_and_free(fx: &Fixture, id: &str) {
    // Delivery marks the record delivered after the completion arrives,
    // dropping the result it kept for recovery: wait for it, so the read
    // never races that rewrite.
    let path = fx.home.path().join("subagents").join(format!("{id}.json"));
    let lineage = tokio::time::timeout(HANG, async {
        loop {
            let record: SubAgentLineage =
                serde_json::from_slice(&tokio::fs::read(&path).await.unwrap()).unwrap();
            if record.delivered == Some(true) {
                return record;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the stopped child's result was marked delivered");
    assert_eq!(lineage.status, SubAgentStatus::Stopped);

    // Its slot is free: it is no longer live, and it can be continued.
    assert_eq!(
        parse(&act(&fx.orch, json!({"action": "list"})).await.unwrap())["count"],
        0
    );
    assert_eq!(
        act(&fx.orch, json!({"action": "stop", "subagent_id": id})).await,
        Err(no_live_text(id))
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
async fn stop_hands_back_a_steer_the_child_had_not_read() {
    let gate = Gate::new();
    let held = gate.clone();
    let provider = Script::new(move |_| held.hold(probe_call("partial findings")));
    let mut fx = fixture(None, "m", provider, probe_registry(|| "probed".into()));
    let (id, _) = spawn(&fx.orch, request("long survey", true)).await;
    gate.reached().await;
    act(
        &fx.orch,
        json!({"action": "steer", "subagent_id": id, "message": "cite sources"}),
    )
    .await
    .unwrap();
    let stop = parse(
        &act(&fx.orch, json!({"action": "stop", "subagent_id": id}))
            .await
            .unwrap(),
    );
    assert_eq!(stop["status"], "interrupt_requested");
    assert_eq!(stop["missed_steer"], "cite sources");

    gate.open();
    let done = completion(&mut fx).await;
    assert!(done.contains("Status: stopped"), "{done}");
    // Handed back once, by the stop.
    assert!(!done.contains("Steer it never received"), "{done}");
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
