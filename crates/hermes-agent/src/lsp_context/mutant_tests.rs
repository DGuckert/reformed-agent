use std::io::Cursor;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hermes_core::{FunctionCall, ToolCall, ToolResult};
use serde_json::{json, Value};
use tokio::io::AsyncReadExt as _;

use crate::code_index::{CodeIndex, CodeIndexConfig};

use super::super::client::{LspClient, LspClientConfig, DEFAULT_MAX_DOCUMENT_BYTES};
use super::super::framing::{
    write_frame, write_frame_with_limit, Frame, FrameLimits, FrameReader, MAX_FRAME_BYTES,
};
use super::super::protocol::{
    make_notification, make_response_ok, parse_diagnostics, parse_hover, parse_locations,
    Diagnostic, Position, Range, METHOD_NOT_FOUND,
};
use super::super::tool::{build_lsp_context_note_with_client, format_lsp_diagnostics_section};
use super::super::transport::{
    push_stderr_line, reply_for_server_request, LspCommandSpec, RpcTransport, SpawnedChild,
};
use super::super::uri::{has_uri_scheme, is_link_metadata, WorkspaceUriPolicy};
use super::super::LspContextConfig;

#[tokio::test]
async fn framing_and_constants_exact_boundaries() {
    assert_eq!(DEFAULT_MAX_DOCUMENT_BYTES, 4_194_304);
    assert_eq!(MAX_FRAME_BYTES, 16_777_216);
    assert_eq!(FrameLimits::default().max_discard_bytes, 67_108_864);
    assert_eq!(FrameLimits::default().max_header_line_bytes, 8_192);
    assert_eq!(METHOD_NOT_FOUND, -32601);

    let limits = FrameLimits {
        max_frame_bytes: 16,
        max_discard_bytes: 32,
        max_header_lines: 3,
        max_header_line_bytes: 24,
    };
    // Exact max_header_line_bytes (24), exact max_header_lines (3), exact max_frame_bytes (16).
    let mut wire = Vec::new();
    wire.extend(b"X-Header-Pad: 01234567\r\n"); // 24 bytes exactly
    wire.extend(b"X-Second: 1\r\n");
    wire.extend(b"Content-Length: 16\r\n\r\n");
    wire.extend(br#"{"exact":123456}"#); // 16 bytes exactly
    wire.extend(b"Content-Length: 32\r\n\r\n"); // exact max_discard_bytes (32) -> Malformed, not Unrecoverable
    wire.extend([b'z'; 32]);

    let mut reader = FrameReader::with_limits(Cursor::new(wire), limits);
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"exact":123456}"#.to_vec())
    );
    assert!(matches!(
        reader.read_frame().await.unwrap(),
        Frame::Malformed(m) if m.contains("max 16")
    ));

    let mut sink = Vec::new();
    write_frame_with_limit(&mut sink, &[b'a'; 16], 16)
        .await
        .expect("exact max_frame_bytes write must succeed");
}

#[test]
fn uri_protocol_tool_and_argv_boundary_mutants() {
    // has_uri_scheme boundaries: single-char drive-like prefix vs invalid scheme char.
    assert!(!has_uri_scheme("c:foo.rs"));
    assert!(!has_uri_scheme("a b:foo"));
    assert!(has_uri_scheme("untitled:scratch"));

    let dir = tempfile::tempdir().expect("ws");
    let file = dir.path().join("plain.rs");
    std::fs::write(&file, "fn x() {}\n").expect("write");
    assert!(!is_link_metadata(
        &std::fs::symlink_metadata(&file).unwrap()
    ));

    // parse_hover with whitespace-only language must not emit fenced block.
    assert_eq!(
        parse_hover(&json!({"contents": {"language": "   ", "value": "plain"}}))
            .unwrap()
            .contents,
        "plain"
    );

    // format_lsp_diagnostics_section 1-based line/col arithmetic (+ vs *).
    let diag = Diagnostic {
        range: Range {
            start: Position {
                line: 2,
                character: 3,
            },
            end: Position {
                line: 2,
                character: 5,
            },
        },
        severity: Some(1),
        code: None,
        source: None,
        message: "boom".into(),
    };
    assert!(format_lsp_diagnostics_section(Path::new("a.rs"), &[diag]).contains("(3:4)"));

    // validate_argv: whitespace, control char, and non-shell args accepted.
    assert!(LspCommandSpec::new(vec!["rust analyzer".into()]).is_err());
    assert!(LspCommandSpec::new(vec!["rust\x07analyzer".into()]).is_err());
    for ok_argv in [
        vec!["rust-analyzer".into(), "-c".into()],
        vec!["rust-analyzer".into(), "/C".into()],
        vec!["rust-analyzer".into(), "-Command".into()],
        vec!["/bin/sh".into(), "--version".into()],
        vec!["cmd.exe".into(), "/?".into()],
        vec!["pwsh".into(), "--version".into()],
    ] {
        assert!(
            LspCommandSpec::new(ok_argv.clone()).is_ok(),
            "accept {ok_argv:?}"
        );
    }

    // reply_for_server_request arms.
    assert_eq!(
        reply_for_server_request(
            json!(1),
            "workspace/configuration",
            &json!({"items": [{}, {"section": "rust"}]})
        )["result"],
        json!([null, null])
    );
    assert_eq!(
        reply_for_server_request(json!(1), "workspace/configuration", &json!({}))["result"],
        json!([])
    );
    assert_eq!(
        reply_for_server_request(json!(2), "client/registerCapability", &json!({}))["result"],
        Value::Null
    );
    assert_eq!(
        reply_for_server_request(json!(3), "other/method", &json!({}))["error"]["code"],
        json!(METHOD_NOT_FOUND)
    );
}

