//! Stdio process management and async JSON-RPC transport for LSP servers.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::subprocess::CommandNoWindowExt;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;

use super::framing::{write_frame, Frame, FrameReader};
use super::protocol::{
    classify, make_notification, make_request, make_response_err, make_response_ok,
    parse_diagnostics, Diagnostic, LspError, RpcMessage, METHOD_NOT_FOUND,
};

const SHELL_METACHARS: &[char] = &[';', '|', '&', '$', '>', '<', '`', '\n', '\r', '"', '\''];
const MAX_STDERR_LINES: usize = 64;
const MAX_STDERR_LINE_CHARS: usize = 512;
const MAX_SERVER_REPLY_QUEUE: usize = 64;

/// Fixed-argv language-server launch specification; raw shell invocations are rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LspCommandSpec {
    pub argv: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
}

impl LspCommandSpec {
    /// Construct a validated command specification from an argument vector.
    pub fn new(argv: Vec<String>) -> Result<Self, LspError> {
        validate_argv(&argv)?;
        Ok(Self {
            argv,
            env: BTreeMap::new(),
            cwd: None,
        })
    }

    /// Attach additional environment variables overlaid on the scrubbed child environment.
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self
    }

    /// Override the spawned server's working directory (defaults to workspace root).
    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }
}

fn validate_argv(argv: &[String]) -> Result<(), LspError> {
    let Some(program) = argv.first() else {
        return Err(LspError::InvalidSpec("empty argv".to_string()));
    };
    if program.is_empty()
        || program
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || SHELL_METACHARS.contains(&c))
    {
        return Err(LspError::InvalidSpec(format!(
            "argv[0] must be a plain executable path, got {program:?}"
        )));
    }
    if argv.iter().any(|a| a.contains('\0')) {
        return Err(LspError::InvalidSpec(
            "argv entries must not contain NUL bytes".to_string(),
        ));
    }
    let stem = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    let base = stem.strip_suffix(".exe").unwrap_or(&stem);
    let is_unix_shell = matches!(base, "sh" | "bash" | "zsh" | "fish" | "dash")
        && argv.iter().skip(1).any(|a| {
            a == "-c" || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('c'))
        });
    let is_cmd = base == "cmd"
        && argv
            .iter()
            .any(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k"));
    let is_ps = matches!(base, "powershell" | "pwsh")
        && argv.iter().any(|a| {
            let low = a.to_ascii_lowercase();
            matches!(low.as_str(), "-c" | "-command" | "-enc" | "-encodedcommand")
        });
    if is_unix_shell || is_cmd || is_ps {
        return Err(LspError::InvalidSpec(
            "shell interpreter commands are rejected; pass the server argv directly".to_string(),
        ));
    }
    Ok(())
}

/// Owned child LSP process with bounded stderr capture and kill-on-drop cleanup.
pub(super) struct SpawnedChild {
    pub(super) child: Mutex<Option<Child>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    pub(super) stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

pub(super) fn require_pipe<T>(pipe: Option<T>, name: &str) -> Result<T, LspError> {
    pipe.ok_or_else(|| LspError::Spawn(format!("child {name} unavailable")))
}

impl SpawnedChild {
    pub(super) fn spawn(
        spec: &LspCommandSpec,
        workspace_root: &Path,
    ) -> Result<
        (
            Self,
            tokio::process::ChildStdout,
            tokio::process::ChildStdin,
        ),
        LspError,
    > {
        let mut cmd = Command::new(&spec.argv[0]);
        cmd.args(&spec.argv[1..])
            .env_clear()
            .envs(hermes_core::subprocess_env::hermes_subprocess_env(false))
            .envs(std::env::var_os("PATH").map(|p| ("PATH", p)))
            .envs(&spec.env)
            .current_dir(spec.cwd.as_deref().unwrap_or(workspace_root))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .suppress_windows_console();
        let mut child = cmd
            .spawn()
            .map_err(|e| LspError::Spawn(format!("{}: {e}", spec.argv[0])))?;
        let stdin = require_pipe(child.stdin.take(), "stdin")?;
        let stdout = require_pipe(child.stdout.take(), "stdout")?;
        let stderr = child.stderr.take();
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        let stderr_task = stderr.map(|s| spawn_stderr_drainer(s, Arc::clone(&stderr_tail)));
        Ok((
            Self {
                child: Mutex::new(Some(child)),
                stderr_task: Mutex::new(stderr_task),
                stderr_tail,
            },
            stdout,
            stdin,
        ))
    }

    pub(super) async fn wait_or_kill(&self, grace: Duration) {
        let child = self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child) = child {
            if tokio::time::timeout(grace, child.wait()).await.is_err() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        if let Some(task) = self
            .stderr_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
    }

    pub(super) fn stderr_lines(&self) -> Vec<String> {
        self.stderr_tail
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

impl Drop for SpawnedChild {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = child.start_kill();
        }
        if let Some(task) = self
            .stderr_task
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            task.abort();
        }
    }
}

