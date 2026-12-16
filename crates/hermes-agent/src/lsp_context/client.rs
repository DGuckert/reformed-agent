//! Real stdio JSON-RPC LSP client with workspace confinement and bounded timeouts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Mutex as AsyncMutex;

use super::protocol::{
    parse_diagnostics, parse_hover, parse_locations, Diagnostic, HoverResult, Location, LspError,
};
use super::transport::{LspCommandSpec, RpcTransport, SpawnedChild};
use super::uri::{language_id_for_path, WorkspaceUriPolicy};

const DEFAULT_INIT_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_DIAGNOSTICS_WAIT: Duration = Duration::from_millis(150);
/// Default upper bound for pre-read LSP document synchronization (4 MiB).
pub const DEFAULT_MAX_DOCUMENT_BYTES: u64 = 4_194_304;

/// Timeout and workspace settings for [`LspClient`].
#[derive(Debug, Clone)]
pub struct LspClientConfig {
    pub workspace_root: PathBuf,
    pub init_timeout: Duration,
    pub request_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub diagnostics_wait: Duration,
    pub max_document_bytes: u64,
}

impl LspClientConfig {
    /// Construct a configuration for `workspace_root` with conservative defaults.
    pub fn new(workspace_root: impl Into<PathBuf>) -> Self {
        Self {
            workspace_root: workspace_root.into(),
            init_timeout: DEFAULT_INIT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            shutdown_timeout: DEFAULT_SHUTDOWN_TIMEOUT,
            diagnostics_wait: DEFAULT_DIAGNOSTICS_WAIT,
            max_document_bytes: DEFAULT_MAX_DOCUMENT_BYTES,
        }
    }
}

struct SyncedDoc {
    version: i32,
    text: String,
}

/// Real LSP client supporting `diagnostics`, `definition`, `references`, and `hover`.
pub struct LspClient {
    policy: WorkspaceUriPolicy,
    config: LspClientConfig,
    transport: RpcTransport,
    child: Option<SpawnedChild>,
    opened_docs: AsyncMutex<HashMap<String, SyncedDoc>>,
    supports_pull_diagnostics: AtomicBool,
    shutdown_sent: AtomicBool,
}

impl LspClient {
    /// Spawn a stdio language server process and run the `initialize`/`initialized` handshake.
    pub async fn spawn(spec: &LspCommandSpec, config: LspClientConfig) -> Result<Self, LspError> {
        let policy = WorkspaceUriPolicy::new(&config.workspace_root)?;
        let (child, stdout, stdin) = SpawnedChild::spawn(spec, policy.root())?;
        let transport = RpcTransport::start(stdout, stdin);
        Self::init_client(policy, config, transport, Some(child)).await
    }

