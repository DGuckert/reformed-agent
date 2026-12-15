use super::*;

#[test]
fn dropping_a_run_after_external_removal_leaves_it_unregistered() {
    let fx = fixture(
        None,
        "m",
        Script::new(|_| text("done")),
        ToolRegistry::new(),
    );
    let id = format!("{}-removed", fx.session);
    let run = LiveRun::spawn(&fx.orch, &request("t", false), &id);
    assert!(children().remove(&id).is_some());
    drop(run);
    assert!(!children().contains_key(&id));
    assert_eq!(fx.orch.running_children_count(), 0);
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
    let roles: Vec<_> = retained.messages.iter().map(|m| m.role).collect();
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
fn eviction_drops_the_oldest_finished_children_of_one_owner_or_of_all() {
    let child = |owner: &str, order: Option<u64>| Child {
        owner: owner.into(),
        task: String::new(),
        model: None,
        background: false,
        started: std::time::Instant::now(),
        state: match order {
            Some(order) => State::Finished {
                order,
                retained: None,
            },
            None => State::Running {
                interrupt: InterruptController::new(),
                stop_requested: false,
            },
        },
    };
    let mut map: std::collections::HashMap<String, Child> = [
        ("a-old", child("a", Some(1))),
        ("b-old", child("b", Some(2))),
        ("a-new", child("a", Some(3))),
        ("b-new", child("b", Some(4))),
        ("a-running", child("a", None)),
    ]
    .into_iter()
    .map(|(id, child)| (id.to_string(), child))
    .collect();
    let ids = |map: &std::collections::HashMap<String, Child>| {
        let mut ids: Vec<String> = map.keys().cloned().collect();
        ids.sort();
        ids
    };
    evict_oldest(&mut map, 2, Some("a"));
    assert_eq!(ids(&map), ["a-new", "a-old", "a-running", "b-new", "b-old"]);
    evict_oldest(&mut map, 1, Some("a"));
    assert_eq!(ids(&map), ["a-new", "a-running", "b-new", "b-old"]);
    // Across owners the oldest goes first, whoever owns it; running stay.
    evict_oldest(&mut map, 2, None);
    assert_eq!(ids(&map), ["a-new", "a-running", "b-new"]);
    evict_oldest(&mut map, 0, None);
    assert_eq!(ids(&map), ["a-running"]);
}