pub(super) fn push_stderr_line(tail: &mut VecDeque<String>, line: &str) {
    let bounded: String = line.chars().take(MAX_STDERR_LINE_CHARS).collect();
    if tail.len() >= MAX_STDERR_LINES {
        tail.pop_front();
    }
    tail.push_back(bounded);
}

fn spawn_stderr_drainer(
    stderr: tokio::process::ChildStderr,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let mut guard = tail.lock().unwrap_or_else(|e| e.into_inner());
            push_stderr_line(&mut guard, &line);
        }
    })
}

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Result<Value, LspError>>>>>;
type DiagnosticsMap = Arc<Mutex<HashMap<String, Vec<Diagnostic>>>>;
type SharedWriter = Arc<AsyncMutex<Pin<Box<dyn AsyncWrite + Send>>>>;

/// Async JSON-RPC 2.0 session over arbitrary framed byte streams.
pub(super) struct RpcTransport {
    writer: SharedWriter,
    pending: PendingMap,
    diagnostics: DiagnosticsMap,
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
        let diag_notify = Arc::new(Notify::new());
        let dead = Arc::new(AtomicBool::new(false));
        let (reply_tx, reply_rx) = mpsc::channel(MAX_SERVER_REPLY_QUEUE);
        let reply_task = tokio::spawn(reply_writer_loop(
            reply_rx,
            Arc::clone(&writer),
            Arc::clone(&dead),
        ));
        let reader_task = tokio::spawn(reader_loop(
            reader,
            reply_tx,
            Arc::clone(&pending),
            Arc::clone(&diagnostics),
            Arc::clone(&diag_notify),
            Arc::clone(&dead),
        ));
        Self {
            writer,
            pending,
            diagnostics,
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

    pub(super) fn diag_notify(&self) -> &Arc<Notify> {
        &self.diag_notify
    }

    async fn send_value(&self, value: &Value) -> Result<(), LspError> {
        let body = serde_json::to_vec(value)
            .map_err(|e| LspError::Transport(format!("serialize JSON-RPC message: {e}")))?;
        let mut guard = self.writer.lock().await;
        if let Err(e) = write_frame(&mut *guard, &body).await {
            self.dead.store(true, Ordering::SeqCst);
            return Err(LspError::Transport(format!("write LSP frame failed: {e}")));
        }
        Ok(())
    }

    pub(super) async fn notify(&self, method: &str, params: Value) -> Result<(), LspError> {
        if self.is_dead() {
            return Err(LspError::Transport("LSP transport is closed".to_string()));
        }
        self.send_value(&make_notification(method, params)).await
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
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, tx);
        if let Err(e) = self.send_value(&make_request(id, method, params)).await {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(LspError::Transport(
                "LSP server closed before replying".to_string(),
            )),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(&id);
                let _ = self
                    .send_value(&make_notification("$/cancelRequest", json!({"id": id})))
                    .await;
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
        if write_frame(&mut *guard, &bytes).await.is_err() {
            dead.store(true, Ordering::SeqCst);
            break;
        }
    }
}

async fn reader_loop<R: AsyncRead + Unpin>(
    reader: R,
    reply_tx: mpsc::Sender<Vec<u8>>,
    pending: PendingMap,
    diagnostics: DiagnosticsMap,
    diag_notify: Arc<Notify>,
    dead: Arc<AtomicBool>,
) {
    let mut frames = FrameReader::new(reader);
    loop {
        match frames.read_frame().await {
            Ok(Frame::Body(body)) => {
                let Ok(value) = serde_json::from_slice::<Value>(&body) else {
                    continue;
                };
                dispatch_inbound(&value, &reply_tx, &pending, &diagnostics, &diag_notify);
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
    let waiters: Vec<_> = pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain()
        .collect();
    for (_, tx) in waiters {
        let _ = tx.send(Err(LspError::Transport("LSP transport closed".to_string())));
    }
    diag_notify.notify_waiters();
}

fn dispatch_inbound(
    value: &Value,
    reply_tx: &mpsc::Sender<Vec<u8>>,
    pending: &PendingMap,
    diagnostics: &DiagnosticsMap,
    diag_notify: &Notify,
) {
    match classify(value) {
        RpcMessage::Response { id, response } => {
            let Some(req_id) = id.as_i64() else { return };
            let waiter = pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&req_id);
            if let Some(tx) = waiter {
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
        RpcMessage::Notification { method, params }
            if method == "textDocument/publishDiagnostics" =>
        {
            if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                diagnostics
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(uri.to_string(), parse_diagnostics(&params));
                diag_notify.notify_waiters();
            }
        }
        RpcMessage::Request { id, method, .. } => {
            if let Ok(bytes) = serde_json::to_vec(&reply_for_server_request(id, &method)) {
                let _ = reply_tx.try_send(bytes);
            }
        }
        RpcMessage::Notification { .. } | RpcMessage::Invalid => {}
    }
}

pub(super) fn reply_for_server_request(id: Value, method: &str) -> Value {
    match method {
        "workspace/configuration" => make_response_ok(id, json!([{}])),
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
