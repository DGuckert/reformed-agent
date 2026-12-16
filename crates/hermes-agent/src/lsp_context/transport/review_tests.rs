use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Cursor};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant as StdInstant};

use hermes_core::{FunctionCall, ToolCall, ToolResult};
use serde_json::{json, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::process::{drain_stderr_bounded, push_stderr_byte, MAX_STDERR_LINE_BYTES};
use super::{LspCommandSpec, RpcTransport, SpawnedChild, MAX_SERVER_REPLY_QUEUE};
use crate::code_index::{CodeIndex, CodeIndexConfig};
use crate::lsp_context::client::{LspClient, LspClientConfig};
use crate::lsp_context::framing::{write_frame, Frame, FrameLimits, FrameReader};
use crate::lsp_context::protocol::{
    classify, make_notification, make_request, make_response_ok, LspError, RpcMessage,
};
use crate::lsp_context::tool::build_lsp_context_note_with_client;
use crate::lsp_context::LspContextConfig;

struct PendingAfterFirstWriter {
    inner: tokio::io::DuplexStream,
    stall: Arc<AtomicBool>,
}

impl AsyncWrite for PendingAfterFirstWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.stall.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.stall.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn send_val<W: AsyncWrite + Unpin>(writer: &mut W, value: &Value) {
    let bytes = serde_json::to_vec(value).expect("encode json");
    let _ = write_frame(writer, &bytes).await;
}

#[tokio::test]
async fn stalled_write_and_timeout_cancel_never_hang() {
    let (_s2c_w, s2c_r) = tokio::io::duplex(4096);
    let (_c2s_r, c2s_w) = tokio::io::duplex(16);
    let stall = Arc::new(AtomicBool::new(true));
    let writer = PendingAfterFirstWriter {
        inner: c2s_w,
        stall: Arc::clone(&stall),
    };
    let transport = RpcTransport::start(s2c_r, writer);
    let start = StdInstant::now();
    let err = transport
        .request("big", json!({"x": 1}), Duration::from_millis(60))
        .await
        .unwrap_err();
    assert!(matches!(err, LspError::Timeout { ref method, .. } if method == "big"));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(transport.is_dead());

    let (_s2c_w2, s2c_r2) = tokio::io::duplex(4096);
    let (_c2s_r2, c2s_w2) = tokio::io::duplex(16);
    let writer2 = PendingAfterFirstWriter {
        inner: c2s_w2,
        stall: Arc::new(AtomicBool::new(true)),
    };
    let transport2 = RpcTransport::start(s2c_r2, writer2);
    let nerr = transport2
        .notify("exit", Value::Null, Duration::from_millis(60))
        .await
        .unwrap_err();
    assert!(matches!(nerr, LspError::Timeout { ref method, .. } if method == "exit"));
    assert!(transport2.is_dead());
    assert_eq!(transport2.set_doc_version("file:///a", 1), None);
    assert_eq!(transport2.set_doc_version("file:///a", 2), Some(1));
    transport2.restore_doc_version("file:///a", Some(1));
    transport2.restore_doc_version("file:///a", None);

    // Response timeout whilst writer is stalled must not block on $/cancelRequest.
    let (_s2c_w3, s2c_r3) = tokio::io::duplex(4096);
    let (mut c2s_r3, c2s_w3) = tokio::io::duplex(4096);
    let stall3 = Arc::new(AtomicBool::new(false));
    let writer3 = PendingAfterFirstWriter {
        inner: c2s_w3,
        stall: Arc::clone(&stall3),
    };
    let transport3 = RpcTransport::start(s2c_r3, writer3);
    let stall3_task = tokio::spawn(async move {
        let mut inbound = FrameReader::new(&mut c2s_r3);
        let _ = inbound.read_frame().await;
        stall3.store(true, Ordering::SeqCst);
    });
    let rerr = transport3
        .request("slow", json!({}), Duration::from_millis(80))
        .await
        .unwrap_err();
    assert!(matches!(rerr, LspError::Timeout { ref method, .. } if method == "slow"));
    let _ = stall3_task.await;
}

#[tokio::test]
async fn malformed_header_with_valid_length_drains_body_and_resyncs() {
    let mut wire = Vec::new();
    wire.extend(b"Content-Length: 7\r\nNoColon\r\n\r\n{\"a\":1}");
    wire.extend(b"Content-Length: 11\r\n\r\n{\"ok\":true}");
    let mut reader = FrameReader::new(Cursor::new(wire));
    assert!(
        matches!(reader.read_frame().await.unwrap(), Frame::Malformed(m) if m.contains("malformed header"))
    );
    assert_eq!(
        reader.read_frame().await.unwrap(),
        Frame::Body(br#"{"ok":true}"#.to_vec())
    );

    let limits = FrameLimits {
        max_discard_bytes: 16,
        ..FrameLimits::default()
    };
    let mut huge = FrameReader::with_limits(
        Cursor::new(b"Content-Length: 99\r\nNoColon\r\n\r\n".to_vec()),
        limits,
    );
    assert!(matches!(
        huge.read_frame().await.unwrap(),
        Frame::Unrecoverable(_)
    ));

    let mut cut = FrameReader::new(Cursor::new(
        b"Content-Length: 10\r\nNoColon\r\n\r\nshort".to_vec(),
    ));
    assert_eq!(cut.read_frame().await.unwrap(), Frame::Eof);
}

#[test]
fn spawn_revalidates_mutated_command_spec() {
    let dir = tempfile::tempdir().expect("ws");
    let empty = LspCommandSpec {
        argv: Vec::new(),
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(matches!(
        SpawnedChild::spawn(&empty, dir.path()),
        Err(LspError::InvalidSpec(_))
    ));
    let mut spec = LspCommandSpec::new(vec!["rust-analyzer".into()]).unwrap();
    spec.argv = vec!["sh".into(), "-c".into(), "echo hi".into()];
    assert!(matches!(
        SpawnedChild::spawn(&spec, dir.path()),
        Err(LspError::InvalidSpec(_))
    ));
}

#[tokio::test]
async fn drain_stderr_bounded_caps_oversized_and_trailing_lines() {
    let mut raw = "a".repeat(20_000);
    raw.push_str("\r\n");
    raw.push_str(&"é".repeat(600));
    raw.push('\n');
    raw.push_str(&"🦀".repeat(512));
    raw.push_str("X\n");
    raw.push_str("tail");
    let tail = Arc::new(Mutex::new(VecDeque::new()));
    drain_stderr_bounded(Cursor::new(raw.into_bytes()), Arc::clone(&tail)).await;
    let lines: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], "a".repeat(512));
    assert_eq!(lines[1].chars().count(), 512);
    assert_eq!(lines[2], "🦀".repeat(512));
    assert_eq!(lines[3], "tail");
    let mut capped = vec![b'x'; MAX_STDERR_LINE_BYTES];
    push_stderr_byte(&mut capped, b'y');
    assert_eq!(capped.len(), MAX_STDERR_LINE_BYTES);
}

#[tokio::test]
async fn reply_queue_overflow_closes_transport_and_fails_pending() {
    let (mut s2c_w, s2c_r) = tokio::io::duplex(64 * 1024);
    let (mut c2s_r, c2s_w) = tokio::io::duplex(4096);
    let stall = Arc::new(AtomicBool::new(false));
    let writer = PendingAfterFirstWriter {
        inner: c2s_w,
        stall: Arc::clone(&stall),
    };
    let transport = RpcTransport::start(s2c_r, writer);
    let peer = tokio::spawn(async move {
        let mut inbound = FrameReader::new(&mut c2s_r);
        let _ = inbound.read_frame().await;
        stall.store(true, Ordering::SeqCst);
        for req_id in 1..=(MAX_SERVER_REPLY_QUEUE as i64 + 8) {
            send_val(
                &mut s2c_w,
                &make_request(req_id, "workspace/configuration", json!({"items": [{}]})),
            )
            .await;
        }
        let _ = s2c_w.flush().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    let err = transport
        .request("ping", json!({}), Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(matches!(err, LspError::Transport(_)));
    assert!(transport.is_dead());
    peer.await.expect("peer");
}

fn diag_note(uri: &str, version: i32, msg: &str) -> Value {
    make_notification(
        "textDocument/publishDiagnostics",
        json!({
            "uri": uri,
            "version": version,
            "diagnostics": [{
                "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}},
                "severity": 1,
                "message": msg
            }]
        }),
    )
}

#[tokio::test]
async fn diagnostics_waits_after_prior_sync_and_rejects_other_or_stale_versions() {
    let dir = tempfile::tempdir().expect("ws");
    let file_a = dir.path().join("a.rs");
    let file_b = dir.path().join("b.rs");
    std::fs::write(&file_a, "fn a() {}\n").expect("write a");
    std::fs::write(&file_b, "fn b() {}\n").expect("write b");

    let (mut s2c_w, s2c_r) = tokio::io::duplex(64 * 1024);
    let (mut c2s_r, c2s_w) = tokio::io::duplex(64 * 1024);
    let got_cfg = Arc::new(AtomicBool::new(false));
    let got_cfg_srv = Arc::clone(&got_cfg);
    let got_ver_cap = Arc::new(AtomicBool::new(false));
    let got_ver_cap_srv = Arc::clone(&got_ver_cap);

    let server = tokio::spawn(async move {
        let mut inbound = FrameReader::new(&mut c2s_r);
        let mut opened_uri = String::new();
        while let Ok(Frame::Body(body)) = inbound.read_frame().await {
            let val: Value = serde_json::from_slice(&body).expect("json");
            match classify(&val) {
                RpcMessage::Request { id, method, params } if method == "initialize" => {
                    let vs = params
                        .pointer("/capabilities/textDocument/publishDiagnostics/versionSupport");
                    got_ver_cap_srv.store(vs == Some(&json!(true)), Ordering::SeqCst);
                    send_val(
                        &mut s2c_w,
                        &make_request(
                            90,
                            "workspace/configuration",
                            json!({"items": [{"section": "a"}, {"section": "b"}]}),
                        ),
                    )
                    .await;
                    send_val(
                        &mut s2c_w,
                        &make_response_ok(id, json!({"capabilities": {}})),
                    )
                    .await;
                }
                RpcMessage::Request { id, method, .. } if method == "textDocument/hover" => {
                    send_val(&mut s2c_w, &make_response_ok(id, Value::Null)).await;
                }
                RpcMessage::Request { id, method, .. } if method == "shutdown" => {
                    send_val(&mut s2c_w, &make_response_ok(id, Value::Null)).await;
                }
                RpcMessage::Response { id, response } if id == json!(90) => {
                    got_cfg_srv.store(
                        response.result == Some(json!([null, null])),
                        Ordering::SeqCst,
                    );
                }
                RpcMessage::Notification { method, params } if method == "textDocument/didOpen" => {
                    opened_uri = params["textDocument"]["uri"].as_str().unwrap().to_string();
                }
                RpcMessage::Notification { method, params }
                    if method == "textDocument/didChange" =>
                {
                    let uri = params["textDocument"]["uri"].as_str().unwrap().to_string();
                    tokio::time::sleep(Duration::from_millis(15)).await;
                    send_val(&mut s2c_w, &diag_note(&uri, 1, "stale-v1")).await;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    send_val(&mut s2c_w, &diag_note(&uri, 2, "fresh-v2")).await;
                }
                RpcMessage::Notification { method, .. } if method == "exit" => break,
                _ => {}
            }
            if !opened_uri.is_empty() && val.get("method") == Some(&json!("textDocument/hover")) {
                let other = opened_uri.replace("a.rs", "b.rs");
                tokio::time::sleep(Duration::from_millis(25)).await;
                send_val(&mut s2c_w, &diag_note(&other, 1, "other-doc")).await;
                tokio::time::sleep(Duration::from_millis(25)).await;
                send_val(&mut s2c_w, &diag_note(&opened_uri, 1, "fresh-v1")).await;
            }
        }
    });

    let mut cfg = LspClientConfig::new(dir.path());
    cfg.diagnostics_wait = Duration::from_millis(500);
    let client = LspClient::connect_io(s2c_r, c2s_w, cfg)
        .await
        .expect("init");
    assert!(client.hover("a.rs", 0, 0).await.unwrap().is_none());
    let d1 = client.diagnostics("a.rs").await.unwrap();
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].message, "fresh-v1");

    std::fs::write(&file_a, "fn a_v2() {}\n").expect("write a v2");
    let d2 = client.diagnostics("a.rs").await.unwrap();
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].message, "fresh-v2");

    assert!(got_ver_cap.load(Ordering::SeqCst));
    assert!(got_cfg.load(Ordering::SeqCst));
    client.shutdown().await.unwrap();
    server.await.expect("server");
}

