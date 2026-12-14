/// The delegation pause and the concurrency cap limit only the
/// `delegate_task` calls that start a child run: a parent can always list,
/// steer and stop its children. Without an orchestrator every call is a
/// spawn.
#[test]
fn delegate_caps_drop_only_calls_that_start_a_child_run() {
    const PAUSED: &str = "HERMES_DELEGATION_PAUSED";
    let _lock = env_test_lock();
    let mut config = AgentConfig {
        max_concurrent_delegates: 1,
        ..AgentConfig::default()
    };
    let home = isolate_route_learning_home(&mut config);
    let registry = Arc::new(ToolRegistry::new());
    let unmanaged = AgentLoop::new(config.clone(), registry.clone(), Arc::new(DummyProvider));
    let parent = AgentLoop::new(config, registry, Arc::new(DummyProvider));
    let orchestrator = Arc::new(
        crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
            &parent,
            home.path().to_path_buf(),
        ),
    );
    let parent = parent.with_sub_agent_orchestrator(orchestrator);
    let calls = delegate_calls();
    let kept = |agent: &AgentLoop| {
        let mut kept = calls.to_vec();
        agent.cap_delegates(&mut kept);
        kept.into_iter().map(|call| call.id).collect::<Vec<_>>()
    };

    let unset = EnvVarGuard::remove(PAUSED);
    assert_eq!(
        kept(&parent),
        ["spawn", "stop-1", "stop-2", "list", "other-tool"]
    );
    assert_eq!(kept(&unmanaged), ["spawn", "other-tool"]);
    drop(unset);

    let _paused = EnvVarGuard::set(PAUSED, "1");
    assert_eq!(kept(&parent), ["stop-1", "stop-2", "list", "other-tool"]);
    assert_eq!(kept(&unmanaged), ["other-tool"]);
}

/// Each kind of `delegate_task` call, and one other tool call.
fn delegate_calls() -> [ToolCall; 8] {
    [
        ("spawn", r#"{"task":"a"}"#),
        ("stop-1", r#"{"action":"stop","subagent_id":"x"}"#),
        (
            "continue",
            r#"{"action":" Continue ","subagent_id":"x","message":"m"}"#,
        ),
        ("stop-2", r#"{"action":"stop","subagent_id":"y"}"#),
        ("list", r#"{"action":"list"}"#),
        ("explicit-spawn", r#"{"action":"spawn","task":"b"}"#),
        ("unparsable", "{"),
        ("other-tool", "{}"),
    ]
    .map(|(id, arguments)| ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: if id == "other-tool" {
                "summarize"
            } else {
                "delegate_task"
            }
            .into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    })
}

/// A parent with a sub-agent orchestrator and a child without, sharing a
/// registry that holds `delegate_task`.
fn live_control_agents() -> (AgentLoop, AgentLoop, tempfile::TempDir) {
    let mut properties = JsonSchema::new("object").properties.unwrap_or_default();
    properties.insert("task".into(), serde_json::json!({"type": "string"}));
    let mut registry = ToolRegistry::new();
    registry.register(
        "delegate_task",
        ToolSchema::new(
            "delegate_task",
            "Delegate",
            JsonSchema::object(properties, vec!["task".into()]),
        ),
        Arc::new(|_| Ok(String::new())),
    );
    let registry = Arc::new(registry);
    let mut config = AgentConfig::default();
    let home = isolate_route_learning_home(&mut config);
    let child = AgentLoop::new(config.clone(), registry.clone(), Arc::new(DummyProvider));
    let parent = AgentLoop::new(config, registry, Arc::new(DummyProvider));
    let orchestrator = Arc::new(
        crate::sub_agent_orchestrator::SubAgentOrchestrator::from_parent(
            &parent,
            home.path().to_path_buf(),
        ),
    );
    (
        parent.with_sub_agent_orchestrator(orchestrator),
        child,
        home,
    )
}

/// `delegate_task`'s live-control parameters are offered only by an agent
/// with a sub-agent orchestrator.
#[test]
fn delegate_task_live_control_is_offered_only_with_an_orchestrator() {
    let _env = env_test_lock();
    let (parent, child, _home) = live_control_agents();
    let params = |schemas: &[ToolSchema]| -> Vec<String> {
        let parameters = &schemas[0].parameters;
        parameters
            .properties
            .as_ref()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    let offered = parent.tool_schemas_for_turn(None);
    assert_eq!(
        params(&offered),
        ["task", "action", "subagent_id", "message"]
    );
    // A child given its parent's schemas runs no children of its own.
    let inherited = child.tool_schemas_for_turn(Some(offered));
    assert_eq!(params(&inherited), ["task"]);
    assert_eq!(
        inherited[0].parameters.required,
        Some(vec!["task".to_string()])
    );
}

/// `delegate_task`'s actions reach the orchestrator ahead of the spawn
/// checks.
#[test]
fn delegate_task_live_control_actions_run_through_the_orchestrator() {
    let _env = env_test_lock();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (parent, _, _home) = live_control_agents();
    let call = |id: &str, arguments: &str| ToolCall {
        id: id.into(),
        function: hermes_core::FunctionCall {
            name: "delegate_task".into(),
            arguments: arguments.into(),
        },
        extra_content: None,
    };
    let mut errors = Vec::new();
    let results = runtime.block_on(parent.execute_tool_calls(
        &[
            call("list", r#"{"action":"list"}"#),
            call("bogus", r#"{"action":"bogus"}"#),
        ],
        2,
        1,
        &[],
        false,
        None,
        None,
        usize::MAX,
        &mut errors,
    ));
    let result = |id: &str| results.iter().find(|r| r.tool_call_id == id).unwrap();
    assert!(!result("list").is_error);
    let list: Value = serde_json::from_str(&result("list").content).unwrap();
    assert_eq!(list["action"], "list");
    assert_eq!(list["count"], 0);
    let bogus = result("bogus");
    assert!(bogus.is_error);
    assert_eq!(
        bogus.content,
        "Unknown action 'bogus'. Use spawn (default), list, steer, stop, or continue."
    );
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].tool_name, "delegate_task");
    assert_eq!(errors[0].error, bogus.content);
}
