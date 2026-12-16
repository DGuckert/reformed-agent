//! Unit tests for `plugins.catalog.lookup`, `connectors.catalog`,
//! `connectors.list`, `mcp.servers.status`, and `reply_save_failed_event`.

use std::collections::BTreeMap;
use std::sync::Arc;

use hermes_config::{GatewayConfig, McpServerEntry, PlatformConfig};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::catalog_mcp_rpc::{
    is_plugin_slug, redact_endpoint_url, reply_save_failed_event, sanitize_reason,
};
use super::{Chat, Conn, INVALID_PARAMS};

fn test_chat(cfg: GatewayConfig) -> Arc<Chat> {
    Arc::new(Chat::new(cfg))
}

fn test_conn() -> (Conn, mpsc::UnboundedReceiver<super::Outgoing>) {
    let (tx, rx) = mpsc::unbounded_channel();
    (Conn::new(1, tx, true), rx)
}

#[tokio::test]
async fn plugins_catalog_lookup_merges_installed_filters_and_enforces_bounds() {
    let home = tempfile::tempdir().unwrap();
    let plugins_dir = home.path().join("plugins");
    std::fs::create_dir_all(plugins_dir.join("memory")).unwrap();
    std::fs::create_dir_all(plugins_dir.join("custom_plugin")).unwrap();
    std::fs::create_dir_all(plugins_dir.join("bad name!")).unwrap();
    std::fs::write(plugins_dir.join("not_a_dir.txt"), "hi").unwrap();

    let cfg = GatewayConfig {
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    };
    let chat = test_chat(cfg);
    let (conn, _rx) = test_conn();

    // Default lookup returns builtin + valid installed slug sorted by id
    let all = chat
        .call(&conn, "plugins.catalog.lookup", Value::Null)
        .await
        .unwrap();
    assert_eq!(all["truncated"], false);
    let ids: Vec<&str> = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"custom_plugin"));
    assert!(!ids.contains(&"bad name!"));
    assert!(!ids.contains(&"not_a_dir.txt"));
    let mem = all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "memory")
        .unwrap();
    assert_eq!(mem["installed"], true);
    assert_eq!(mem["builtin"], true);

    // installed_only + query + exact limit truncation
    let inst = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"installed_only": true, "limit": 1}),
        )
        .await
        .unwrap();
    assert_eq!(inst["total"], 2);
    assert_eq!(inst["truncated"], true);
    assert_eq!(inst["entries"].as_array().unwrap().len(), 1);
    assert_eq!(inst["entries"][0]["id"], "custom_plugin");

    let at_limit = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"installed_only": true, "limit": 2}),
        )
        .await
        .unwrap();
    assert_eq!(at_limit["total"], 2);
    assert_eq!(at_limit["truncated"], false);

    // Exact query length ceiling (128) + limit ceiling (100) + null optionals
    let exact = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"query": "a".repeat(128), "limit": 100, "installed_only": null}),
        )
        .await
        .unwrap();
    assert_eq!(exact["total"], 0);
    assert_eq!(exact["truncated"], false);

    let nulls = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"query": null, "limit": null}),
        )
        .await
        .unwrap();
    assert_eq!(nulls["total"], all["total"]);

    // Case-insensitive query matching id/title/category/description
    let by_id = chat
        .call(&conn, "plugins.catalog.lookup", json!({"query": "CRON"}))
        .await
        .unwrap();
    assert_eq!(by_id["total"], 1);
    assert_eq!(by_id["entries"][0]["id"], "cron");
    let by_desc = chat
        .call(&conn, "plugins.catalog.lookup", json!({"query": "PTY"}))
        .await
        .unwrap();
    assert_eq!(by_desc["entries"][0]["id"], "terminal");
    let by_cat = chat
        .call(&conn, "plugins.catalog.lookup", json!({"query": "media"}))
        .await
        .unwrap();
    assert_eq!(by_cat["entries"][0]["id"], "vision");
    let by_title = chat
        .call(&conn, "plugins.catalog.lookup", json!({"query": "Bridge"}))
        .await
        .unwrap();
    assert_eq!(by_title["entries"][0]["id"], "mcp");

    assert!(!is_plugin_slug(""));
    assert!(is_plugin_slug("a-b_1"));
    assert!(is_plugin_slug(&"p".repeat(64)));
    assert!(!is_plugin_slug(&"p".repeat(65)));
    assert!(!is_plugin_slug("bad name!"));

    // Invalid params rejected with INVALID_PARAMS
    for bad in [
        json!({"query": 42}),
        json!({"query": "a".repeat(129)}),
        json!({"query": "bad\x1bquery"}),
        json!({"limit": 0}),
        json!({"limit": 101}),
        json!({"limit": "5"}),
        json!({"installed_only": "yes"}),
    ] {
        let err = chat
            .call(&conn, "plugins.catalog.lookup", bad.clone())
            .await
            .unwrap_err();
        assert_eq!(err.0, INVALID_PARAMS, "expected INVALID_PARAMS for {bad}");
    }
}

