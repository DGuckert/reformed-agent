//! Unit tests for `plugins.catalog.lookup`, `connectors.catalog`,
//! `connectors.list`, `mcp.servers.status`, and `reply_save_failed_event`.

use std::collections::BTreeMap;
use std::sync::Arc;

use hermes_config::{GatewayConfig, McpServerEntry, PlatformConfig};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use super::catalog_mcp_rpc::{redact_endpoint_url, reply_save_failed_event, sanitize_reason};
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
    let too_long = "x".repeat(129);
    for (folder, name) in [
        ("memory", "memory"),
        ("my.plugin", "custom_plugin"),
        ("disabled", "hidden"),
        ("empty", ""),
        ("overlong", too_long.as_str()),
        ("control", "bad\tname"),
    ] {
        let path = plugins_dir.join(folder);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("plugin.yaml"),
            format!("name: '{name}'\nversion: '1'\ndescription: demo\n"),
        )
        .unwrap();
    }
    std::fs::write(plugins_dir.join("disabled/.disabled"), "").unwrap();
    std::fs::create_dir_all(plugins_dir.join("incomplete")).unwrap();
    std::fs::write(plugins_dir.join("not_a_dir.txt"), "hi").unwrap();

    let cfg = GatewayConfig {
        home_dir: Some(home.path().to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    };
    let chat = test_chat(cfg);
    let (conn, _rx) = test_conn();

    // A fresh installation is empty. A broken root cannot yield a reliable total.
    let other = tempfile::tempdir().unwrap();
    let fresh = test_chat(GatewayConfig {
        home_dir: Some(other.path().to_string_lossy().into_owned()),
        ..GatewayConfig::default()
    });
    let installed = json!({"installed_only": true});
    let lookup = |params| fresh.call(&conn, "plugins.catalog.lookup", params);
    assert_eq!(lookup(installed.clone()).await.unwrap()["total"], 0);
    std::fs::write(other.path().join("plugins"), "not a directory").unwrap();
    assert_eq!(
        lookup(installed).await.unwrap_err(),
        (-32603, "Plugin discovery failed".into())
    );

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
    assert!(!ids.contains(&"incomplete"));
    assert!(!ids.contains(&"hidden"));
    assert!(!ids.contains(&"not_a_dir.txt"));
    assert!(!ids.contains(&too_long.as_str()));
    assert!(!ids.contains(&"bad\tname"));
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

    // A 128-byte manifest name is both visible and searchable at the limit.
    let path = plugins_dir.join("my.plugin/plugin.yaml");
    let name = "é".repeat(64);
    std::fs::write(
        &path,
        format!("name: {name}\nversion: '1'\ndescription: demo\n"),
    )
    .unwrap();
    let exact = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"query": name, "limit": 100, "installed_only": null}),
        )
        .await
        .unwrap();
    assert_eq!(exact["total"], 1);
    assert_eq!(exact["entries"][0]["id"], name);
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

    let req = super::Request {
        chat: Arc::clone(&chat),
        conn: test_conn().0,
        params: Default::default(),
    };
    let error = super::catalog_mcp_rpc::plugins_catalog_lookup(req, 1)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        (-32603, "Plugin directory entry limit exceeded".into())
    );
    std::fs::write(path, "name: my.plugin\nversion: '1'\ndescription: demo\n").unwrap();
    let dotted = chat
        .call(
            &conn,
            "plugins.catalog.lookup",
            json!({"query":"MY.PLUGIN", "installed_only":true}),
        )
        .await
        .unwrap();
    assert_eq!(dotted["entries"][0]["id"], "my.plugin");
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
            // Other adapters' credential keys do not configure Discord.
            extra: ["access_token", "auth_token", "long_lived_token", "secret"]
                .map(|key| (key.into(), json!("other-adapter")))
                .into(),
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
    assert_eq!(all_cat["total"], 21);
    let ids: Vec<_> = all_cat["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    for id in [
        "api_server",
        "bluebubbles",
        "dingtalk",
        "feishu",
        "qqbot",
        "sms",
        "wecom",
        "wecom_callback",
        "weixin",
    ] {
        assert!(ids.contains(&id));
    }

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
    let mut cfg = GatewayConfig::default();
    for (id, key) in [
        ("api_server", "auth_token"),
        ("homeassistant", "long_lived_token"),
        ("matrix", "access_token"),
        ("sms", "auth_token"),
        ("ntfy", "token"),
        ("webhook", "secret"),
    ] {
        let mut platform = PlatformConfig::default();
        platform.extra.insert(key.into(), json!("private-fixture"));
        cfg.platforms.insert(id.into(), platform);
    }
    let result = test_chat(cfg)
        .call(&conn, "connectors.list", Value::Null)
        .await
        .unwrap();
    for i in 0..5 {
        assert_eq!(result["connectors"][i]["has_token"], true);
        assert_eq!(result["connectors"][i]["has_webhook"], false);
    }
    assert_eq!(result["connectors"][5]["has_webhook"], true);
    assert!(!result.to_string().contains("private-fixture"));
}

