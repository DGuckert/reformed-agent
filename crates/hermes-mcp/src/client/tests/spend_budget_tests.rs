use super::*;
use crate::boundary::SpendBudget;
use crate::client::mcp_call_timeout_for;
use serde_json::Value;
use std::collections::HashMap;
use std::time::Duration;

fn response(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

#[test]
fn server_timeout_replaces_the_default_and_is_clamped() {
    assert_eq!(mcp_call_timeout_for(Some(5)), Duration::from_secs(5));
    assert_eq!(mcp_call_timeout_for(Some(900)), Duration::from_secs(900));
    assert_eq!(mcp_call_timeout_for(Some(901)), Duration::from_secs(900));
    assert_eq!(mcp_call_timeout_for(Some(0)), mcp_call_timeout_duration());
    assert_eq!(mcp_call_timeout_for(None), mcp_call_timeout_duration());
}

#[test]
fn timeout_and_spend_budget_take_part_in_equality_and_debug() {
    let budget = Arc::new(SpendBudget::new(HashMap::new(), 0.0, "credits"));
    let mut a = McpServerConfig::stdio("srv", vec![]);
    let mut b = McpServerConfig::stdio("srv", vec![]);
    assert_eq!(a.timeout, None);
    assert!(a.spend_budget.is_none());
    assert_eq!(a, b);
    a.timeout = Some(5);
    assert_ne!(a, b);
    b.timeout = Some(5);
    assert_eq!(a, b);
    a.spend_budget = Some(Arc::clone(&budget));
    assert_ne!(a, b);
    assert_ne!(b, a);
    b.spend_budget = Some(Arc::clone(&budget));
    assert_eq!(a, b);
    b.spend_budget = Some(Arc::new(SpendBudget::new(HashMap::new(), 0.0, "credits")));
    assert_ne!(a, b);
    let shown = format!("{a:?}");
    assert!(shown.contains("timeout: Some(5)"), "{shown}");
    assert!(shown.contains("spend_budget: Some(SpendBudget"), "{shown}");
    let http = McpServerConfig::http("https://example.test/mcp");
    assert_eq!(http.timeout, None);
    assert!(http.spend_budget.is_none());
    let json = serde_json::to_value(&a).unwrap();
    assert_eq!(json["timeout"], 5);
    assert!(json.get("spend_budget").is_none());
    let back: McpServerConfig = serde_json::from_value(json).unwrap();
    assert_eq!(back.timeout, Some(5));
    assert!(back.spend_budget.is_none());
}

#[test]
fn pass_env_and_cwd_are_runtime_only_and_compared() {
    let mut a = McpServerConfig::stdio("srv", vec![]);
    let mut b = McpServerConfig::stdio("srv", vec![]);
    assert!(a.pass_env.is_empty());
    assert_eq!(a.cwd, None);
    assert!(McpServerConfig::http("https://example.test/mcp")
        .pass_env
        .is_empty());
    assert_eq!(McpServerConfig::http("https://example.test/mcp").cwd, None);
    a.pass_env = vec!["DEMO_API_KEY".into()];
    assert_ne!(a, b);
    b.pass_env = vec!["DEMO_API_KEY".into()];
    assert_eq!(a, b);
    a.cwd = Some(std::path::PathBuf::from("work"));
    assert_ne!(a, b);
    b.cwd = Some(std::path::PathBuf::from("work"));
    assert_eq!(a, b);
    let shown = format!("{a:?}");
    assert!(shown.contains("pass_env: [\"DEMO_API_KEY\"]"), "{shown}");
    assert!(shown.contains("cwd: Some(\"work\")"), "{shown}");
    let json = serde_json::to_value(&a).unwrap();
    assert!(json.get("pass_env").is_none());
    assert!(json.get("cwd").is_none());
    let forged = json!({"command": "srv", "pass_env": ["DEMO_API_KEY"], "cwd": "/"});
    let back: McpServerConfig = serde_json::from_value(forged).unwrap();
    assert!(back.pass_env.is_empty());
    assert_eq!(back.cwd, None);
}

#[tokio::test]
async fn spend_budget_refuses_at_the_tool_boundary_and_counts_every_sent_call() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport::new_with_sent(
        vec![
            response(
                1,
                json!({"protocolVersion":"2024-11-05","capabilities":{},
                    "serverInfo":{"name":"renders","version":"1"}}),
            ),
            response(
                2,
                json!({"tools":[{"name":"render","inputSchema":{"type":"object"}}]}),
            ),
            response(
                3,
                json!({"isError":true,"content":[{"type":"text","text":"busy"}]}),
            ),
            response(4, json!({"content":[{"type":"text","text":"drawn"}]})),
        ],
        Arc::new(AtomicBool::new(false)),
        Arc::clone(&sent),
    );
    let budget = Arc::new(SpendBudget::new(
        HashMap::from([("render".to_string(), 20.0)]),
        50.0,
        "credits",
    ));
    let mut config = McpServerConfig::stdio("fake", vec![]);
    config.spend_budget = Some(Arc::clone(&budget));
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let mut manager = McpManager::new(Arc::clone(&registry));
    manager
        .connect_with_transport_for_test("renders", config, Box::new(transport))
        .await
        .unwrap();
    let calls = || {
        sent.lock()
            .unwrap()
            .iter()
            .filter(|msg| msg.get("method").and_then(Value::as_str) == Some("tools/call"))
            .count()
    };

    // A call the server fails still costs: it was sent.
    let failed = registry
        .dispatch_async_outcome("mcp_renders_render", json!({}))
        .await;
    assert!(!matches!(
        failed,
        hermes_tools::ToolExecutionOutcome::Success(_)
    ));
    assert_eq!(budget.spent(), 20.0);
    assert_eq!(calls(), 1);

    let drawn = registry
        .dispatch_async_outcome("mcp_renders_render", json!({}))
        .await;
    match drawn {
        hermes_tools::ToolExecutionOutcome::Success(body) => {
            assert_eq!(body, r#"{"result":"drawn"}"#)
        }
        other => panic!("expected success, got {other:?}"),
    }
    assert_eq!(budget.spent(), 40.0);
    assert_eq!(calls(), 2);

    // 40 spent + 20 would pass the limit of 50: refused before any RPC, and
    // costs nothing.
    let refused = registry
        .dispatch_async_outcome("mcp_renders_render", json!({}))
        .await;
    let text = format!("{refused:?}");
    assert!(
        text.contains("it costs 20 credits and 40 credits is already spent, which would pass the spend limit of 50 credits"),
        "{text}"
    );
    assert_eq!(budget.spent(), 40.0);
    assert_eq!(calls(), 2);
}
