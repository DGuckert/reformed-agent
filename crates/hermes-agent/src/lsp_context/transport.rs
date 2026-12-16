//! Stdio process management and async JSON-RPC transport for LSP servers.

mod process;
#[cfg(test)]
mod review_tests;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::framing::{write_frame, Frame, FrameReader};
use super::protocol::{
    classify, make_notification, make_request, make_response_err, make_response_ok,
    parse_diagnostics, Diagnostic, LspError, RpcMessage, METHOD_NOT_FOUND,
};

pub use process::LspCommandSpec;
pub(super) use process::SpawnedChild;
#[cfg(test)]
pub(super) use process::{push_stderr_line, require_pipe};

const MAX_SERVER_REPLY_QUEUE: usize = 64;

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, LspError>>>>>;
type DiagnosticsMap = Arc<Mutex<HashMap<String, Vec<Diagnostic>>>>;
type DocVersionsMap = Arc<Mutex<HashMap<String, i32>>>;
type SharedWriter = Arc<AsyncMutex<Pin<Box<dyn AsyncWrite + Send>>>>;

struct InboundState {
    reply_tx: mpsc::Sender<Vec<u8>>,
    pending: PendingMap,
    diagnostics: DiagnosticsMap,
    doc_versions: DocVersionsMap,
    diag_notify: Arc<Notify>,
}

/// Async JSON-RPC 2.0 session over arbitrary framed byte streams.
pub(super) struct RpcTransport {
    writer: SharedWriter,
    reply_tx: mpsc::Sender<Vec<u8>>,
    pending: PendingMap,
    diagnostics: DiagnosticsMap,
    doc_versions: DocVersionsMap,
    diag_notify: Arc<Notify>,
    next_id: AtomicI64,
    dead: Arc<AtomicBool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl RpcTransport {
    pub(super) fn start<R, W>(reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let writer: SharedWriter = Arc::new(AsyncMutex::new(Box::pin(writer)));
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: DiagnosticsMap = Arc::new(Mutex::new(HashMap::new()));
        let doc_versions: DocVersionsMap = Arc::new(Mutex::new(HashMap::new()));
        let diag_notify = Arc::new(Notify::new());
        let dead = Arc::new(AtomicBool::new(false));
        let (reply_tx, reply_rx) = mpsc::channel(MAX_SERVER_REPLY_QUEUE);
        let reply_task = tokio::spawn(reply_writer_loop(
            reply_rx,
            Arc::clone(&writer),
            Arc::clone(&dead),
        ));
        let inbound = InboundState {
            reply_tx: reply_tx.clone(),
            pending: Arc::clone(&pending),
            diagnostics: Arc::clone(&diagnostics),
            doc_versions: Arc::clone(&doc_versions),
            diag_notify: Arc::clone(&diag_notify),
        };
        let reader_task = tokio::spawn(reader_loop(reader, inbound, Arc::clone(&dead)));
        Self {
            writer,
            reply_tx,
            pending,
            diagnostics,
            doc_versions,
            diag_notify,
            next_id: AtomicI64::new(1),
            dead,
            tasks: Mutex::new(vec![reader_task, reply_task]),
        }
    }

    pub(super) fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    pub(super) fn cached_diagnostics(&self, uri: &str) -> Option<Vec<Diagnostic>> {
        self.diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(uri)
            .cloned()
    }

    pub(super) fn clear_diagnostics(&self, uri: &str) {
        self.diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(uri);
    }

    pub(super) fn set_doc_version(&self, uri: &str, version: i32) -> Option<i32> {
        self.doc_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.to_string(), version)
    }

    pub(super) fn restore_doc_version(&self, uri: &str, prev: Option<i32>) {
        let mut versions = self.doc_versions.lock().unwrap_or_else(|e| e.into_inner());
        match prev {
            Some(version) => {
                versions.insert(uri.to_string(), version);
            }
            None => {
                versions.remove(uri);
            }
        }
    }

    pub(super) fn diag_notify(&self) -> &Arc<Notify> {
        &self.diag_notify
    }