#[tokio::test]
async fn mcp_servers_status_sorts_entries_and_redacts_headers_and_urls() {
    let mut headers = BTreeMap::new();
    headers.insert(
        "Authorization".to_string(),
        "Bearer demo-secret-val".to_string(),
    );
    headers.insert("X-Tenant".to_string(), "tenant-secret".to_string());

    let legacy = format!(
        "https://{}:{}@legacy.example.test/private-path?key=leak#frag",
        "alice", "demo"
    );
    let cfg = GatewayConfig {
        mcp_servers: vec![
            McpServerEntry {
                name: legacy.clone(),
                url: Some(legacy),
                ..McpServerEntry::default()
            },
            McpServerEntry {
                name: "token=hidden".into(),
                ..McpServerEntry::default()
            },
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

    assert!(!raw.contains("private-path"));
    assert!(!raw.contains("frag"));
    assert_eq!(status["server_count"], 4);
    assert_eq!(
        status["servers"][1]["name"],
        "https://legacy.example.test #2"
    );
    assert_eq!(
        status["servers"][1]["endpoint"],
        "https://legacy.example.test"
    );
    assert_eq!(status["servers"][2]["name"], "[redacted] #3");
    assert_eq!(status["servers"][0]["name"], "alpha-stdio");
    assert_eq!(status["servers"][0]["transport"], "stdio");
    assert_eq!(status["servers"][0]["endpoint"], "npx");
    assert_eq!(status["servers"][0]["header_count"], 0);
    assert_eq!(status["servers"][3]["name"], "zebra-http");
    assert_eq!(status["servers"][3]["transport"], "http");
    assert_eq!(
        status["servers"][3]["endpoint"],
        "https://mcp.example.test:8443"
    );
    assert_eq!(
        status["servers"][3]["header_names"],
        json!(["Authorization", "X-Tenant"])
    );
    assert_eq!(status["servers"][3]["header_count"], 2);
    assert_eq!(status["servers"][3]["headers_redacted"], true);
    assert_eq!(status["servers"][3]["supports_parallel_tool_calls"], true);
    assert_eq!(status["servers"][3]["keepalive_interval"], 30);

    assert_eq!(redact_endpoint_url("not a url"), "[invalid-url]");
    assert_eq!(
        redact_endpoint_url("ws://example.test/key"),
        "[invalid-url]"
    );
    let label = super::catalog_mcp_rpc::server_label;
    assert_ne!(
        label("https://example.test/a", 0),
        label("https://example.test/b", 1)
    );
}

#[tokio::test]
async fn mcp_status_omits_stdio_assignments_and_private_paths() {
    let mut cfg = GatewayConfig::default();
    for (name, command) in [
        ("assignment", "API_TOKEN=private-fixture npx server"),
        ("unix", "/home/private-fixture/bin/node server"),
        ("windows", r"C:\Users\private-fixture\node.exe server"),
    ] {
        cfg.mcp_servers.push(McpServerEntry {
            name: name.into(),
            command: Some(command.into()),
            ..McpServerEntry::default()
        });
    }
    let (conn, _rx) = test_conn();
    let status = test_chat(cfg)
        .call(&conn, "mcp.servers.status", Value::Null)
        .await
        .unwrap();
    assert_eq!(status["server_count"], 3);
    assert!(!status.to_string().contains("private-fixture"));
    for server in status["servers"].as_array().unwrap() {
        assert_eq!(server["endpoint"], Value::Null);
    }
}

#[tokio::test]
async fn cancelled_discovery_has_a_stable_rpc_error() {
    let task = tokio::spawn(std::future::pending::<()>());
    task.abort();
    let error = super::catalog_mcp_rpc::discovery_failure(task.await.unwrap_err());
    assert_eq!(error, (-32603, "Plugin discovery failed".into()));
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