#[tokio::test]
async fn connectors_catalog_and_list_report_policy_without_exposing_secrets() {
    let mut cfg = GatewayConfig::default();
    cfg.platforms.insert(
        "telegram".to_string(),
        PlatformConfig {
            enabled: true,
            token: Some("demo-bot-token-value".to_string()),
            webhook_url: Some("https://hooks.example.test/secret-path".to_string()),
            require_mention: Some(true),
            group_sessions_per_user: true,
            ..PlatformConfig::default()
        },
    );
    cfg.platforms.insert(
        "discord".to_string(),
        PlatformConfig {
            enabled: false,
            token: Some("   ".to_string()),
            webhook_url: None,
            ..PlatformConfig::default()
        },
    );

    let chat = test_chat(cfg);
    let (conn, _rx) = test_conn();

    let catalog = chat
        .call(&conn, "connectors.catalog", json!({"query": "tele"}))
        .await
        .unwrap();
    assert_eq!(catalog["total"], 1);
    assert_eq!(catalog["entries"][0]["id"], "telegram");
    assert_eq!(catalog["entries"][0]["configured"], true);
    assert_eq!(catalog["entries"][0]["enabled"], true);

    let by_id_only = chat
        .call(
            &conn,
            "connectors.catalog",
            json!({"query": "homeassistant"}),
        )
        .await
        .unwrap();
    assert_eq!(by_id_only["total"], 1);
    assert_eq!(by_id_only["entries"][0]["id"], "homeassistant");

    let by_name = chat
        .call(&conn, "connectors.catalog", json!({"query": "Microsoft"}))
        .await
        .unwrap();
    assert_eq!(by_name["entries"][0]["id"], "teams");
    let by_cat = chat
        .call(
            &conn,
            "connectors.catalog",
            json!({"query": "notifications"}),
        )
        .await
        .unwrap();
    assert_eq!(by_cat["entries"][0]["id"], "ntfy");

    let all_cat = chat
        .call(&conn, "connectors.catalog", Value::Null)
        .await
        .unwrap();
    assert_eq!(all_cat["total"], 12);

    let listed = chat
        .call(&conn, "connectors.list", Value::Null)
        .await
        .unwrap();
    let serialized = listed.to_string();
    assert!(!serialized.contains("demo-bot-token-value"));
    assert!(!serialized.contains("secret-path"));
    assert_eq!(listed["count"], 2);
    assert_eq!(listed["connectors"][0]["id"], "discord");
    assert_eq!(listed["connectors"][0]["enabled"], false);
    assert_eq!(listed["connectors"][0]["has_token"], false);
    assert_eq!(listed["connectors"][0]["has_webhook"], false);
    assert_eq!(listed["connectors"][1]["id"], "telegram");
    assert_eq!(listed["connectors"][1]["enabled"], true);
    assert_eq!(listed["connectors"][1]["has_token"], true);
    assert_eq!(listed["connectors"][1]["has_webhook"], true);
    assert_eq!(listed["connectors"][1]["require_mention"], true);
    assert_eq!(listed["connectors"][1]["group_sessions_per_user"], true);
}