    async fn send_value_until(
        &self,
        value: &Value,
        deadline: Instant,
        method: &str,
        timeout: Duration,
    ) -> Result<(), LspError> {
        let body = value.to_string().into_bytes();
        let mut guard = match tokio::time::timeout_at(deadline, self.writer.lock()).await {
            Ok(guard) => guard,
            Err(_) => {
                self.dead.store(true, Ordering::SeqCst);
                return Err(LspError::Timeout {
                    method: method.to_string(),
                    timeout,
                });
            }
        };
        if self.is_dead() {
            return Err(LspError::Transport("LSP transport is closed".to_string()));
        }
        match tokio::time::timeout_at(deadline, write_frame(&mut *guard, &body)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => {
                self.dead.store(true, Ordering::SeqCst);
                Err(LspError::Transport(format!("write LSP frame failed: {e}")))
            }
            Err(_) => {
                self.dead.store(true, Ordering::SeqCst);
                Err(LspError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
        }
    }

    pub(super) async fn notify(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<(), LspError> {
        if self.is_dead() {
            return Err(LspError::Transport("LSP transport is closed".to_string()));
        }
        let deadline = Instant::now() + timeout;
        self.send_value_until(
            &make_notification(method, params),
            deadline,
            method,
            timeout,
        )
        .await
    }

    pub(super) async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, LspError> {
        if self.is_dead() {
            return Err(LspError::Transport("LSP transport is closed".to_string()));
        }
        let deadline = Instant::now() + timeout;
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        let req = make_request(id, method, params);
        if let Err(e) = self.send_value_until(&req, deadline, method, timeout).await {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }
        match tokio::time::timeout_at(deadline, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(LspError::Transport(
                "LSP server closed before replying".to_string(),
            )),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let cancel = make_notification("$/cancelRequest", json!({"id": id}));
                if let Ok(bytes) = serde_json::to_vec(&cancel) {
                    let _ = self.reply_tx.try_send(bytes);
                }
                Err(LspError::Timeout {
                    method: method.to_string(),
                    timeout,
                })
            }
        }
    }

    pub(super) fn stop_reader(&self) {
        self.dead.store(true, Ordering::SeqCst);
        let tasks: Vec<_> = self
            .tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect();
        for task in tasks {
            task.abort();
        }
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.diag_notify.notify_waiters();
    }
}

impl Drop for RpcTransport {
    fn drop(&mut self) {
        self.stop_reader();
    }
}

async fn reply_writer_loop(
    mut reply_rx: mpsc::Receiver<Vec<u8>>,
    writer: SharedWriter,
    dead: Arc<AtomicBool>,
) {
    while let Some(bytes) = reply_rx.recv().await {
        let mut guard = writer.lock().await;
        if dead.load(Ordering::SeqCst) || write_frame(&mut *guard, &bytes).await.is_err() {
            dead.store(true, Ordering::SeqCst);
            break;
        }
    }
}

async fn reader_loop<R: AsyncRead + Unpin>(reader: R, state: InboundState, dead: Arc<AtomicBool>) {
    let mut frames = FrameReader::new(reader);
    loop {
        match frames.read_frame().await {
            Ok(Frame::Body(body)) => {
                let Ok(value) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                if !dispatch_inbound(&value, &state) {
                    break;
                }
            }
            Ok(Frame::Malformed(reason)) => {
                tracing::debug!(%reason, "ignoring malformed LSP frame");
            }
            Ok(Frame::Unrecoverable(reason)) => {
                tracing::warn!(%reason, "closing LSP transport after unrecoverable frame");
                break;
            }
            Ok(Frame::Eof) | Err(_) => break,
        }
    }
    dead.store(true, Ordering::SeqCst);
    let waiters: Vec<_> = state
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .collect();
    for (_, tx) in waiters {
        let _ = tx.send(Err(LspError::Transport("LSP transport closed".to_string())));
    }
    state.diag_notify.notify_waiters();
}

fn handle_publish_diagnostics(params: &Value, state: &InboundState) {
    let Some(uri) = params.get("uri").and_then(Value::as_str) else {
        return;
    };
    let versions = state.doc_versions.lock().unwrap_or_else(|e| e.into_inner());
    let stale = params
        .get("version")
        .and_then(Value::as_i64)
        .is_some_and(|v| versions.get(uri).is_some_and(|cur| v < i64::from(*cur)));
    if !stale {
        state
            .diagnostics
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(uri.to_string(), parse_diagnostics(params));
        drop(versions);
        state.diag_notify.notify_waiters();
    }
}

fn dispatch_inbound(value: &Value, state: &InboundState) -> bool {
    match classify(value) {
        RpcMessage::Response { id, response } => {
            if let Some(req_id) = id.as_i64() {
                if let Some(tx) = state
                    .pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&req_id)
                {
                    let outcome = match response.error {
                        Some(err) => Err(LspError::Remote {
                            code: err.code,
                            message: err.message,
                        }),
                        None => Ok(response.result.unwrap_or(Value::Null)),
                    };
                    let _ = tx.send(outcome);
                }
            }
            true
        }
        RpcMessage::Notification { method, params }
            if method == "textDocument/publishDiagnostics" =>
        {
            handle_publish_diagnostics(&params, state);
            true
        }
        RpcMessage::Request { id, method, params } => {
            if let Ok(bytes) = serde_json::to_vec(&reply_for_server_request(id, &method, &params)) {
                if state.reply_tx.try_send(bytes).is_err() {
                    tracing::warn!(%method, "closing LSP transport after server reply queue overflow");
                    return false;
                }
            }
            true
        }
        RpcMessage::Notification { .. } | RpcMessage::Invalid => true,
    }
}

pub(super) fn reply_for_server_request(id: Value, method: &str, params: &Value) -> Value {
    match method {
        "workspace/configuration" => {
            let count = params
                .get("items")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            make_response_ok(id, Value::Array(vec![Value::Null; count]))
        }
        "client/registerCapability"
        | "client/unregisterCapability"
        | "window/workDoneProgress/create" => make_response_ok(id, Value::Null),
        _ => make_response_err(
            id,
            METHOD_NOT_FOUND,
            &format!("unsupported method: {method}"),
        ),
    }
}

#[cfg(test)]
mod review_r2_tests;