#[tokio::test]
async fn transport_drop_stop_notify_and_child_stderr_mutants() {
    let (s2c_r, mut s2c_w) = tokio::io::duplex(4096);
    let (_c2s_r, c2s_w) = tokio::io::duplex(4096);
    let transport = RpcTransport::start(s2c_r, c2s_w);
    // Unrelated notification carrying uri+diagnostics must NOT populate cached_diagnostics.
    let fake_notif = serde_json::to_vec(&make_notification(
        "window/logMessage",
        json!({"uri": "file:///a.rs", "diagnostics": [{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "message": "spoof"}]}),
    ))
    .unwrap();
    write_frame(&mut s2c_w, &fake_notif).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(transport.cached_diagnostics("file:///a.rs").is_none());

    // diag_notify wakes waiters promptly when publishDiagnostics arrives.
    let notify = Arc::clone(transport.diag_notify());
    let waiter = tokio::spawn(async move {
        let start = Instant::now();
        notify.notified().await;
        start.elapsed()
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    let real_notif = serde_json::to_vec(&make_notification(
        "textDocument/publishDiagnostics",
        json!({"uri": "file:///a.rs", "diagnostics": []}),
    ))
    .unwrap();
    write_frame(&mut s2c_w, &real_notif).await.unwrap();
    let elapsed = tokio::time::timeout(Duration::from_millis(300), waiter)
        .await
        .expect("diag_notify must wake")
        .unwrap();
    assert!(elapsed < Duration::from_millis(250));

    // stop_reader marks dead; Drop invokes stop_reader on a fresh transport.
    transport.stop_reader();
    assert!(transport.is_dead());
    let (r2, _w2) = tokio::io::duplex(256);
    let (_r3, w3) = tokio::io::duplex(256);
    let t2 = RpcTransport::start(r2, w3);
    let wake_on_drop = Arc::clone(t2.diag_notify());
    let drop_wait = tokio::spawn(async move { wake_on_drop.notified().await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    drop(t2);
    tokio::time::timeout(Duration::from_millis(200), drop_wait)
        .await
        .expect("Drop must wake diag_notify via stop_reader")
        .unwrap();

    // SpawnedChild::wait_or_kill clears child and stderr_lines returns buffered lines.
    let dir = tempfile::tempdir().expect("ws");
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
    let (child, _o, _i) = SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn");
    {
        let mut tail = child.stderr_tail.lock().unwrap();
        push_stderr_line(&mut tail, "diag-stderr-line");
    }
    assert_eq!(child.stderr_lines(), vec!["diag-stderr-line".to_string()]);
    child.wait_or_kill(Duration::from_millis(50)).await;
    assert!(child.child.lock().unwrap().is_none());

    // Dropping SpawnedChild kills the process immediately (kills Drop -> ()).
    let (drop_child, mut drop_out, _drop_in) =
        SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn");
    drop(drop_child);
    let mut out_buf = Vec::new();
    tokio::time::timeout(
        Duration::from_millis(1500),
        drop_out.read_to_end(&mut out_buf),
    )
    .await
    .expect("Drop must kill child promptly")
    .expect("stdout eof");

    // validate_argv allows long flags containing 'c' (kills && -> || at transport/process.rs:78-79).
    assert!(LspCommandSpec::new(vec!["bash".into(), "--check".into()]).is_ok());
    assert!(LspCommandSpec::new(vec!["bash".into(), "-xc".into()]).is_err());

    // saturating_add(1) prevents overflow on u32::MAX coordinates; targetRange & array diagnostics parse.
    let max_pos = Position {
        line: u32::MAX,
        character: u32::MAX,
    };
    let max_diag = Diagnostic {
        range: Range {
            start: max_pos,
            end: max_pos,
        },
        severity: Some(1),
        code: None,
        source: None,
        message: "edge".into(),
    };
    let rendered = format_lsp_diagnostics_section(Path::new("x.rs"), &[max_diag]);
    assert!(
        rendered.contains(&format!("({}:{})", u32::MAX, u32::MAX)),
        "{rendered}"
    );
    let link = json!({"targetUri": "file:///a.rs", "targetRange": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}});
    assert_eq!(parse_locations(&link).len(), 1);
    assert_eq!(parse_diagnostics(&json!([{"range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}, "message": "m"}])).len(), 1);

    // uri_to_path rejects query-only and fragment-only file URIs independently (kills || -> && at uri.rs:163).
    let policy = WorkspaceUriPolicy::new(dir.path()).unwrap();
    let sample = dir.path().join("q.rs");
    std::fs::write(&sample, "").unwrap();
    let base_uri = policy.path_to_uri(&sample).unwrap();
    assert!(policy.uri_to_path(&format!("{base_uri}?k=1")).is_err());
    assert!(policy.uri_to_path(&format!("{base_uri}#L1")).is_err());
}

#[tokio::test]
async fn client_init_caps_version_zero_wait_exact_size_and_context_toggles() {
    let dir = tempfile::tempdir().expect("ws");
    let exact = dir.path().join("exact.rs");
    std::fs::write(&exact, "fn exact_sym() {}\n").expect("write"); // 18 bytes

    // Server returns diagnosticProvider: false (kills && -> || on initialize) and records didChange version.
    let (c_io, s_io) = tokio::io::duplex(64 * 1024);
    let (c_r, c_w) = tokio::io::split(c_io);
    let (s_r, mut s_w) = tokio::io::split(s_io);
    let saw_v2 = Arc::new(AtomicBool::new(false));
    let saw_v2_srv = Arc::clone(&saw_v2);
    let srv = tokio::spawn(async move {
        let mut frames = FrameReader::new(s_r);
        while let Ok(Frame::Body(body)) = frames.read_frame().await {
            let msg: Value = serde_json::from_slice(&body).unwrap();
            match msg.get("method").and_then(Value::as_str) {
                Some("initialize") => {
                    let resp = make_response_ok(
                        msg["id"].clone(),
                        json!({"capabilities": {"diagnosticProvider": false}}),
                    );
                    let _ = write_frame(&mut s_w, &serde_json::to_vec(&resp).unwrap()).await;
                }
                Some("textDocument/didChange") => {
                    if msg
                        .pointer("/params/textDocument/version")
                        .and_then(Value::as_i64)
                        == Some(2)
                    {
                        saw_v2_srv.store(true, Ordering::SeqCst);
                    }
                }
                Some("shutdown") => {
                    let resp = make_response_ok(msg["id"].clone(), Value::Null);
                    let _ = write_frame(&mut s_w, &serde_json::to_vec(&resp).unwrap()).await;
                }
                Some("exit") => break,
                _ => {}
            }
        }
    });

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
    let (child, _o, _i) = SpawnedChild::spawn(&sleeper, dir.path()).expect("spawn");
    {
        let mut tail = child.stderr_tail.lock().unwrap();
        push_stderr_line(&mut tail, "client-stderr");
    }
    let mut cfg = LspClientConfig::new(dir.path());
    cfg.max_document_bytes = 18; // exact file length
    cfg.diagnostics_wait = Duration::ZERO; // kills && -> || on diagnostics_wait
    cfg.shutdown_timeout = Duration::from_millis(50);
    let client = LspClient::init_client(
        WorkspaceUriPolicy::new(dir.path()).unwrap(),
        cfg,
        RpcTransport::start(c_r, c_w),
        Some(child),
    )
    .await
    .expect("init");

    assert_eq!(client.stderr_lines(), vec!["client-stderr".to_string()]);
    assert!(client.diagnostics("exact.rs").await.unwrap().is_empty());
    client
        .notify_change("exact.rs", "fn exact_sym_v2() {}\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(
        saw_v2.load(Ordering::SeqCst),
        "didChange must send version 2"
    );

    // Context injection toggles (diagnostics_on_write=false, hover_on_read=false) + code_index refresh.
    let mut index = CodeIndex::new(dir.path(), CodeIndexConfig::default());
    let calls = [
        ToolCall {
            id: "w1".into(),
            function: FunctionCall {
                name: "write_file".into(),
                arguments: json!({"path": exact}).to_string(),
            },
            extra_content: None,
        },
        ToolCall {
            id: "r1".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: json!({"path": exact, "offset": 1}).to_string(),
            },
            extra_content: None,
        },
    ];
    let results = [ToolResult::ok("w1", "ok"), ToolResult::ok("r1", "ok")];
    let no_live = LspContextConfig {
        diagnostics_on_write: false,
        hover_on_read: false,
        ..LspContextConfig::default()
    };
    assert!(
        build_lsp_context_note_with_client(&calls, &results, &mut index, &no_live, &client)
            .await
            .is_none()
    );
    assert!(!index.list_file_symbols(&exact, 10).is_empty());

    client.shutdown().await.expect("shutdown");
    tokio::time::timeout(Duration::from_secs(2), srv)
        .await
        .expect("server must exit on shutdown")
        .unwrap();
}
