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
use super::transport::{LspCommandSpec, RpcTransport, SpawnedChild};
use super::uri::WorkspaceUriPolicy;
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
            let msg: Value = serde_json::from_slice(&body).expect("mock json");
            match classify(&msg) {
                RpcMessage::Request { id, method, params } => {
                    handle_mock_request(&mut writer, id, &method, &params, &opts).await;
                }
                RpcMessage::Notification { method, params } => {
                    handle_mock_notification(&mut writer, &method, &params, &opts).await;
                    if method == "exit" {
                        break;
                    }
                }
                _ => {
                    opts.server_req_replied.fetch_add(1, Ordering::SeqCst);
                }
            }
        }
    })
}

async fn handle_mock_init<W: AsyncWrite + Unpin>(writer: &mut W, id: Value, opts: &MockServerOpts) {
    let caps = if opts.pull_diagnostics {
        json!({"diagnosticProvider": {"interFileDependencies": false}})
    } else {
        json!({})
    };
    let _ = tokio::io::AsyncWriteExt::write_all(writer, b"BadHeader\r\n\r\n").await;
    let _ = write_frame(writer, b"not-json").await;
    send_json(writer, &json!({"jsonrpc": "2.0"})).await;
    for (req_id, meth) in [
        (100, "workspace/configuration"),
        (101, "client/registerCapability"),
        (102, "custom/unknown"),
    ] {
        send_json(writer, &make_request(req_id, meth, json!({}))).await;
    }
    send_json(writer, &make_response_ok(id, json!({"capabilities": caps}))).await;
}