#[tokio::test]
async fn mcp_servers_status_sorts_entries_and_redacts_headers_and_urls() {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer demo-secret-val".to_string(),
    );
    headers.insert("X-Tenant".to_string(), "tenant-secret".to_string());

    let cfg = GatewayConfig {
        mcp_servers: vec![
            McpServerEntry {
                name: "zebra-http".to_string(),
                command: None,
                stdio_mode: None,
                modern_http: Some(true),
                url: Some(format!(
                    "https://{}:{}@mcp.example.test:8443/v1/sse?key=leak#frag",
                    "alice", "demo"
                )),
                headers,
                supports_parallel_tool_calls: true,
                keepalive_interval: Some(30),
            },
            McpServerEntry {
                name: "alpha-stdio".to_string(),
                command: Some("npx -y @demo/mcp-server --token=hidden".to_string()),
                stdio_mode: None,
                modern_http: None,
                url: None,
                headers: BTreeMap::new(),
                supports_parallel_tool_calls: false,
                keepalive_interval: None,
            },
        ],
        ..GatewayConfig::default()
    };

    let chat = test_chat(cfg);
    let (conn, _rx) = test_conn();

    let status = chat
        .call(&conn, "mcp.servers.status", Value::Null)
        .await
        .unwrap();
    let raw = status.to_string();
    assert!(!raw.contains("demo-secret-val"));
    assert!(!raw.contains("tenant-secret"));
    assert!(!raw.contains("alice"));
    assert!(!raw.contains("demo@"));
    assert!(!raw.contains("key=leak"));
    assert!(!raw.contains("hidden"));

    assert_eq!(status["server_count"], 2);
    assert_eq!(status["servers"][0]["name"], "alpha-stdio");
    assert_eq!(status["servers"][0]["transport"], "stdio");
    assert_eq!(status["servers"][0]["endpoint"], "npx");
    assert_eq!(status["servers"][0]["header_count"], 0);
    assert_eq!(status["servers"][1]["name"], "zebra-http");
    assert_eq!(status["servers"][1]["transport"], "http");
    assert_eq!(
        status["servers"][1]["endpoint"],
        "https://mcp.example.test:8443/v1/sse"
    );
    assert_eq!(
        status["servers"][1]["header_names"],
        json!(["Authorization", "X-Tenant"])
    );
    assert_eq!(status["servers"][1]["header_count"], 2);
    assert_eq!(status["servers"][1]["headers_redacted"], true);
    assert_eq!(status["servers"][1]["supports_parallel_tool_calls"], true);
    assert_eq!(status["servers"][1]["keepalive_interval"], 30);

    assert_eq!(redact_endpoint_url("not a url"), "[invalid-url]");
}

#[test]
fn reply_save_failed_event_sanitizes_and_bounds_reason() {
    let ev = reply_save_failed_event("sess-1", "epoch-9", "disk\nfull\x1berror", true);
    assert_eq!(ev["jsonrpc"], "2.0");
    assert_eq!(ev["method"], "event");
    assert_eq!(ev["params"]["type"], "reply.save_failed");
    assert_eq!(ev["params"]["session_id"], "sess-1");
    assert_eq!(ev["params"]["replay_epoch"], "epoch-9");
    assert_eq!(ev["params"]["reason"], "disk full error");
    assert_eq!(ev["params"]["recoverable"], true);

    assert_eq!(sanitize_reason("   \t\n "), "reply persistence failed");
    let exact = "r".repeat(256);
    assert_eq!(sanitize_reason(&exact).len(), 256);
    let over = format!("{}é", "r".repeat(255));
    let bounded = sanitize_reason(&over);
    assert_eq!(bounded.len(), 255);
}
