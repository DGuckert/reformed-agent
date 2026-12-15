//! Bounded read-only RPCs for plugin catalog lookup (`plugins.catalog.lookup`),
//! connector inventory (`connectors.catalog`, `connectors.list`), MCP server
//! status (`mcp.servers.status`), and the structured `reply.save_failed` event.

use std::collections::BTreeMap;
use std::path::Path;

use hermes_config::{McpServerEntry, PlatformConfig};
use serde_json::{json, Map, Value};

use super::{ready, Handler, Request, RpcError, INVALID_PARAMS};

const MAX_QUERY_LEN: usize = 128;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;
const MAX_REASON_LEN: usize = 256;

/// Methods served by this area.
pub(super) const METHODS: &[(&str, Handler)] = &[
    ("plugins.catalog.lookup", |r| {
        ready(plugins_catalog_lookup(&r))
    }),
    ("connectors.catalog", |r| ready(connectors_catalog(&r))),
    ("connectors.list", |r| ready(connectors_list(&r))),
    ("mcp.servers.status", |r| ready(mcp_servers_status(&r))),
];

const PLUGIN_CATALOG: &[(&str, &str, &str, &str)] = &[
    (
        "browser",
        "Browser Automation",
        "web",
        "Headless browser navigation and page inspection",
    ),
    (
        "cron",
        "Scheduled Jobs",
        "automation",
        "Recurring and one-shot background job scheduling",
    ),
    (
        "mcp",
        "MCP Bridge",
        "integration",
        "Model Context Protocol stdio and HTTP tool servers",
    ),
    (
        "memory",
        "Long-Term Memory",
        "memory",
        "Persistent cross-session memory notes and recall",
    ),
    (
        "skills",
        "Skills Library",
        "skills",
        "Local and community reusable agent skills",
    ),
    (
        "terminal",
        "Host Terminal",
        "execution",
        "Scoped shell command execution and PTY sessions",
    ),
    (
        "vision",
        "Vision Analysis",
        "media",
        "Image inspection and visual document understanding",
    ),
    (
        "web",
        "Web Search",
        "web",
        "Web search and public document extraction",
    ),
];

const CONNECTOR_CATALOG: &[(&str, &str, &str)] = &[
    ("discord", "Discord", "messaging"),
    ("email", "Email", "messaging"),
    ("homeassistant", "Home Assistant", "automation"),
    ("matrix", "Matrix", "messaging"),
    ("mattermost", "Mattermost", "messaging"),
    ("ntfy", "ntfy", "notifications"),
    ("signal", "Signal", "messaging"),
    ("slack", "Slack", "messaging"),
    ("teams", "Microsoft Teams", "messaging"),
    ("telegram", "Telegram", "messaging"),
    ("webhook", "Webhook", "automation"),
    ("whatsapp", "WhatsApp", "messaging"),
];

fn invalid(msg: impl Into<String>) -> RpcError {
    (INVALID_PARAMS, msg.into())
}