async fn handle_mock_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    id: Value,
    method: &str,
    params: &Value,
    opts: &MockServerOpts,
) {
    let uri = params
        .pointer("/textDocument/uri")
        .and_then(Value::as_str)
        .unwrap_or("file:///unknown");
    match method {
        "initialize" => handle_mock_init(writer, id, opts).await,
        "textDocument/diagnostic" => {
            let item = json!({
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 5}},
                "severity": 2, "message": "pull warning"
            });
            send_json(
                writer,
                &make_response_ok(id, json!({"kind": "full", "items": [item]})),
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
        "textDocument/references" if opts.error_references => {
            send_json(writer, &make_response_err(id, -32603, "ref failure")).await;
        }
        "textDocument/references" => {
            let item = json!({
                "uri": uri,
                "range": {"start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 6}}
            });
            send_json(writer, &make_response_ok(id, json!([item]))).await;
        }
        "textDocument/hover" if !opts.stall_hover => {
            let body = json!({"contents": {"kind": "markdown", "value": "fn target() -> i32"}});
            send_json(writer, &make_response_ok(id, body)).await;
        }
        "shutdown" => {
            opts.saw_shutdown.store(true, Ordering::SeqCst);
            send_json(writer, &make_response_ok(id, Value::Null)).await;
        }
        _ => {}
    }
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
                                "severity": 1, "message": msg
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

async fn connect_mock_with_cfg(
    cfg: LspClientConfig,
    opts: MockServerOpts,
) -> (Arc<LspClient>, tokio::task::JoinHandle<()>) {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let (client_r, client_w) = tokio::io::split(client_io);
    let (server_r, server_w) = tokio::io::split(server_io);
    let server = spawn_mock_lsp(server_r, server_w, opts);
    let client = LspClient::connect_io(client_r, client_w, cfg)
        .await
        .expect("connect mock lsp");
    (Arc::new(client), server)
}

async fn connect_mock(
    workspace: &std::path::Path,
    opts: MockServerOpts,
) -> (Arc<LspClient>, tokio::task::JoinHandle<()>) {
    let mut cfg = LspClientConfig::new(workspace);
    cfg.request_timeout = Duration::from_millis(250);
    cfg.shutdown_timeout = Duration::from_millis(250);
    cfg.diagnostics_wait = Duration::from_millis(250);
    connect_mock_with_cfg(cfg, opts).await
}

fn make_tool_call(id: &str, name: &str, arguments: String) -> ToolCall {
    ToolCall {
        id: id.into(),
        function: FunctionCall {
            name: name.into(),
            arguments,
        },
        extra_content: None,
    }
}

async fn await_server(handle: tokio::task::JoinHandle<()>) {
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("server exit timeout")
        .expect("server stopped");
}

async fn run_tool_json(tool: &LspTool, args: Value) -> Value {
    serde_json::from_str(&tool.execute(args).await.expect("tool ok")).unwrap()
}

#[tokio::test]
async fn lsp_tool_executes_all_four_actions_with_confinement() {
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
    let tool = LspTool::new(Arc::clone(&client));
    assert_eq!(tool.schema().name, "lsp");

    let diag = run_tool_json(&tool, json!({"action": "diagnostics", "path": "main.rs"})).await;
    assert_eq!(diag["diagnostics"][0]["message"], "unused helper");
    assert_eq!(client.diagnostics("main.rs").await.unwrap().len(), 1);

    std::fs::write(&file, "BROKEN fn target(\n").expect("edit");
    assert_eq!(
        client.diagnostics("main.rs").await.unwrap()[0].message,
        "syntax error"
    );
    client
        .notify_change("main.rs", "fn a() {}\n")
        .await
        .unwrap();
    client
        .notify_change("main.rs", "fn a() {}\n")
        .await
        .unwrap();

    let def = run_tool_json(
        &tool,
        json!({"action": "definition", "path": "main.rs", "line": 1, "character": 8}),
    )
    .await;
    assert_eq!(def["count"], 1, "external definition URI must be filtered");

    let refs = run_tool_json(
        &tool,
        json!({"action": "references", "path": "main.rs", "line": 0, "character": 4, "include_declaration": false}),
    )
    .await;
    assert_eq!(refs["count"], 1);

    let hover = run_tool_json(
        &tool,
        json!({"action": "hover", "path": "main.rs", "line": 0, "character": 4}),
    )
    .await;
    assert_eq!(hover["hover"]["contents"], "fn target() -> i32");

    assert!(opts.server_req_replied.load(Ordering::SeqCst) >= 3);
    assert!(client.stderr_lines().is_empty());
    client.shutdown().await.expect("shutdown");
    client.shutdown().await.expect("idempotent shutdown");
    assert!(opts.saw_shutdown.load(Ordering::SeqCst));
    await_server(server).await;
}

#[tokio::test]
async fn lsp_tool_rejects_invalid_args_and_handles_timeouts_and_remote_errors() {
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
    let tool = LspTool::new(Arc::clone(&client));

    for bad in [
        json!({}),
        json!({"action": "bad", "path": "app.rs"}),
        json!({"action": "diagnostics"}),
        json!({"action": "diagnostics", "path": "../escape.rs"}),
        json!({"action": "hover", "path": "app.rs"}),
        json!({"action": "hover", "path": "app.rs", "line": u64::MAX, "character": 0}),
    ] {
        assert!(matches!(
            tool.execute(bad).await,
            Err(ToolError::InvalidParams(_))
        ));
    }

    assert_eq!(
        client.diagnostics("app.rs").await.unwrap()[0].message,
        "pull warning"
    );
    assert!(format_lsp_diagnostics_section(&file, &[]).contains("0 diagnostics"));

    let timeout_err = tool
        .execute(json!({"action": "hover", "path": "app.rs", "line": 0, "character": 0}))
        .await
        .expect_err("hover timeout");
    assert!(matches!(timeout_err, ToolError::Timeout(_)));
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(opts.saw_cancel.load(Ordering::SeqCst));

    let ref_err = tool
        .execute(json!({"action": "references", "path": "app.rs", "line": 0, "character": 0}))
        .await
        .expect_err("remote error");
    assert!(matches!(ref_err, ToolError::ExecutionFailed(_)));

    // Concurrent shutdown wakes a stalled request immediately via pending.clear().
    let stalled_client = Arc::clone(&client);
    let inflight = tokio::spawn(async move { stalled_client.hover("app.rs", 0, 0).await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    client.shutdown().await.expect("shutdown");
    assert!(matches!(
        inflight.await.unwrap(),
        Err(LspError::Transport(_))
    ));
    await_server(server).await;
}

#[tokio::test]
async fn lsp_context_note_with_client_covers_diagnostics_hover_and_fallbacks() {
    let dir = tempfile::tempdir().expect("ws");
    let file = dir.path().join("demo.rs");
    std::fs::write(&file, "fn demo() {}\n").expect("write");

    let (client, server) = connect_mock(dir.path(), MockServerOpts::default()).await;
    let mut index = CodeIndex::new(dir.path(), CodeIndexConfig::default());
    index.refresh_full();
    let cfg = LspContextConfig::default();

    let calls = [
        make_tool_call("w1", "write_file", json!({"path": file}).to_string()),
        make_tool_call("bad_json", "write_file", "{not json".into()),
        make_tool_call("no_path", "write_file", json!({}).to_string()),
        make_tool_call(
            "r1",
            "read_file",
            json!({"path": file, "offset": 1}).to_string(),
        ),
    ];
    let results = [
        ToolResult::ok("missing_id", "ok"),
        ToolResult::ok("bad_json", "ok"),
        ToolResult::ok("no_path", "ok"),
        ToolResult::ok("w1", "ok"),
        ToolResult::ok("r1", "ok"),
    ];
    let note = build_lsp_context_note_with_client(&calls, &results, &mut index, &cfg, &client)
        .await
        .expect("live note");
    assert!(note.contains("unused helper") && note.contains("fn target() -> i32"));

    let disabled = LspContextConfig {
        enabled: false,
        ..cfg.clone()
    };
    assert!(
        build_lsp_context_note_with_client(&calls, &results, &mut index, &disabled, &client)
            .await
            .is_none()
    );
    let noop = [make_tool_call(
        "n1",
        "terminal",
        json!({"path": file}).to_string(),
    )];
    assert!(build_lsp_context_note_with_client(
        &noop,
        &[ToolResult::ok("n1", "ok")],
        &mut index,
        &cfg,
        &client
    )
    .await
    .is_none());

    server.abort();
    let _ = server.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(matches!(
        client.hover("demo.rs", 0, 0).await,
        Err(LspError::Transport(_))
    ));
    assert!(client.shutdown().await.is_ok());
}

#[tokio::test]
async fn lsp_client_enforces_size_limit_frame_errors_and_child_shutdown() {
    let dir = tempfile::tempdir().expect("ws");
    std::fs::write(dir.path().join("huge.rs"), "a".repeat(128)).expect("write huge");
    std::fs::write(dir.path().join("binary.rs"), [0xff_u8, 0xfe]).expect("write binary");

    let mut small_cfg = LspClientConfig::new(dir.path());
    small_cfg.max_document_bytes = 32;
    let (capped, srv) = connect_mock_with_cfg(small_cfg, MockServerOpts::default()).await;
    let big_err = capped.diagnostics("huge.rs").await.unwrap_err();
    assert!(big_err.to_string().contains("exceeds LSP document limit"));
    assert!(matches!(
        capped.diagnostics("missing.rs").await,
        Err(LspError::Transport(_))
    ));
    assert!(matches!(
        capped.diagnostics("binary.rs").await,
        Err(LspError::Transport(_))
    ));
    capped.shutdown().await.expect("shutdown capped");
    await_server(srv).await;

    let (c_io, mut s_io) = tokio::io::duplex(4096);
    let (c_r, c_w) = tokio::io::split(c_io);
    tokio::spawn(async move {
        let _ =
            tokio::io::AsyncWriteExt::write_all(&mut s_io, b"Content-Length: 999999999\r\n\r\n")
                .await;
    });
    assert!(matches!(
        LspClient::connect_io(c_r, c_w, LspClientConfig::new(dir.path())).await,
        Err(LspError::Transport(_))
    ));

    let bad_spec = LspCommandSpec::new(vec!["hermes-nonexistent-lsp-bin".to_string()]).unwrap();
    assert!(matches!(
        LspClient::spawn(&bad_spec, LspClientConfig::new(dir.path())).await,
        Err(LspError::Spawn(_))
    ));

    #[cfg(unix)]
    let sleeper = LspCommandSpec::new(vec!["sleep".into(), "5".into()]).unwrap();
    #[cfg(windows)]
    let sleeper = LspCommandSpec::new(vec![
        "ping".into(),
        "-n".into(),
        "6".into(),
        "127.0.0.1".into(),
    ])
    .unwrap();
    let (child, _o, _i) = SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn sleeper");
    let (c_io2, s_io2) = tokio::io::duplex(64 * 1024);
    let (c_r2, c_w2) = tokio::io::split(c_io2);
    let (s_r2, s_w2) = tokio::io::split(s_io2);
    let srv2 = spawn_mock_lsp(s_r2, s_w2, MockServerOpts::default());
    let mut cfg2 = LspClientConfig::new(dir.path());
    cfg2.shutdown_timeout = Duration::from_millis(50);
    let client_with_child = LspClient::init_client(
        WorkspaceUriPolicy::new(dir.path()).unwrap(),
        cfg2,
        RpcTransport::start(c_r2, c_w2),
        Some(child),
    )
    .await
    .expect("init with child");
    assert!(client_with_child.stderr_lines().is_empty());
    client_with_child.shutdown().await.expect("shutdown child");
    await_server(srv2).await;
}
