//! `ToolHandler` and context-injection integration for real LSP actions.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{JsonSchema, ToolCall, ToolError, ToolHandler, ToolResult, ToolSchema};
use serde_json::{json, Value};

use crate::code_index::CodeIndex;

use super::client::LspClient;
use super::protocol::{Diagnostic, HoverResult, LspAction, LspError};
use super::{build_lsp_context_note, parse_path_arg, truncate, LspContextConfig};

/// Agent tool exposing workspace-confined LSP `diagnostics`, `definition`, `references`, and `hover`.
pub struct LspTool {
    client: Arc<LspClient>,
}

impl LspTool {
    /// Wrap an initialized [`LspClient`] as a [`ToolHandler`].
    pub fn new(client: Arc<LspClient>) -> Self {
        Self { client }
    }

    async fn dispatch_action(
        &self,
        action: LspAction,
        path: &Path,
        uri: &str,
        args: &Value,
    ) -> Result<Value, ToolError> {
        let display = path.display().to_string();
        match action {
            LspAction::Diagnostics => {
                let diags = self.client.diagnostics(uri).await.map_err(map_lsp_error)?;
                Ok(json!({
                    "action": "diagnostics", "path": display, "uri": uri,
                    "count": diags.len(), "diagnostics": diags,
                }))
            }
            LspAction::Definition => {
                let (line, character) = require_position(args)?;
                let locs = self
                    .client
                    .definition(uri, line, character)
                    .await
                    .map_err(map_lsp_error)?;
                Ok(location_payload("definition", &display, uri, locs))
            }
            LspAction::References => {
                let (line, character) = require_position(args)?;
                let include_decl = args
                    .get("include_declaration")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let locs = self
                    .client
                    .references(uri, line, character, include_decl)
                    .await
                    .map_err(map_lsp_error)?;
                Ok(location_payload("references", &display, uri, locs))
            }
            LspAction::Hover => {
                let (line, character) = require_position(args)?;
                let hover = self
                    .client
                    .hover(uri, line, character)
                    .await
                    .map_err(map_lsp_error)?;
                Ok(json!({
                    "action": "hover", "path": display, "uri": uri, "hover": hover,
                }))
            }
        }
    }
}

fn location_payload(
    action: &str,
    display: &str,
    uri: &str,
    locs: Vec<super::protocol::Location>,
) -> Value {
    json!({
        "action": action, "path": display, "uri": uri,
        "count": locs.len(), "locations": locs,
    })
}

fn require_position(args: &Value) -> Result<(u32, u32), ToolError> {
    Ok((
        require_u32_arg(args, "line")?,
        require_u32_arg(args, "character")?,
    ))
}

fn require_u32_arg(args: &Value, key: &str) -> Result<u32, ToolError> {
    let raw = args
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| ToolError::InvalidParams(format!("missing integer argument `{key}`")))?;
    u32::try_from(raw)
        .map_err(|_| ToolError::InvalidParams(format!("argument `{key}` exceeds u32 range")))
}

fn map_lsp_error(err: LspError) -> ToolError {
    match err {
        LspError::WorkspaceBoundary(msg) | LspError::InvalidSpec(msg) => {
            ToolError::InvalidParams(msg)
        }
        LspError::Timeout { method, timeout } => ToolError::Timeout(format!(
            "LSP request `{method}` timed out after {timeout:?}"
        )),
        other => ToolError::ExecutionFailed(other.to_string()),
    }
}

#[async_trait]
impl ToolHandler for LspTool {
    fn schema(&self) -> ToolSchema {
        let params = json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["diagnostics", "definition", "references", "hover"],
                    "description": "LSP query to run."
                },
                "path": {
                    "type": "string",
                    "description": "Workspace-confined file path or file:// URI."
                },
                "line": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Zero-based line number (required for definition, references, hover)."
                },
                "character": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Zero-based UTF-16 character offset (required for definition, references, hover)."
                },
                "include_declaration": {
                    "type": "boolean",
                    "description": "Include declaration in references (default: true)."
                }
            },
            "required": ["action", "path"]
        });
        let schema = serde_json::from_value(params).unwrap_or(JsonSchema {
            schema_type: None,
            properties: None,
            required: None,
            additional_properties: None,
            defs: None,
        });
        ToolSchema::new(
            "lsp",
            "Query a workspace-confined language server for diagnostics, definition, references, or hover.",
            schema,
        )
    }

    async fn execute(&self, args: Value) -> Result<String, ToolError> {
        let action_raw = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidParams("missing string argument `action`".into()))?;
        let action = LspAction::parse(action_raw).ok_or_else(|| {
            ToolError::InvalidParams(format!(
                "unsupported LSP action `{action_raw}` (expected diagnostics, definition, references, or hover)"
            ))
        })?;
        let target = args
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidParams("missing string argument `path`".into()))?;
        let (path, uri) = self
            .client
            .policy()
            .resolve_target(target)
            .map_err(map_lsp_error)?;
        let payload = self.dispatch_action(action, &path, &uri, &args).await?;
        Ok(payload.to_string())
    }
}

