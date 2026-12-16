use super::*;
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
    assert_ne!(open.clone().with_denied_tools(vec!["write".into()]), open);
}

#[test]
fn empty_allowlist_disables_tools() {
    let config = McpServerConfig::stdio("demo", vec![]).with_allowed_tools(vec![]);
    assert!(!config.allows_tool("read_doc"));
    let value = serde_json::to_value(&config).unwrap();
    assert_eq!(value["allowed_tools"], json!([]));
    assert_eq!(
        serde_json::from_value::<McpServerConfig>(value).unwrap(),
        config
    );
    let open = serde_json::to_value(McpServerConfig::stdio("demo", vec![])).unwrap();
    assert!(open.get("allowed_tools").is_none());
}

#[test]
fn filters_match_sanitised_names_and_trim_entries() {
    let config =
        McpServerConfig::stdio("demo", vec![]).with_denied_tools(vec![" delete_doc ".into()]);
    assert!(!config.allows_tool("delete-doc"));
    assert!(config.allows_tool("Delete-doc"));
    let named = McpServerConfig::stdio("demo", vec![])
        .with_server_name("my-docs")
        .with_allowed_tools(vec!["mcp_my_docs_read_doc".into()]);
    assert!(named.allows_tool("read.doc"));
    assert!(!named.allows_tool("mcp_my_docs_read_doc"));
    let raw = named
        .clone()
        .with_allowed_tools(vec!["mcp_my_docs_read.doc".into()]);
    assert!(raw.allows_tool("mcp_my_docs_read.doc"));
    assert!(!raw.allows_tool("read.doc"));
    let denied = named.with_denied_tools(vec!["mcp_my_docs_read_doc".into()]);
    assert!(!denied.allows_tool("read-doc"));
}

#[tokio::test]
async fn hidden_tools_still_support_keepalive() {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let transport = FakeTransport::new_with_sent(
        vec![
            init_response(),
            response(2, three_tools()),
            json!({"jsonrpc":"2.0","id":3,"error":{"code":-32601,"message":"no ping"}}),
            response(4, three_tools()),
        ],
        Arc::new(AtomicBool::new(false)),
        sent.clone(),
    );
    let mut client =
        McpClient::new(McpServerConfig::stdio("demo", vec![]).with_allowed_tools(vec![]));
    client
        .finish_connect_with_transport(Box::new(transport))
        .await
        .unwrap();
    assert!(client.cached_tools().is_empty());
    client.keepalive_probe().await.unwrap();
    assert!(client.cached_tools().is_empty());
    let sent = sent.lock().unwrap();
    assert_eq!(sent.len(), 5);
    assert_eq!(sent[3]["method"], "ping");
    assert_eq!(sent[4]["method"], "tools/list");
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
            response(
                5,
                json!({"tools": [{"name": "delete_doc","inputSchema": {}}]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    );
    let config = McpServerConfig::stdio("demo", vec![])
        .with_allowed_tools(vec![" mcp_docs_read_doc ".into(), "delete_doc".into()])
        .with_denied_tools(vec!["mcp_docs_delete_doc".into()]);
    let mut manager = McpManager::new(Arc::clone(&registry));
    manager
        .connect_with_transport_for_test("docs", config.clone(), Box::new(transport))
        .await
        .unwrap();
    assert_eq!(manager.get_status()["docs"].tool_count, 1);
    let reports = manager
        .connect_all_parallel(vec![("docs".into(), config.clone())])
        .await;
    assert_eq!(reports[0].tool_count, 1);
    assert!(registry.get_tool("mcp_docs_read_doc").is_some());
    assert!(registry.get_tool("mcp_docs_write_doc").is_none());
    assert!(registry.get_tool("mcp_docs_delete_doc").is_none());

    let discovered = manager.discover_tools("docs").await.expect("discover");
    let names: Vec<&str> = discovered.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["read_doc"]);

    for name in ["delete_doc", "write_doc"] {
        let err = manager
            .call_tool("docs", name, json!({}))
            .await
            .expect_err("disabled tool must fail");
        assert!(
            err.to_string().contains("disabled by server policy"),
            "{err}"
        );
    }
    let ok = manager
        .call_tool("docs", "read_doc", json!({}))
        .await
        .expect("allowed tool must succeed");
    assert_eq!(ok, Value::String("ok".to_string()));

    assert!(manager
        .handle_tools_changed("docs")
        .await
        .unwrap()
        .is_empty());
    assert!(registry.get_tool("mcp_docs_read_doc").is_none());
    assert_eq!(manager.get_status()["docs"].tool_count, 0);

    // Defense-in-depth: register_mcp_tools_in_registry itself skips disallowed tools even if unfiltered.
    assert!(!config.allows_tool_on(Some("other"), "read_doc"));
    let config = McpServerConfig::stdio("demo", vec![])
        .with_denied_tools(vec!["mcp_direct_delete_doc".into()]);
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
