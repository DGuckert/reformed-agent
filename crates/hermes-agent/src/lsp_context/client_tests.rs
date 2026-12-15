use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use hermes_core::{FunctionCall, ToolCall, ToolError, ToolHandler, ToolResult};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::code_index::{CodeIndex, CodeIndexConfig};

use super::client::{LspClient, LspClientConfig};
use super::framing::{write_frame, Frame, FrameReader};
use super::protocol::{
    classify, make_notification, make_request, make_response_err, make_response_ok, LspError,
    RpcMessage,
};
use super::tool::{build_lsp_context_note_with_client, format_lsp_diagnostics_section, LspTool};
use super::transport::LspCommandSpec;
use super::LspContextConfig;

#[derive(Clone, Default)]
struct MockServerOpts {
    pull_diagnostics: bool,
    stall_hover: bool,
    error_references: bool,
    external_def_uri: Option<String>,
    saw_cancel: Arc<AtomicBool>,
    saw_shutdown: Arc<AtomicBool>,
    server_req_replied: Arc<AtomicUsize>,
}

async fn send_json<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) {
    let bytes = serde_json::to_vec(value).expect("encode json");
    let _ = write_frame(writer, &bytes).await;
}

fn spawn_mock_lsp<R, W>(
    reader: R,
    mut writer: W,
    opts: MockServerOpts,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut frames = FrameReader::new(reader);
        while let Ok(Frame::Body(body)) = frames.read_frame().await {
            let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
                continue;
            };
            match classify(&msg) {
                RpcMessage::Request { id, method, params } => {
                    if !handle_mock_request(&mut writer, id, &method, &params, &opts).await {
                        break;
                    }
                }
                RpcMessage::Notification { method, params } => {
                    handle_mock_notification(&mut writer, &method, &params, &opts).await;
                    if method == "exit" {
                        break;
                    }
                }
                RpcMessage::Response { .. } => {
                    opts.server_req_replied.fetch_add(1, Ordering::SeqCst);
                }
                RpcMessage::Invalid => {}
            }
        }
    })
}

async fn handle_mock_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: Value,
    method: &str,
    params: &Value,
    opts: &MockServerOpts,
) -> bool {
    let uri = params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or("file:///unknown");
    match method {
        "initialize" => {
            let caps = if opts.pull_diagnostics {
                json!({"diagnosticProvider": {"interFileDependencies": false}})
            } else {
                json!({})
            };
            // Also exercise malformed-frame resilience + server-initiated requests.
            let _ = tokio::io::AsyncWriteExt::write_all(writer, b"BadHeader\r\n\r\n").await;
            send_json(
                writer,
                &make_request(100, "workspace/configuration", json!({})),
            )
            .await;
            send_json(
                writer,
                &make_request(101, "client/registerCapability", json!({})),
            )
            .await;
            send_json(writer, &make_request(102, "custom/unknown", json!({}))).await;
            send_json(writer, &make_response_ok(id, json!({"capabilities": caps}))).await;
        }
        "textDocument/diagnostic" => {
            send_json(
                writer,
                &make_response_ok(
                    id,
                    json!({"kind": "full", "items": [{
                        "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                        "severity": 2,
                        "message": "pull warning"
                    }]}),
                ),
            )
            .await;
        }
        "textDocument/definition" => {
            let mut locs = vec![json!({
                "uri": uri,
                "range": {"start": {"line": 0, "character": 4}, "end": {"line": 0, "character": 10}}
            })];
            if let Some(ext) = &opts.external_def_uri {
                locs.push(json!({
                    "uri": ext,
                    "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}
                }));
            }
            send_json(writer, &make_response_ok(id, Value::Array(locs))).await;
        }
        "textDocument/references" => {
            if opts.error_references {
                send_json(writer, &make_response_err(id, -32603, "ref failure")).await;
            } else {
                send_json(
                    writer,
                    &make_response_ok(
                        id,
                        json!([{
                            "uri": uri,
                            "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 6}}
                        }]),
                    ),
                )
                .await;
            }
        }
        "textDocument/hover" => {
            if !opts.stall_hover {
                send_json(
                    writer,
                    &make_response_ok(
                        id,
                        json!({"contents": {"kind": "markdown", "value": "fn target() -> i32"}}),
                    ),
                )
                .await;
            }
        }
        "shutdown" => {
            opts.saw_shutdown.store(true, Ordering::SeqCst);
            send_json(writer, &make_response_ok(id, Value::Null)).await;
        }
        _ => send_json(writer, &make_response_err(id, -32601, "unknown")).await,
    }
    true
}

async fn handle_mock_notification<W: AsyncWrite + Unpin>(
    writer: &mut W,
    method: &str,
    params: &Value,
    opts: &MockServerOpts,
) {
    match method {
        "textDocument/didOpen" | "textDocument/didChange" if !opts.pull_diagnostics => {
            if let Some(uri) = params.pointer("/textDocument/uri").and_then(Value::as_str) {
                let text = params
                    .pointer("/textDocument/text")
                    .or_else(|| params.pointer("/contentChanges/0/text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let msg = if text.contains("BROKEN") {
                    "syntax error"
                } else {
                    "unused helper"
                };
                send_json(
                    writer,
                    &make_notification(
                        "textDocument/publishDiagnostics",
                        json!({
                            "uri": uri,
                            "diagnostics": [{
                                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 3}},
                                "severity": 1,
                                "message": msg
                            }]
                        }),
                    ),
                )
                .await;
            }
        }
        "$/cancelRequest" => opts.saw_cancel.store(true, Ordering::SeqCst),
        _ => {}
    }
}