    /// Connect to an LSP server over arbitrary async byte streams (for deterministic tests).
    pub async fn connect_io<R, W>(
        reader: R,
        writer: W,
        config: LspClientConfig,
    ) -> Result<Self, LspError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let policy = WorkspaceUriPolicy::new(&config.workspace_root)?;
        let transport = RpcTransport::start(reader, writer);
        Self::init_client(policy, config, transport, None).await
    }

    pub(super) async fn init_client(
        policy: WorkspaceUriPolicy,
        config: LspClientConfig,
        transport: RpcTransport,
        child: Option<SpawnedChild>,
    ) -> Result<Self, LspError> {
        let client = Self {
            policy,
            config,
            transport,
            child,
            opened_docs: AsyncMutex::new(HashMap::new()),
            supports_pull_diagnostics: AtomicBool::new(false),
            shutdown_sent: AtomicBool::new(false),
        };
        client.initialize().await?;
        Ok(client)
    }

    #[cfg(test)]
    pub(super) fn transport_cached_diagnostics(&self, uri: &str) -> Option<Vec<Diagnostic>> {
        self.transport.cached_diagnostics(uri)
    }

    /// Workspace URI confinement policy enforced by this client.
    pub fn policy(&self) -> &WorkspaceUriPolicy {
        &self.policy
    }

    async fn initialize(&self) -> Result<(), LspError> {
        let root_uri = self.policy.root_uri()?;
        let root_name = self
            .policy
            .root()
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("workspace");
        let params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "workspaceFolders": [{ "uri": root_uri, "name": root_name }],
            "capabilities": {
                "textDocument": {
                    "hover": { "contentFormat": ["markdown", "plaintext"] },
                    "definition": { "linkSupport": true },
                    "references": {},
                    "publishDiagnostics": { "versionSupport": true },
                    "diagnostic": {}
                }
            }
        });
        let result = self
            .transport
            .request("initialize", params, self.config.init_timeout)
            .await?;
        let has_pull = result
            .get("capabilities")
            .and_then(|c| c.get("diagnosticProvider"))
            .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
        self.supports_pull_diagnostics
            .store(has_pull, Ordering::SeqCst);
        self.transport
            .notify("initialized", json!({}), self.config.init_timeout)
            .await
    }

    async fn sync_text(&self, path: &Path, uri: &str, text: String) -> Result<bool, LspError> {
        let mut docs = self.opened_docs.lock().await;
        if let Some(doc) = docs.get_mut(uri) {
            if doc.text == text {
                return Ok(false);
            }
            let next_ver = doc.version + 1;
            let prev_ver = self.transport.set_doc_version(uri, next_ver);
            self.transport.clear_diagnostics(uri);
            let params = json!({
                "textDocument": { "uri": uri, "version": next_ver },
                "contentChanges": [{ "text": &text }],
            });
            if let Err(err) = self
                .transport
                .notify(
                    "textDocument/didChange",
                    params,
                    self.config.request_timeout,
                )
                .await
            {
                self.transport.restore_doc_version(uri, prev_ver);
                return Err(err);
            }
            doc.version = next_ver;
            doc.text = text;
            return Ok(true);
        }
        let prev_ver = self.transport.set_doc_version(uri, 1);
        let params = json!({
            "textDocument": {
                "uri": uri,
                "languageId": language_id_for_path(path),
                "version": 1,
                "text": &text,
            }
        });
        if let Err(err) = self
            .transport
            .notify("textDocument/didOpen", params, self.config.request_timeout)
            .await
        {
            self.transport.restore_doc_version(uri, prev_ver);
            return Err(err);
        }
        docs.insert(uri.to_string(), SyncedDoc { version: 1, text });
        Ok(true)
    }

    async fn sync_from_disk(&self, path: &Path, uri: &str) -> Result<bool, LspError> {
        let meta = tokio::fs::metadata(path)
            .await
            .map_err(|e| LspError::Transport(format!("failed to stat {}: {e}", path.display())))?;
        if meta.len() > self.config.max_document_bytes {
            return Err(LspError::Transport(format!(
                "file {} ({} bytes) exceeds LSP document limit ({} bytes)",
                path.display(),
                meta.len(),
                self.config.max_document_bytes
            )));
        }
        let text = tokio::fs::read_to_string(path)
            .await
            .map_err(|e| LspError::Transport(format!("failed to read {}: {e}", path.display())))?;
        self.sync_text(path, uri, text).await
    }

    /// Push updated document contents (`didOpen` or full `didChange`) for a confined target.
    pub async fn notify_change(&self, path_or_uri: &str, text: &str) -> Result<(), LspError> {
        let (path, uri) = self.policy.resolve_target(path_or_uri)?;
        let _ = self.sync_text(&path, &uri, text.to_string()).await?;
        Ok(())
    }

    /// Fetch diagnostics for a workspace-confined document (pull if advertised, else cached push).
    pub async fn diagnostics(&self, path_or_uri: &str) -> Result<Vec<Diagnostic>, LspError> {
        let (path, uri) = self.policy.resolve_target(path_or_uri)?;
        let _ = self.sync_from_disk(&path, &uri).await?;
        if self.supports_pull_diagnostics.load(Ordering::SeqCst) {
            let res = self
                .transport
                .request(
                    "textDocument/diagnostic",
                    json!({ "textDocument": { "uri": uri } }),
                    self.config.request_timeout,
                )
                .await?;
            return Ok(parse_diagnostics(&res));
        }
        if let Some(cached) = self.transport.cached_diagnostics(&uri) {
            return Ok(cached);
        }
        if !self.config.diagnostics_wait.is_zero() {
            let deadline = tokio::time::Instant::now() + self.config.diagnostics_wait;
            loop {
                let notified = self.transport.diag_notify().notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.transport.cached_diagnostics(&uri).is_some() || self.transport.is_dead() {
                    break;
                }
                if tokio::time::timeout_at(deadline, notified).await.is_err() {
                    break;
                }
            }
        }
        Ok(self.transport.cached_diagnostics(&uri).unwrap_or_default())
    }

    /// Query `textDocument/definition` and keep only locations inside the workspace root.
    pub async fn definition(
        &self,
        path_or_uri: &str,
        line: u32,
        character: u32,
    ) -> Result<Vec<Location>, LspError> {
        let (path, uri) = self.policy.resolve_target(path_or_uri)?;
        let _ = self.sync_from_disk(&path, &uri).await?;
        let res = self
            .transport
            .request(
                "textDocument/definition",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character }
                }),
                self.config.request_timeout,
            )
            .await?;
        Ok(self.filter_confined_locations(parse_locations(&res)))
    }

    /// Query `textDocument/references` and keep only locations inside the workspace root.
    pub async fn references(
        &self,
        path_or_uri: &str,
        line: u32,
        character: u32,
        include_declaration: bool,
    ) -> Result<Vec<Location>, LspError> {
        let (path, uri) = self.policy.resolve_target(path_or_uri)?;
        let _ = self.sync_from_disk(&path, &uri).await?;
        let res = self
            .transport
            .request(
                "textDocument/references",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character },
                    "context": { "includeDeclaration": include_declaration }
                }),
                self.config.request_timeout,
            )
            .await?;
        Ok(self.filter_confined_locations(parse_locations(&res)))
    }

    /// Query `textDocument/hover` for a workspace-confined position.
    pub async fn hover(
        &self,
        path_or_uri: &str,
        line: u32,
        character: u32,
    ) -> Result<Option<HoverResult>, LspError> {
        let (path, uri) = self.policy.resolve_target(path_or_uri)?;
        let _ = self.sync_from_disk(&path, &uri).await?;
        let res = self
            .transport
            .request(
                "textDocument/hover",
                json!({
                    "textDocument": { "uri": uri },
                    "position": { "line": line, "character": character }
                }),
                self.config.request_timeout,
            )
            .await?;
        Ok(parse_hover(&res))
    }

    fn filter_confined_locations(&self, locations: Vec<Location>) -> Vec<Location> {
        locations
            .into_iter()
            .filter_map(|mut loc| {
                let (_, canonical_uri) = self.policy.resolve_target(&loc.uri).ok()?;
                loc.uri = canonical_uri;
                Some(loc)
            })
            .collect()
    }

    /// Gracefully send `shutdown` + `exit`, waiting up to `shutdown_timeout` before killing child.
    pub async fn shutdown(&self) -> Result<(), LspError> {
        if self.shutdown_sent.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let res = if self.transport.is_dead() {
            Ok(())
        } else {
            let shutdown_res = self
                .transport
                .request("shutdown", Value::Null, self.config.shutdown_timeout)
                .await
                .map(|_| ());
            let _ = self
                .transport
                .notify("exit", Value::Null, self.config.shutdown_timeout)
                .await;
            shutdown_res
        };
        self.transport.stop_reader();
        if let Some(child) = &self.child {
            child.wait_or_kill(self.config.shutdown_timeout).await;
        }
        res
    }

    /// Bounded tail of recent stderr lines captured from a spawned LSP server.
    pub fn stderr_lines(&self) -> Vec<String> {
        self.child
            .as_ref()
            .map(SpawnedChild::stderr_lines)
            .unwrap_or_default()
    }
}
