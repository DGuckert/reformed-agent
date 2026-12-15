use super::*;
use crate::client::make_managed_client;
use serde_json::{json, Value};

fn response(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn init_response() -> Value {
    response(
        1,
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "filter-test", "version": "1"}
        }),
    )
}

fn three_tools() -> Value {
    json!({
        "tools": [
            {"name": "read_doc", "inputSchema": {"type": "object"}},
            {"name": "write_doc", "inputSchema": {"type": "object"}},
            {"name": "delete_doc", "inputSchema": {"type": "object"}}
        ]
    })
}

#[test]
fn server_config_allows_tool_enforces_allowlist_and_deny_precedence() {
    let open = McpServerConfig::http("https://mcp.example.com");
    assert!(open.allows_tool("read_doc"));
    assert!(open.allows_tool("delete_doc"));

    let denied_only =
        McpServerConfig::stdio("demo", vec![]).with_denied_tools(vec!["delete_doc".to_string()]);
    assert!(denied_only.allows_tool("read_doc"));
    assert!(!denied_only.allows_tool("delete_doc"));

    let allow_and_deny = McpServerConfig::http("https://mcp.example.com")
        .with_allowed_tools(vec!["read_doc".to_string(), "delete_doc".to_string()])
        .with_denied_tools(vec!["delete_doc".to_string()]);
    assert!(allow_and_deny.allows_tool("read_doc"));
    assert!(!allow_and_deny.allows_tool("write_doc"));
    assert!(!allow_and_deny.allows_tool("delete_doc"));

    let debug_str = format!("{allow_and_deny:?}");
    assert!(debug_str.contains("allowed_tools"));
    assert!(debug_str.contains("denied_tools"));
    assert_ne!(allow_and_deny, open);
}

#[tokio::test]
async fn manager_filters_registered_tools_and_blocks_disallowed_calls() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let transport = FakeTransport::new(
        vec![
            init_response(),
            response(2, three_tools()),
            response(3, three_tools()),
            response(4, json!({"content": [{"type": "text", "text": "ok"}]})),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let config = McpServerConfig::stdio("demo", vec![])
        .with_allowed_tools(vec!["read_doc".to_string(), "delete_doc".to_string()])
        .with_denied_tools(vec!["delete_doc".to_string()]);

    let mut client = McpClient::new(config.clone());
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .expect("connect");

    let mut manager = McpManager::new(Arc::clone(&registry));
    manager.clients.insert(
        "docs".to_string(),
        make_managed_client("docs", client, &registry),
    );

    assert!(registry.get_tool("mcp_docs_read_doc").is_some());
    assert!(registry.get_tool("mcp_docs_write_doc").is_none());
    assert!(registry.get_tool("mcp_docs_delete_doc").is_none());

    let discovered = manager.discover_tools("docs").await.expect("discover");
    let names: Vec<&str> = discovered.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["read_doc"]);

    let err = manager
        .call_tool("docs", "delete_doc", json!({}))
        .await
        .expect_err("denied tool must fail");
    assert!(
        err.to_string().contains("disabled by server policy"),
        "{err}"
    );

    let ok = manager
        .call_tool("docs", "read_doc", json!({}))
        .await
        .expect("allowed tool must succeed");
    assert_eq!(ok, Value::String("ok".to_string()));

    // Defense-in-depth: register_mcp_tools_in_registry itself skips disallowed tools even if unfiltered.
    let direct_registry = Arc::new(hermes_tools::ToolRegistry::new());
    let shared_client = Arc::new(tokio::sync::Mutex::new(McpClient::new(config.clone())));
    let unfiltered = vec![
        hermes_core::ToolSchema {
            name: "read_doc".to_string(),
            description: "read".to_string(),
            parameters: hermes_core::JsonSchema::new("object"),
        },
        hermes_core::ToolSchema {
            name: "delete_doc".to_string(),
            description: "delete".to_string(),
            parameters: hermes_core::JsonSchema::new("object"),
        },
    ];
    let registered = crate::client::register_mcp_tools_in_registry(
        &direct_registry,
        "direct",
        &config,
        shared_client,
        &unfiltered,
        Arc::new(AtomicBool::new(true)),
        false,
        false,
    );
    assert_eq!(registered, vec!["mcp_direct_read_doc".to_string()]);
    assert!(direct_registry.get_tool("mcp_direct_delete_doc").is_none());
}
