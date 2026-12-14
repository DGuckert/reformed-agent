use super::*;
use serde_json::Value;

fn response(id: u32, result: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":result})
}

fn server_with_tool(name: &str) -> FakeTransport {
    FakeTransport::new(
        vec![
            response(
                1,
                json!({"protocolVersion":"2024-11-05","capabilities":{},
                    "serverInfo":{"name":"fixture","version":"1"}}),
            ),
            response(
                2,
                json!({"tools":[{"name":name,"inputSchema":{"type":"object"}}]}),
            ),
        ],
        Arc::new(AtomicBool::new(false)),
    )
}

#[tokio::test]
async fn a_tool_name_another_server_registered_is_kept_not_overwritten() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let mut manager = McpManager::new(Arc::clone(&registry));
    let config = || McpServerConfig::stdio("fake", Vec::new());
    manager
        .connect_with_transport_for_test("a-b", config(), Box::new(server_with_tool("t")))
        .await
        .unwrap();
    // `a_b` and `a-b` both register `mcp_a_b_t`.
    manager
        .connect_with_transport_for_test("a_b", config(), Box::new(server_with_tool("t")))
        .await
        .unwrap();
    let owner = registry.get_tool("mcp_a_b_t").unwrap().description;
    assert_eq!(owner, "MCP tool 't' from server 'a-b'");
}

#[tokio::test]
async fn a_server_registers_its_own_tool_again_when_it_reconnects() {
    let registry = Arc::new(hermes_tools::ToolRegistry::new());
    let mut manager = McpManager::new(Arc::clone(&registry));
    let config = || McpServerConfig::stdio("fake", Vec::new());
    for _ in 0..2 {
        manager
            .connect_with_transport_for_test("srv", config(), Box::new(server_with_tool("t")))
            .await
            .unwrap();
        assert_eq!(
            registry.get_tool("mcp_srv_t").unwrap().description,
            "MCP tool 't' from server 'srv'"
        );
    }
}
