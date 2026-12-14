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