/// Format live LSP diagnostics for context injection.
pub fn format_lsp_diagnostics_section(path: &Path, diagnostics: &[Diagnostic]) -> String {
    let mut block = format!("- Diagnostics [{}]\n", path.display());
    if diagnostics.is_empty() {
        block.push_str("  - lsp: ok (0 diagnostics)\n");
        return block;
    }
    for diag in diagnostics.iter().take(10) {
        let line = diag.range.start.line.saturating_add(1);
        let col = diag.range.start.character.saturating_add(1);
        block.push_str(&format!(
            "  - {} ({line}:{col}): {}\n",
            diag.severity_label(),
            truncate(diag.message.trim(), 160)
        ));
    }
    block
}

/// Format a live LSP hover response for context injection.
pub fn format_lsp_hover_section(path: &Path, hover: &HoverResult) -> String {
    format!(
        "- Hover [{}]\n  - {}\n",
        path.display(),
        truncate(hover.contents.trim(), 240)
    )
}

async fn live_section_for_call(
    call: &ToolCall,
    args: &Value,
    path: &Path,
    cfg: &LspContextConfig,
    client: &LspClient,
) -> Option<String> {
    let raw = path.to_str()?;
    match call.function.name.as_str() {
        "write_file" | "patch_file" | "edit_file" if cfg.diagnostics_on_write => client
            .diagnostics(raw)
            .await
            .ok()
            .map(|diags| format_lsp_diagnostics_section(path, &diags)),
        "read_file" if cfg.hover_on_read => {
            let line = args
                .get("offset")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v.saturating_sub(1)).ok())
                .unwrap_or(0);
            client
                .hover(raw, line, 0)
                .await
                .ok()
                .flatten()
                .map(|hover| format_lsp_hover_section(path, &hover))
        }
        _ => None,
    }
}

/// Build an LSP context block backed by a live [`LspClient`] for workspace-confined
/// files, falling back to the local heuristic index when no live LSP data is produced.
pub async fn build_lsp_context_note_with_client(
    tool_calls: &[ToolCall],
    results: &[ToolResult],
    code_index: &mut CodeIndex,
    cfg: &LspContextConfig,
    client: &LspClient,
) -> Option<String> {
    if !cfg.enabled {
        return None;
    }
    let mut touched = BTreeSet::<PathBuf>::new();
    let mut sections = Vec::<String>::new();
    let mut has_live = false;
    for result in results.iter().filter(|r| !r.is_error) {
        let Some(call) = tool_calls.iter().find(|tc| tc.id == result.tool_call_id) else {
            continue;
        };
        let Ok(args) = serde_json::from_str::<Value>(&call.function.arguments) else {
            continue;
        };
        let Some(path) = parse_path_arg(&args) else {
            continue;
        };
        touched.insert(path.clone());
        if let Some(section) = live_section_for_call(call, &args, &path, cfg, client).await {
            has_live = true;
            sections.push(section);
        }
        if cfg.references_on_rename && call.function.name == "patch_file" {
            if let Some(refs) = super::build_reference_section(code_index, &args, cfg) {
                sections.push(refs);
            }
        }
    }
    if !has_live {
        return build_lsp_context_note(tool_calls, results, code_index, cfg);
    }
    if !touched.is_empty() {
        code_index.refresh_paths(touched);
    }
    let mut out = String::from("## LSP Context Injection\n");
    for section in sections {
        out.push_str(&section);
    }
    Some(truncate(&out, cfg.max_chars))
}
