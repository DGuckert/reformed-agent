//! LSP child-process launch validation, spawn and bounded stderr capture.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hermes_core::subprocess::CommandNoWindowExt;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, Command};
use tokio::task::JoinHandle;

use super::super::protocol::LspError;

const SHELL_METACHARS: &[char] = &[';', '|', '&', '$', '>', '<', '`', '\n', '\r', '"', '\''];
const MAX_STDERR_LINES: usize = 64;
const MAX_STDERR_LINE_CHARS: usize = 512;
pub(super) const MAX_STDERR_LINE_BYTES: usize = MAX_STDERR_LINE_CHARS * 4;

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
        && argv.iter().skip(1).any(|a| {
            a.strip_prefix(['/', '-'])
                .and_then(|r| r.as_bytes().first())
                .is_some_and(|b| matches!(b.to_ascii_lowercase(), b'c' | b'k'))
        });
    let is_ps = matches!(base, "powershell" | "pwsh")
        && argv.iter().skip(1).any(|a| {
            let low = a.to_ascii_lowercase();
            low.strip_prefix(['-', '/']).is_none_or(|r| {
                let flag = r.split_once(':').map_or(r, |(k, _)| k);
                "command".starts_with(flag) || "encodedcommand".starts_with(flag)
            })
        });
    if is_unix_shell || is_cmd || is_ps {
        return Err(LspError::InvalidSpec(
            "shell interpreter commands are rejected; pass the server argv directly".to_string(),
        ));
    }
    Ok(())
}

/// Owned child LSP process with bounded stderr capture and kill-on-drop cleanup.
pub(in super::super) struct SpawnedChild {
    pub(in super::super) child: Mutex<Option<Child>>,
    stderr_task: Mutex<Option<JoinHandle<()>>>,
    pub(in super::super) stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

pub(in super::super) fn require_pipe<T>(pipe: Option<T>, name: &str) -> Result<T, LspError> {
    pipe.ok_or_else(|| LspError::Spawn(format!("child {name} unavailable")))
}

impl SpawnedChild {
    pub(in super::super) fn spawn(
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
        validate_argv(&spec.argv)?;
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
        let stderr_task =
            stderr.map(|s| tokio::spawn(drain_stderr_bounded(s, Arc::clone(&stderr_tail))));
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

    pub(in super::super) async fn wait_or_kill(&self, grace: Duration) {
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

    pub(in super::super) fn stderr_lines(&self) -> Vec<String> {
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

pub(in super::super) fn push_stderr_line(tail: &mut VecDeque<String>, line: &str) {
    let bounded: String = line.chars().take(MAX_STDERR_LINE_CHARS).collect();
    if tail.len() >= MAX_STDERR_LINES {
        tail.pop_front();
    }
    tail.push_back(bounded);
}

fn flush_stderr_buf(tail: &Mutex<VecDeque<String>>, buf: &mut Vec<u8>) {
    let slice = buf.strip_suffix(b"\r").unwrap_or(buf);
    let line = String::from_utf8_lossy(slice);
    let mut guard = tail.lock().unwrap_or_else(|e| e.into_inner());
    push_stderr_line(&mut guard, &line);
    buf.clear();
}

pub(super) fn push_stderr_byte(buf: &mut Vec<u8>, byte: u8) {
    if buf.len() < MAX_STDERR_LINE_BYTES {
        buf.push(byte);
    }
}

pub(in super::super) async fn drain_stderr_bounded<R: AsyncRead + Unpin>(
    mut reader: R,
    tail: Arc<Mutex<VecDeque<String>>>,
) {
    let mut chunk = [0u8; 4096];
    let mut line_buf = Vec::new();
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        for &byte in &chunk[..n] {
            if byte == b'\n' {
                flush_stderr_buf(&tail, &mut line_buf);
            } else {
                push_stderr_byte(&mut line_buf, byte);
            }
        }
    }
    if !line_buf.is_empty() {
        flush_stderr_buf(&tail, &mut line_buf);
    }
}