pub(super) fn parse_query(params: &Map<String, Value>) -> Result<String, RpcError> {
    let Some(val) = params.get("query") else {
        return Ok(String::new());
    };
    if val.is_null() {
        return Ok(String::new());
    }
    let Some(raw) = val.as_str() else {
        return Err(invalid("query must be a string"));
    };
    let trimmed = raw.trim();
    if trimmed.len() > MAX_QUERY_LEN || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(invalid(
            "query must be <= 128 bytes without control characters",
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

fn parse_limit(params: &Map<String, Value>) -> Result<usize, RpcError> {
    let Some(val) = params.get("limit") else {
        return Ok(DEFAULT_LIMIT);
    };
    if val.is_null() {
        return Ok(DEFAULT_LIMIT);
    }
    let Some(raw) = val.as_u64() else {
        return Err(invalid("limit must be a positive integer"));
    };
    if raw == 0 || raw > MAX_LIMIT as u64 {
        return Err(invalid("limit must be within 1..=100"));
    }
    Ok(raw as usize)
}

fn parse_bool_flag(params: &Map<String, Value>, key: &str) -> Result<bool, RpcError> {
    let Some(val) = params.get(key) else {
        return Ok(false);
    };
    if val.is_null() {
        return Ok(false);
    }
    val.as_bool()
        .ok_or_else(|| invalid(format!("{key} must be a boolean")))
}

pub(super) fn is_plugin_slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn installed_plugins(home: &Path) -> Vec<String> {
    std::fs::read_dir(home.join("plugins"))
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta = std::fs::symlink_metadata(entry.path()).ok()?;
            if !meta.file_type().is_dir() {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            is_plugin_slug(&name).then_some(name)
        })
        .collect()
}

struct PluginRow {
    id: String,
    title: String,
    category: String,
    description: String,
    installed: bool,
    builtin: bool,
}

fn plugins_catalog_lookup(req: &Request) -> Result<Value, RpcError> {
    let query = parse_query(&req.params)?;
    let limit = parse_limit(&req.params)?;
    let installed_only = parse_bool_flag(&req.params, "installed_only")?;

    let mut rows: BTreeMap<String, PluginRow> = BTreeMap::new();
    for &(id, title, category, description) in PLUGIN_CATALOG {
        rows.insert(
            id.to_string(),
            PluginRow {
                id: id.to_string(),
                title: title.to_string(),
                category: category.to_string(),
                description: description.to_string(),
                installed: false,
                builtin: true,
            },
        );
    }
    for name in installed_plugins(&req.chat.home) {
        rows.entry(name.clone())
            .and_modify(|row| row.installed = true)
            .or_insert(PluginRow {
                id: name.clone(),
                title: name,
                category: "local".to_string(),
                description: "Locally installed plugin".to_string(),
                installed: true,
                builtin: false,
            });
    }

    let matched: Vec<Value> = rows
        .into_values()
        .filter(|row| !installed_only || row.installed)
        .filter(|row| {
            query.is_empty()
                || row.id.to_ascii_lowercase().contains(&query)
                || row.title.to_ascii_lowercase().contains(&query)
                || row.category.to_ascii_lowercase().contains(&query)
                || row.description.to_ascii_lowercase().contains(&query)
        })
        .map(|row| {
            json!({
                "id": row.id,
                "title": row.title,
                "category": row.category,
                "description": row.description,
                "installed": row.installed,
                "builtin": row.builtin,
            })
        })
        .collect();

    let total = matched.len();
    let truncated = total > limit;
    let entries: Vec<Value> = matched.into_iter().take(limit).collect();
    Ok(json!({
        "query": query,
        "total": total,
        "truncated": truncated,
        "entries": entries,
    }))
}

fn connectors_catalog(req: &Request) -> Result<Value, RpcError> {
    let query = parse_query(&req.params)?;
    let entries: Vec<Value> = CONNECTOR_CATALOG
        .iter()
        .filter(|&&(id, name, cat)| {
            query.is_empty()
                || id.contains(&query)
                || name.to_ascii_lowercase().contains(&query)
                || cat.contains(&query)
        })
        .map(|&(id, display_name, category)| {
            let cfg = req.chat.config.platforms.get(id);
            json!({
                "id": id,
                "display_name": display_name,
                "category": category,
                "configured": cfg.is_some(),
                "enabled": cfg.is_some_and(|c| c.enabled),
            })
        })
        .collect();
    Ok(json!({
        "query": query,
        "total": entries.len(),
        "entries": entries,
    }))
}

fn connector_policy_row(id: &str, cfg: &PlatformConfig) -> Value {
    json!({
        "id": id,
        "enabled": cfg.enabled,
        "has_token": cfg.token.as_deref().is_some_and(|t| !t.trim().is_empty()),
        "has_webhook": cfg.webhook_url.as_deref().is_some_and(|u| !u.trim().is_empty()),
        "require_mention": cfg.require_mention,
        "group_sessions_per_user": cfg.group_sessions_per_user,
        "unauthorized_dm_behavior": format!("{:?}", cfg.unauthorized_dm_behavior).to_ascii_lowercase(),
    })
}

fn connectors_list(req: &Request) -> Result<Value, RpcError> {
    let sorted: BTreeMap<&str, &PlatformConfig> = req
        .chat
        .config
        .platforms
        .iter()
        .map(|(k, v)| (k.as_str(), v))
        .collect();
    let entries: Vec<Value> = sorted
        .into_iter()
        .map(|(id, cfg)| connector_policy_row(id, cfg))
        .collect();
    Ok(json!({
        "count": entries.len(),
        "connectors": entries,
    }))
}

pub(super) fn redact_endpoint_url(raw: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(raw.trim()) else {
        return "[invalid-url]".to_string();
    };
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    parsed.to_string()
}

fn mcp_server_row(entry: &McpServerEntry) -> Value {
    let (transport, endpoint) = match entry.url.as_deref() {
        Some(raw_url) => ("http", Some(redact_endpoint_url(raw_url))),
        None => (
            "stdio",
            entry
                .command
                .as_deref()
                .and_then(|cmd| cmd.split_whitespace().next())
                .map(str::to_string),
        ),
    };
    let header_names: Vec<&str> = entry.headers.keys().map(String::as_str).collect();
    json!({
        "name": entry.name,
        "transport": transport,
        "endpoint": endpoint,
        "header_names": header_names,
        "header_count": entry.headers.len(),
        "headers_redacted": true,
        "supports_parallel_tool_calls": entry.supports_parallel_tool_calls,
        "keepalive_interval": entry.keepalive_interval,
    })
}

fn mcp_servers_status(req: &Request) -> Result<Value, RpcError> {
    let mut entries: Vec<&McpServerEntry> = req.chat.config.mcp_servers.iter().collect();
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let servers: Vec<Value> = entries.into_iter().map(mcp_server_row).collect();
    Ok(json!({
        "tool_mode": format!("{:?}", req.chat.config.mcp_tool_mode).to_ascii_lowercase(),
        "server_count": servers.len(),
        "servers": servers,
    }))
}

pub(super) fn sanitize_reason(reason: &str) -> String {
    let cleaned: String = reason
        .chars()
        .map(|c| if c.is_ascii_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "reply persistence failed".to_string();
    }
    let mut end = trimmed.len().min(MAX_REASON_LEN);
    while !trimmed.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    trimmed[..end].trim_end().to_string()
}

/// Builds a structured JSON-RPC 2.0 `reply.save_failed` event frame for clients
/// when a streamed assistant reply cannot be persisted to storage.
#[allow(
    dead_code,
    reason = "wired for desktop replay/persistence error callers"
)]
pub(crate) fn reply_save_failed_event(
    session_id: &str,
    replay_epoch: &str,
    reason: &str,
    recoverable: bool,
) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "event",
        "params": {
            "type": "reply.save_failed",
            "session_id": session_id,
            "replay_epoch": replay_epoch,
            "reason": sanitize_reason(reason),
            "recoverable": recoverable,
        }
    })
}
