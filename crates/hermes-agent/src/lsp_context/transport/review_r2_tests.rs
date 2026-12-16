use std::io;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncWrite, DuplexStream};
use tokio::sync::Mutex as AsyncMutex;

use super::RpcTransport;
use crate::lsp_context::client::{LspClient, LspClientConfig};
use crate::lsp_context::framing::{write_frame, Frame, FrameReader};
use crate::lsp_context::protocol::{
    classify, make_notification, make_request, make_response_ok, LspError, RpcMessage,
};

struct ControlWriter {
    inner: DuplexStream,
    stall: Arc<AtomicBool>,
    fail: Arc<AtomicBool>,
    seen: Arc<StdMutex<Vec<Vec<u8>>>>,
}

impl AsyncWrite for ControlWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.seen.lock().unwrap().push(buf.to_vec());
        if self.stall.load(Ordering::SeqCst) {
            return Poll::Pending;
        }
        if self.fail.load(Ordering::SeqCst) {
            return Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "injected")));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn send_val(writer: &AsyncMutex<DuplexStream>, value: &Value) {
    let bytes = value.to_string().into_bytes();
    let mut guard = writer.lock().await;
    let _ = write_frame(&mut *guard, &bytes).await;
}

async fn connect_flag_client(
    root: &Path,
) -> (LspClient, Arc<AsyncMutex<DuplexStream>>, Arc<AtomicBool>) {
    let (s2c_w, s2c_r) = tokio::io::duplex(64 * 1024);
    let (c2s_r, c2s_w) = tokio::io::duplex(64 * 1024);
    let s2c_w = Arc::new(AsyncMutex::new(s2c_w));
    let fail = Arc::new(AtomicBool::new(false));
    let writer = ControlWriter {
        inner: c2s_w,
        stall: Arc::new(AtomicBool::new(false)),
        fail: Arc::clone(&fail),
        seen: Arc::new(StdMutex::new(Vec::new())),
    };
    let srv_w = Arc::clone(&s2c_w);
    tokio::spawn(async move {
        let mut frames = FrameReader::new(c2s_r);
        while let Ok(Frame::Body(body)) = frames.read_frame().await {
            let val: Value = serde_json::from_slice(&body).expect("json");
            if let RpcMessage::Request { id, method, .. } = classify(&val) {
                let reply = if method == "initialize" {
                    json!({"capabilities": {}})
                } else {
                    Value::Null
                };
                send_val(&srv_w, &make_response_ok(id, reply)).await;
            }
        }
    });
    let client = LspClient::connect_io(s2c_r, writer, LspClientConfig::new(root))
        .await
        .expect("init");
    (client, s2c_w, fail)
}

async fn wait_cached(client: &LspClient, uri: &str) {
    for _ in 0..40 {
        if client.transport_cached_diagnostics(uri).is_some() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected diagnostics for {uri} after rollback");
}

#[tokio::test]
async fn sync_notify_failure_rolls_back_did_open_and_did_change_versions() {
    let dir = tempfile::tempdir().expect("ws");
    let file = dir.path().join("rb.rs");
    std::fs::write(&file, "fn v1() {}\n").expect("write");

    let (client_open, s2c_open, fail_open) = connect_flag_client(dir.path()).await;
    let uri = client_open.policy().path_to_uri(&file).expect("uri");
    fail_open.store(true, Ordering::SeqCst);
    assert!(matches!(
        client_open.hover(&uri, 0, 0).await,
        Err(LspError::Transport(_))
    ));
    let missing_uri = make_notification(
        "textDocument/publishDiagnostics",
        json!({"diagnostics": []}),
    );
    send_val(&s2c_open, &missing_uri).await;
    let diag_v0 = make_notification(
        "textDocument/publishDiagnostics",
        json!({"uri": uri, "version": 0, "diagnostics": []}),
    );
    send_val(&s2c_open, &diag_v0).await;
    wait_cached(&client_open, &uri).await;

    let (client_chg, s2c_chg, fail_chg) = connect_flag_client(dir.path()).await;
    client_chg.hover(&uri, 0, 0).await.expect("open v1");
    std::fs::write(&file, "fn v2() {}\n").expect("write v2");
    fail_chg.store(true, Ordering::SeqCst);
    assert!(matches!(
        client_chg.hover(&uri, 0, 0).await,
        Err(LspError::Transport(_))
    ));
    let diag_v1 = make_notification(
        "textDocument/publishDiagnostics",
        json!({"uri": uri, "version": 1, "diagnostics": []}),
    );
    send_val(&s2c_chg, &diag_v1).await;
    wait_cached(&client_chg, &uri).await;
}

#[tokio::test]
async fn writer_lock_timeout_and_post_lock_dead_guard_fail_fast() {
    let (s2c_w, s2c_r) = tokio::io::duplex(4096);
    let (_c2s_r, c2s_w) = tokio::io::duplex(4096);
    let s2c_w = Arc::new(AsyncMutex::new(s2c_w));
    let stall = Arc::new(AtomicBool::new(true));
    let seen = Arc::new(StdMutex::new(Vec::new()));
    let writer = ControlWriter {
        inner: c2s_w,
        stall: Arc::clone(&stall),
        fail: Arc::new(AtomicBool::new(false)),
        seen: Arc::clone(&seen),
    };
    let c1_len = make_notification("alpha_only_stalled", Value::Null)
        .to_string()
        .len();
    let c1_hdr = format!("Content-Length: {c1_len}\r\n\r\n");
    let transport = Arc::new(RpcTransport::start(s2c_r, writer));
    let t1 = Arc::clone(&transport);
    let c1 = tokio::spawn(async move {
        t1.notify(
            "alpha_only_stalled",
            Value::Null,
            Duration::from_millis(120),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(15)).await;
    let t2 = Arc::clone(&transport);
    let c2 = tokio::spawn(async move {
        t2.notify("b", Value::Null, Duration::from_millis(500))
            .await
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(matches!(
        transport.notify("c", Value::Null, Duration::from_millis(20)).await,
        Err(LspError::Timeout { method, .. }) if method == "c"
    ));
    assert!(transport.is_dead());
    assert!(matches!(
        transport
            .notify("d", Value::Null, Duration::from_millis(100))
            .await,
        Err(LspError::Transport(_))
    ));
    send_val(
        &s2c_w,
        &make_request(7, "workspace/configuration", json!({"items": [{}]})),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(15)).await;
    assert!(matches!(
        c1.await.expect("join c1"),
        Err(LspError::Timeout { .. })
    ));
    assert!(matches!(
        c2.await.expect("join c2"),
        Err(LspError::Transport(_))
    ));
    tokio::time::sleep(Duration::from_millis(25)).await;
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|b| b.starts_with(c1_hdr.as_bytes())),
        "unexpected write after dead: {seen:?}"
    );
}