async fn connect_mock(
    workspace: &std::path::Path,
    opts: MockServerOpts,
) -> (Arc<LspClient>, tokio::task::JoinHandle<()>) {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let server = spawn_mock_lsp(server_r, server_w, opts);
    let mut cfg = LspClientConfig::new(workspace);
    cfg.request_timeout = Duration::from_millis(250);
    cfg.shutdown_timeout = Duration::from_millis(250);
    cfg.diagnostics_wait = Duration::from_millis(250);
    let client = LspClient::connect_io(client_r, client_w, cfg)
        .await
        .expect("connect mock lsp");
    (Arc::new(client), server)
}

#[tokio::test]
async fn lsp_client_and_tool_execute_all_four_actions_with_confinement() {
    let outer = tempfile::tempdir().expect("outer");
    let ws = outer.path().join("repo");
    std::fs::create_dir_all(&ws).expect("ws");
    let file = ws.join("main.rs");
    std::fs::write(&file, "fn target() -> i32 { 1 }\nlet _ = target();\n").expect("write");
    let outside = outer.path().join("escape.rs");
    std::fs::write(&outside, "fn secret() {}\n").expect("write outside");

    let opts = MockServerOpts {
        external_def_uri: Some(url::Url::from_file_path(&outside).unwrap().into()),
        ..Default::default()
    };
    let (client, server) = connect_mock(&ws, opts.clone()).await;

    // Diagnostics (push), definition (filters out external URI!), references, hover via LspTool.
    let tool = LspTool::new(Arc::clone(&client));
    assert_eq!(tool.schema().name, "lsp");

    let diag_out: Value = serde_json::from_str(
        &tool
            .execute(json!({"action": "diagnostics", "path": "main.rs"}))
            .await
            .expect("diagnostics"),
    )
    .unwrap();
    assert_eq!(diag_out["count"], 1);
    assert_eq!(diag_out["diagnostics"][0]["message"], "unused helper");
    // Second call hits cached diagnostics without re-opening.
    assert_eq!(client.diagnostics("main.rs").await.unwrap().len(), 1);

    // Disk edit triggers didChange and refreshes diagnostics.
    std::fs::write(&file, "BROKEN fn target(\n").expect("edit");
    let updated = client.diagnostics("main.rs").await.unwrap();
    assert_eq!(updated[0].message, "syntax error");
    client
        .notify_change("main.rs", "fn target() -> i32 { 2 }\n")
        .await
        .unwrap();
    client
        .notify_change("main.rs", "fn target() -> i32 { 2 }\n")
        .await
        .unwrap();

    let def_out: Value = serde_json::from_str(
        &tool
            .execute(json!({"action": "definition", "path": "main.rs", "line": 1, "character": 8}))
            .await
            .expect("definition"),
    )
    .unwrap();
    assert_eq!(
        def_out["count"], 1,
        "external definition URI must be filtered out"
    );

    let ref_out: Value = serde_json::from_str(
        &tool
            .execute(json!({
                "action": "references", "path": "main.rs", "line": 0, "character": 4,
                "include_declaration": false
            }))
            .await
            .expect("references"),
    )
    .unwrap();
    assert_eq!(ref_out["count"], 1);

    let hover_out: Value = serde_json::from_str(
        &tool
            .execute(json!({"action": "hover", "path": "main.rs", "line": 0, "character": 4}))
            .await
            .expect("hover"),
    )
    .unwrap();
    assert_eq!(hover_out["hover"]["contents"], "fn target() -> i32");

    // Invalid tool arguments & workspace escape rejection.
    for bad in [
        json!({}),
        json!({"action": "bad", "path": "main.rs"}),
        json!({"action": "diagnostics"}),
        json!({"action": "diagnostics", "path": "../escape.rs"}),
        json!({"action": "hover", "path": "main.rs"}),
        json!({"action": "hover", "path": "main.rs", "line": u64::MAX, "character": 0}),
    ] {
        assert!(matches!(
            tool.execute(bad).await,
            Err(ToolError::InvalidParams(_))
        ));
    }

    assert!(opts.server_req_replied.load(Ordering::SeqCst) >= 3);
    assert!(client.stderr_lines().is_empty());
    client.shutdown().await.expect("shutdown");
    client.shutdown().await.expect("idempotent shutdown");
    assert!(opts.saw_shutdown.load(Ordering::SeqCst));
    server.await.expect("server exited cleanly");
}