#[tokio::test]
async fn live_context_note_preserves_rename_references() {
    let dir = tempfile::tempdir().expect("ws");
    let file_a = dir.path().join("a.rs");
    let file_b = dir.path().join("b.rs");
    std::fs::write(&file_a, "pub fn old_name() {}\n").expect("write a");
    std::fs::write(&file_b, "fn caller() { old_name(); }\n").expect("write b");

    let (mut s2c_w, s2c_r) = tokio::io::duplex(16 * 1024);
    let (mut c2s_r, c2s_w) = tokio::io::duplex(16 * 1024);
    let server = tokio::spawn(async move {
        let mut inbound = FrameReader::new(&mut c2s_r);
        while let Ok(Frame::Body(body)) = inbound.read_frame().await {
            let val: Value = serde_json::from_slice(&body).expect("json");
            match classify(&val) {
                RpcMessage::Request { id, method, .. } if method == "initialize" => {
                    let caps = json!({"capabilities": {"diagnosticProvider": {"interFileDependencies": false}}});
                    send_val(&mut s2c_w, &make_response_ok(id, caps)).await;
                }
                RpcMessage::Request { id, method, .. } if method == "textDocument/diagnostic" => {
                    send_val(
                        &mut s2c_w,
                        &make_response_ok(id, json!({"kind": "full", "items": []})),
                    )
                    .await;
                }
                RpcMessage::Request { id, method, .. } if method == "shutdown" => {
                    send_val(&mut s2c_w, &make_response_ok(id, Value::Null)).await;
                }
                RpcMessage::Notification { method, .. } if method == "exit" => break,
                _ => {}
            }
        }
    });

    let client = LspClient::connect_io(s2c_r, c2s_w, LspClientConfig::new(dir.path()))
        .await
        .expect("init");
    let mut index = CodeIndex::new(dir.path(), CodeIndexConfig::default());
    index.refresh_full();
    let cfg = LspContextConfig {
        enabled: true,
        diagnostics_on_write: true,
        references_on_rename: true,
        ..LspContextConfig::default()
    };
    let calls = [ToolCall {
        id: "p1".into(),
        function: FunctionCall {
            name: "patch_file".into(),
            arguments: json!({"path": file_a, "old_string": "old_name", "new_string": "new_name"})
                .to_string(),
        },
        extra_content: None,
    }];
    let results = [ToolResult::ok("p1", "patched")];
    let note = build_lsp_context_note_with_client(&calls, &results, &mut index, &cfg, &client)
        .await
        .expect("note");
    assert!(note.contains("lsp:"), "{note}");
    assert!(
        note.contains("References before rename `old_name` -> `new_name`"),
        "{note}"
    );
    assert!(note.contains("b.rs"), "{note}");

    client.shutdown().await.unwrap();
    server.await.expect("server");
}
