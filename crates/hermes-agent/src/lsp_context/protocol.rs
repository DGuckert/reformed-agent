//! JSON-RPC 2.0 and LSP protocol value types and response parsers.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// JSON-RPC method not found error code.
pub const METHOD_NOT_FOUND: i64 = -32601;

/// Errors returned by the LSP client and URI confinement checks.
#[derive(Debug, thiserror::Error)]
pub enum LspError {
    #[error("invalid LSP command specification: {0}")]
    InvalidSpec(String),
    #[error("LSP path escapes workspace root: {0}")]
    WorkspaceBoundary(String),
    #[error("failed to spawn LSP server: {0}")]
    Spawn(String),
    #[error("LSP transport error: {0}")]
    Transport(String),
    #[error("LSP request `{method}` timed out after {timeout:?}")]
    Timeout { method: String, timeout: Duration },
    #[error("LSP server error {code}: {message}")]
    Remote { code: i64, message: String },
}

/// JSON-RPC error object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

/// JSON-RPC response object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcResponse {
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

/// Classified JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcMessage {
    Request {
        id: Value,
        method: String,
        params: Value,
    },
    Notification {
        method: String,
        params: Value,
    },
    Response {
        id: Value,
        response: RpcResponse,
    },
    Invalid,
}

/// Build a JSON-RPC 2.0 request payload.
pub fn make_request(id: i64, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

/// Build a JSON-RPC 2.0 notification payload.
pub fn make_notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// Build a JSON-RPC 2.0 success response payload.
pub fn make_response_ok(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Build a JSON-RPC 2.0 error response payload.
pub fn make_response_err(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message}
    })
}

/// Classify a decoded JSON value into a JSON-RPC request, notification, response, or invalid.
pub fn classify(msg: &Value) -> RpcMessage {
    let Some(obj) = msg.as_object() else {
        return RpcMessage::Invalid;
    };
    let method = obj.get("method").and_then(Value::as_str);
    let id = obj.get("id").cloned();
    match (method, id) {
        (Some(m), Some(id)) => RpcMessage::Request {
            id,
            method: m.to_string(),
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        },
        (Some(m), None) => RpcMessage::Notification {
            method: m.to_string(),
            params: obj.get("params").cloned().unwrap_or(Value::Null),
        },
        (None, Some(id)) => RpcMessage::Response {
            id: id.clone(),
            response: RpcResponse {
                id,
                result: obj.get("result").cloned(),
                error: obj
                    .get("error")
                    .and_then(|v| serde_json::from_value::<RpcError>(v.clone()).ok()),
            },
        },
        (None, None) => RpcMessage::Invalid,
    }
}

/// Zero-based LSP position (`character` is UTF-16 code units).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

/// LSP text range.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// Normalized LSP location returned by `definition` and `references`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Location {
    pub uri: String,
    pub range: Range,
}

/// Normalized LSP diagnostic entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub range: Range,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub message: String,
}

impl Diagnostic {
    /// Human-readable severity label per LSP specification (1=error..4=hint).
    pub fn severity_label(&self) -> &'static str {
        match self.severity {
            Some(1) => "error",
            Some(2) => "warning",
            Some(3) => "info",
            Some(4) => "hint",
            _ => "diagnostic",
        }
    }
}

/// Normalized `textDocument/hover` result.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HoverResult {
    pub contents: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Range>,
}

/// Supported high-level LSP actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspAction {
    Diagnostics,
    Definition,
    References,
    Hover,
}

impl LspAction {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "diagnostics" => Some(Self::Diagnostics),
            "definition" => Some(Self::Definition),
            "references" => Some(Self::References),
            "hover" => Some(Self::Hover),
            _ => None,
        }
    }
}

fn parse_one_location(value: &Value) -> Option<Location> {
    if let Ok(loc) = serde_json::from_value::<Location>(value.clone()) {
        return Some(loc);
    }
    let uri = value.get("targetUri").and_then(Value::as_str)?;
    let range_val = value
        .get("targetSelectionRange")
        .or_else(|| value.get("targetRange"))?;
    let range = serde_json::from_value::<Range>(range_val.clone()).ok()?;
    Some(Location {
        uri: uri.to_string(),
        range,
    })
}

/// Parse `Location | Location[] | LocationLink[] | null` from definition/references responses.
pub fn parse_locations(value: &Value) -> Vec<Location> {
    match value {
        Value::Array(items) => items.iter().filter_map(parse_one_location).collect(),
        Value::Object(_) => parse_one_location(value).into_iter().collect(),
        _ => Vec::new(),
    }
}

fn format_marked_string(value: &Value) -> Option<String> {
    if let Some(s) = value.as_str() {
        return (!s.trim().is_empty()).then(|| s.to_string());
    }
    let text = value.get("value").and_then(Value::as_str)?;
    if text.trim().is_empty() {
        return None;
    }
    match value.get("language").and_then(Value::as_str) {
        Some(lang) if !lang.trim().is_empty() => Some(format!("```{lang}\n{text}\n```")),
        _ => Some(text.to_string()),
    }
}

/// Parse a `textDocument/hover` response into normalized markdown/plain text.
pub fn parse_hover(value: &Value) -> Option<HoverResult> {
    let contents_val = value.get("contents")?;
    let contents = match contents_val {
        Value::Array(items) => items
            .iter()
            .filter_map(format_marked_string)
            .collect::<Vec<_>>()
            .join("\n\n"),
        other => format_marked_string(other).unwrap_or_default(),
    };
    if contents.trim().is_empty() {
        return None;
    }
    let range = value
        .get("range")
        .and_then(|r| serde_json::from_value::<Range>(r.clone()).ok());
    Some(HoverResult { contents, range })
}

fn parse_one_diagnostic(value: &Value) -> Option<Diagnostic> {
    let range = serde_json::from_value::<Range>(value.get("range")?.clone()).ok()?;
    let message = value.get("message")?.as_str()?.to_string();
    let severity = value
        .get("severity")
        .and_then(Value::as_u64)
        .and_then(|s| u8::try_from(s).ok());
    let code = value.get("code").and_then(|c| match c {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    });
    let source = value
        .get("source")
        .and_then(Value::as_str)
        .map(str::to_string);
    Some(Diagnostic {
        range,
        severity,
        code,
        source,
        message,
    })
}

/// Parse diagnostics from either a `diagnostics` array or a pull-diagnostics report.
pub fn parse_diagnostics(value: &Value) -> Vec<Diagnostic> {
    let items = value
        .as_array()
        .or_else(|| value.get("diagnostics").and_then(Value::as_array))
        .or_else(|| value.get("items").and_then(Value::as_array));
    items
        .map(|arr| arr.iter().filter_map(parse_one_diagnostic).collect())
        .unwrap_or_default()
}