#[tokio::test]
async fn lsp_pull_diagnostics_timeout_remote_error_and_context_note() {
    let dir = tempfile::tempdir().expect("ws");
    let file = dir.path().join("app.rs");
    std::fs::write(&file, "fn main() {}\n").expect("write");

    let opts = MockServerOpts {
        pull_diagnostics: true,
        stall_hover: true,
        error_references: true,
        ..Default::default()
    };
    let (client, server) = connect_mock(dir.path(), opts.clone()).await;

    let diags = client
        .diagnostics("app.rs")
        .await
        .expect("pull diagnostics");
    assert_eq!(diags[0].message, "pull warning");
    assert!(format_lsp_diagnostics_section(&file, &[]).contains("0 diagnostics"));

    // Timeout sends $/cancelRequest and returns ToolError::Timeout via LspTool.
    let tool = LspTool::new(Arc::clone(&client));
    let tool_timeout = tool
        .execute(json!({"action": "hover", "path": "app.rs", "line": 0, "character": 0}))
        .await
        .expect_err("hover timeout");
    assert!(
        matches!(tool_timeout, ToolError::Timeout(_)),
        "{tool_timeout}"
    );
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(opts.saw_cancel.load(Ordering::SeqCst));

    // Remote error surfaces as ExecutionFailed via LspTool.
    let tool_err = tool
        .execute(json!({"action": "references", "path": "app.rs", "line": 0, "character": 0}))
        .await
        .expect_err("remote error");
    assert!(matches!(tool_err, ToolError::ExecutionFailed(_)));

    // Context injection with live client uses live diagnostics and falls back when disabled/empty.
    let mut index = CodeIndex::new(dir.path(), CodeIndexConfig::default());
    let calls = [ToolCall {
        id: "w1".into(),
        function: FunctionCall {
            name: "write_file".into(),
            arguments: json!({"path": file}).to_string(),
        },
        extra_content: None,
    }];
    let results = [ToolResult::ok("w1", "ok")];
    let cfg = LspContextConfig::default();
    let note = build_lsp_context_note_with_client(&calls, &results, &mut index, &cfg, &client)
        .await
        .expect("live note");
    assert!(note.contains("pull warning"), "{note}");
    assert!(build_lsp_context_note_with_client(
        &calls,
        &results,
        &mut index,
        &LspContextConfig {
            enabled: false,
            ..cfg.clone()
        },
        &client
    )
    .await
    .is_none());

    client.shutdown().await.expect("shutdown");
    server.await.expect("server stopped");
}

#[tokio::test]
async fn lsp_context_note_with_client_covers_hover_fallback_and_spawn_errors() {
    let dir = tempfile::tempdir().expect("ws");
    let file = dir.path().join("demo.rs");
    std::fs::write(&file, "fn demo() {}\n").expect("write");

    let (client, server) = connect_mock(dir.path(), MockServerOpts::default()).await;
    let mut index = CodeIndex::new(dir.path(), CodeIndexConfig::default());
    index.refresh_full();
    let read_call = [ToolCall {
        id: "r1".into(),
        function: FunctionCall {
            name: "read_file".into(),
            arguments: json!({"path": file, "offset": 1}).to_string(),
        },
        extra_content: None,
    }];
    let results = [ToolResult::ok("r1", "ok")];
    let note = build_lsp_context_note_with_client(
        &read_call,
        &results,
        &mut index,
        &LspContextConfig::default(),
        &client,
    )
    .await
    .expect("hover note");
    assert!(note.contains("fn target() -> i32"), "{note}");

    // Unknown tool falls back cleanly (None).
    let noop_call = [ToolCall {
        id: "n1".into(),
        function: FunctionCall {
            name: "terminal".into(),
            arguments: json!({"path": file}).to_string(),
        },
        extra_content: None,
    }];
    assert!(build_lsp_context_note_with_client(
        &noop_call,
        &[ToolResult::ok("n1", "ok")],
        &mut index,
        &LspContextConfig::default(),
        &client,
    )
    .await
    .is_none());

    // Dropping server wakes pending/subsequent calls with LspError::Transport.
    server.abort();
    let _ = server.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(matches!(
        client.hover("demo.rs", 0, 0).await,
        Err(LspError::Transport(_))
    ));
    assert!(client.shutdown().await.is_ok());

    // Unrecoverable oversized frame closes transport cleanly and wakes pending callers.
    let (c_io, mut s_io) = tokio::io::duplex(4096);
    let (c_r, c_w) = tokio::io::split(c_io);
    tokio::spawn(async move {
        let _ =
            tokio::io::AsyncWriteExt::write_all(&mut s_io, b"Content-Length: 999999999\r\n\r\n")
                .await;
    });
    let unrec_err = LspClient::connect_io(c_r, c_w, LspClientConfig::new(dir.path()))
        .await
        .err()
        .expect("unrecoverable frame closes transport");
    assert!(matches!(unrec_err, LspError::Transport(_)), "{unrec_err}");

    // Missing executable reports Spawn error cleanly.
    let bad_spec = LspCommandSpec::new(vec!["hermes-nonexistent-lsp-bin".to_string()]).unwrap();
    let spawn_err = LspClient::spawn(&bad_spec, LspClientConfig::new(dir.path()))
        .await
        .err()
        .expect("missing binary fails");
    assert!(matches!(spawn_err, LspError::Spawn(_)), "{spawn_err}");
}
