//! Tool dispatch with parallel execution and crash-recovery write receipt fencing.
//!
//! Dispatches a batch of tool calls through the registry using `tokio::JoinSet`
//! for parallel execution, with configurable concurrency, budget enforcement, and
//! optional durable write-receipt fencing for side-effecting tool calls.
//!
//! Write-receipt fencing assumes single-process ownership of a `(state_root, session_id)`
//! journal: within a process, [`ActiveIntentGuard`] serialises concurrent calls sharing the
//! canonical journal path so a live `InFlight` intent is never clobbered, while a retry
//! after a crash transitions the abandoned `InFlight` intent to `OutcomeUnknown` with
//! `ReplayPolicy::DoNotReplay`.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use hermes_core::recovery_receipt::{
    RecoveryReceiptError, ReplayPolicy, WriteOutcome, WriteReceiptJournal, WriteReceiptRecord,
    MAX_ID_LEN,
};
use hermes_core::sync::MutexExt;
use hermes_core::{BudgetConfig, ToolCall, ToolResult};
use sha2::{Digest, Sha256};
use tokio::task::JoinSet;

use crate::registry::{ToolExecutionOutcome, ToolRegistry};
use crate::tools::tool_result_storage::{
    default_threshold_for_tool, enforce_turn_budget, maybe_persist_tool_result,
};

/// Environment variable specifying the durable state root for session write receipts.
pub const WRITE_RECEIPT_ROOT_ENV: &str = "HERMES_WRITE_RECEIPT_ROOT";
/// Environment variable specifying the session identifier for write receipts.
pub const WRITE_RECEIPT_SESSION_ID_ENV: &str = "HERMES_WRITE_RECEIPT_SESSION_ID";

const HASHED_ID_PREFIX: &str = "h256-";

static ACTIVE_INTENTS: LazyLock<Mutex<HashSet<(PathBuf, String)>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

/// Result of dispatching a single tool call, including timing information.
#[derive(Debug, Clone)]
pub struct DispatchedResult {
    /// The tool call ID.
    pub tool_call_id: String,
    /// The tool name that was called.
    pub tool_name: String,
    /// The result content (or error JSON).
    pub content: String,
    /// Whether the result is an error.
    pub is_error: bool,
    /// Time taken in milliseconds.
    pub duration_ms: u64,
}

impl From<DispatchedResult> for ToolResult {
    fn from(dr: DispatchedResult) -> Self {
        ToolResult {
            tool_call_id: dr.tool_call_id,
            content: dr.content,
            is_error: dr.is_error,
        }
    }
}

/// Returns `true` only when `name` (after canonical alias resolution) is
/// explicitly marked read-only in [`crate::mcp_hints::TOOL_HINTS`].
///
/// Unclassified, custom, and external MCP tools default to side-effecting
/// (fail-closed) so receipt fencing protects them against duplicate replay.
pub fn is_read_only_tool(name: &str) -> bool {
    let canonical = hermes_core::tool_schema::canonical_tool_name(name);
    crate::mcp_hints::mcp_tool_annotations(canonical)
        .is_some_and(|hints| hints.read_only_hint == Some(true))
}

/// Derive a deterministic, collision-free journal `intent_id` for `call_id`.
pub fn dispatch_intent_id(call_id: &str) -> Result<String, RecoveryReceiptError> {
    let trimmed = call_id.trim();
    if trimmed.is_empty() {
        return Err(RecoveryReceiptError::InvalidIdentifier {
            field: "intent_id",
            detail: "tool call id must not be empty when write receipts are enabled".to_string(),
        });
    }
    Ok(canonical_journal_id(trimmed))
}

/// Transition any lingering `InFlight` dispatch intents left behind by a crash
/// or abort to `OutcomeUnknown` (`ReplayPolicy::DoNotReplay`) and return all
/// unresolved records in deterministic `intent_id` order.
pub fn recover_interrupted_dispatches(
    journal: &WriteReceiptJournal,
) -> Result<Vec<WriteReceiptRecord>, RecoveryReceiptError> {
    let unresolved = journal.inspect_unresolved()?;
    let ts = now_ms();
    let mut out = Vec::with_capacity(unresolved.len());
    for record in unresolved {
        if matches!(record.outcome, WriteOutcome::InFlight) {
            let (updated, _) = journal.reconcile_after_restart(&record.intent_id, None, ts)?;
            out.push(updated);
        } else {
            out.push(record);
        }
    }
    Ok(out)
}

#[derive(Clone)]
enum ReceiptFencing {
    Disabled,
    Active(Arc<WriteReceiptJournal>),
    ConfigError(String),
}

struct ActiveIntentGuard {
    key: (PathBuf, String),
}

impl ActiveIntentGuard {
    fn try_acquire(journal_path: &Path, intent_id: &str) -> Option<Self> {
        let key = (canonical_journal_key(journal_path), intent_id.to_string());
        if ACTIVE_INTENTS.lock_or_recover().insert(key.clone()) {
            Some(Self { key })
        } else {
            None
        }
    }
}

impl Drop for ActiveIntentGuard {
    fn drop(&mut self) {
        ACTIVE_INTENTS.lock_or_recover().remove(&self.key);
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                out.push(comp.as_os_str());
            }
        }
    }
    out
}

fn canonical_journal_key(path: &Path) -> PathBuf {
    let abs = match (path.is_absolute(), std::env::current_dir()) {
        (false, Ok(cwd)) => cwd.join(path),
        _ => path.to_path_buf(),
    };
    let normalized = normalize_lexical(&abs);
    let mut best = normalized.clone();
    for ancestor in normalized.ancestors() {
        if let Ok(canonical) = std::fs::canonicalize(ancestor) {
            if let Ok(suffix) = normalized.strip_prefix(ancestor) {
                best = canonical.join(suffix);
            }
            break;
        }
    }
    best
}

fn sha256_hex(input: &[u8]) -> String {
    hex::encode(Sha256::digest(input))
}

fn is_safe_journal_id(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= MAX_ID_LEN
        && raw != "."
        && !raw.contains("..")
        && !raw.starts_with(HASHED_ID_PREFIX)
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn canonical_journal_id(raw: &str) -> String {
    if is_safe_journal_id(raw) {
        raw.to_string()
    } else {
        format!("{HASHED_ID_PREFIX}{}", sha256_hex(raw.as_bytes()))
    }
}

fn hash_tool_arguments(raw_args: &str, parsed: Option<&serde_json::Value>) -> String {
    match parsed {
        Some(val) => {
            let canonical = serde_json::to_string(val).unwrap_or_default();
            sha256_hex(format!("json:{canonical}").as_bytes())
        }
        None => sha256_hex(format!("raw:{raw_args}").as_bytes()),
    }
}

fn dispatch_idempotency_key(intent_id: &str, tool_name: &str, args_hash: &str) -> String {
    sha256_hex(format!("{intent_id}\0{tool_name}\0{args_hash}").as_bytes())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn configured_receipt_journal_from(
    root: Option<String>,
    session_id: Option<String>,
) -> ReceiptFencing {
    match (root, session_id) {
        (None, None) => ReceiptFencing::Disabled,
        (Some(root), Some(session_id)) => match WriteReceiptJournal::open(root, &session_id) {
            Ok(journal) => ReceiptFencing::Active(Arc::new(journal)),
            Err(err) => ReceiptFencing::ConfigError(err.to_string()),
        },
        (Some(_), None) => ReceiptFencing::ConfigError(format!(
            "{WRITE_RECEIPT_SESSION_ID_ENV} must be set when {WRITE_RECEIPT_ROOT_ENV} is configured"
        )),
        (None, Some(_)) => ReceiptFencing::ConfigError(format!(
            "{WRITE_RECEIPT_ROOT_ENV} must be set when {WRITE_RECEIPT_SESSION_ID_ENV} is configured"
        )),
    }
}

fn configured_receipt_journal() -> ReceiptFencing {
    configured_receipt_journal_from(
        non_empty_env(WRITE_RECEIPT_ROOT_ENV),
        non_empty_env(WRITE_RECEIPT_SESSION_ID_ENV),
    )
}

fn outcome_label(outcome: Option<&WriteOutcome>) -> &'static str {
    match outcome {
        Some(WriteOutcome::InFlight) => "in_flight",
        Some(WriteOutcome::Confirmed { .. }) => "confirmed",
        Some(WriteOutcome::Reconciled { .. }) => "reconciled",
        Some(WriteOutcome::OutcomeUnknown { .. }) => "outcome_unknown",
        None => "unresolved",
    }
}

fn do_not_replay_error(error: String, intent_id: Option<&str>) -> (String, bool) {
    let payload = match intent_id {
        Some(id) => serde_json::json!({
            "error": error, "replay_policy": ReplayPolicy::DoNotReplay, "intent_id": id,
        }),
        None => serde_json::json!({
            "error": error, "replay_policy": ReplayPolicy::DoNotReplay,
        }),
    };
    (payload.to_string(), true)
}

fn format_duplicate_refusal(tool: &str, intent_id: &str, outcome: Option<&WriteOutcome>) -> String {
    let p = ReplayPolicy::DoNotReplay;
    match outcome {
        Some(WriteOutcome::InFlight) => serde_json::json!({
            "error": format!("Refusing duplicate replay of side-effecting tool '{tool}': dispatch '{intent_id}' is already in flight"),
            "replay_policy": p, "intent_id": intent_id, "outcome": "in_flight",
        }),
        Some(WriteOutcome::Confirmed { receipt_id, summary, .. }) => serde_json::json!({
            "error": format!("Refusing duplicate replay of side-effecting tool '{tool}': intent '{intent_id}' already confirmed ({receipt_id})"),
            "replay_policy": p, "intent_id": intent_id, "outcome": "confirmed",
            "receipt_id": receipt_id, "summary": summary,
        }),
        Some(WriteOutcome::Reconciled { receipt_id, summary, .. }) => serde_json::json!({
            "error": format!("Refusing duplicate replay of side-effecting tool '{tool}': intent '{intent_id}' already reconciled ({receipt_id})"),
            "replay_policy": p, "intent_id": intent_id, "outcome": "reconciled",
            "receipt_id": receipt_id, "summary": summary,
        }),
        Some(WriteOutcome::OutcomeUnknown { reason, inspect_ref, .. }) => serde_json::json!({
            "error": format!("Refusing duplicate replay of side-effecting tool '{tool}': prior outcome unknown ({inspect_ref}): {reason}"),
            "replay_policy": p, "intent_id": intent_id, "outcome": "outcome_unknown",
            "inspect_ref": inspect_ref, "reason": reason,
        }),
        None => serde_json::json!({
            "error": format!("Refusing duplicate replay of side-effecting tool '{tool}': intent '{intent_id}' already recorded"),
            "replay_policy": p, "intent_id": intent_id, "outcome": "recorded",
        }),
    }
    .to_string()
}

fn refuse_duplicate_dispatch(
    journal: &WriteReceiptJournal,
    canonical_name: &str,
    intent_id: &str,
) -> String {
    let existing = match journal.get_record(intent_id).ok().flatten() {
        Some(record) if matches!(record.outcome, WriteOutcome::InFlight) => Some(
            journal
                .reconcile_after_restart(intent_id, None, now_ms())
                .map(|(updated, _)| updated)
                .unwrap_or(record),
        ),
        other => other,
    };
    format_duplicate_refusal(
        canonical_name,
        intent_id,
        existing.as_ref().map(|r| &r.outcome),
    )
}

fn settle_dispatch_outcome(
    journal: &WriteReceiptJournal,
    tool: &str,
    intent_id: &str,
    outcome: ToolExecutionOutcome,
) -> (String, bool) {
    let ts = now_ms();
    match outcome {
        ToolExecutionOutcome::Success(content) => {
            let receipt_id = format!(
                "ok-{}",
                &sha256_hex(format!("{intent_id}\0{content}").as_bytes())[..32]
            );
            let summary = format!("tool '{tool}' completed ({} bytes)", content.len());
            match journal.record_confirmed(intent_id, &receipt_id, &summary, ts) {
                Ok(_) => (content, false),
                Err(err) => {
                    let persisted = journal.get_record(intent_id).ok().flatten();
                    let state = outcome_label(persisted.as_ref().map(|r| &r.outcome));
                    let body = serde_json::json!({
                        "error": format!("Side-effecting tool '{tool}' executed but failed to settle write receipt '{intent_id}': {err}"),
                        "replay_policy": ReplayPolicy::DoNotReplay,
                        "intent_id": intent_id,
                        "outcome": state,
                    });
                    (body.to_string(), true)
                }
            }
        }
        ToolExecutionOutcome::Error(content) => {
            let reason = format!("tool '{tool}' returned an error before confirmation");
            if let Err(err) = journal.record_outcome_unknown(intent_id, &reason, ts) {
                tracing::warn!(tool, intent_id, error = %err, "Failed to mark errored dispatch as OutcomeUnknown");
            }
            (content, true)
        }
    }
}

async fn execute_fenced_call(
    call: &ToolCall,
    canonical_name: &str,
    registry: &ToolRegistry,
    journal: &WriteReceiptJournal,
) -> (String, bool) {
    let intent_id = match dispatch_intent_id(&call.id) {
        Ok(id) => id,
        Err(err) => {
            return do_not_replay_error(
                format!("Refusing side-effecting tool '{canonical_name}': {err}"),
                None,
            );
        }
    };
    let Some(_active_guard) = ActiveIntentGuard::try_acquire(journal.path(), &intent_id) else {
        return (
            format_duplicate_refusal(canonical_name, &intent_id, Some(&WriteOutcome::InFlight)),
            true,
        );
    };
    let parsed = serde_json::from_str::<serde_json::Value>(&call.function.arguments).ok();
    let args_hash = hash_tool_arguments(&call.function.arguments, parsed.as_ref());
    let parsed_args = parsed.unwrap_or(serde_json::Value::Null);
    let journal_tool = canonical_journal_id(canonical_name);
    let key = dispatch_idempotency_key(&intent_id, canonical_name, &args_hash);
    match journal.record_dispatch(&intent_id, &journal_tool, &key, &args_hash, now_ms()) {
        Ok(_) => {
            let outcome = registry
                .dispatch_async_outcome(&call.function.name, parsed_args)
                .await;
            settle_dispatch_outcome(journal, canonical_name, &intent_id, outcome)
        }
        Err(RecoveryReceiptError::DuplicateDispatch { .. }) => (
            refuse_duplicate_dispatch(journal, canonical_name, &intent_id),
            true,
        ),
        Err(err) => do_not_replay_error(
            format!("Refusing side-effecting tool '{canonical_name}': failed to record write receipt: {err}"),
            Some(&intent_id),
        ),
    }
}

async fn run_call(
    call: ToolCall,
    registry: Arc<ToolRegistry>,
    fencing: ReceiptFencing,
) -> DispatchedResult {
    let start = Instant::now();
    let canonical = hermes_core::tool_schema::canonical_tool_name(&call.function.name);
    let needs_fence = !is_read_only_tool(canonical) && registry.get_tool(canonical).is_some();
    let (content, is_error) = match &fencing {
        ReceiptFencing::Active(journal) if needs_fence => {
            execute_fenced_call(&call, canonical, &registry, journal).await
        }
        ReceiptFencing::ConfigError(detail) if needs_fence => do_not_replay_error(
            format!("Refusing side-effecting tool '{canonical}': invalid write receipt configuration: {detail}"),
            None,
        ),
        _ => {
            let parsed_args = call
                .function
                .arguments
                .parse()
                .unwrap_or(serde_json::Value::Null);
            let outcome = registry
                .dispatch_async_outcome(&call.function.name, parsed_args)
                .await;
            let is_error = outcome.is_error();
            (outcome.into_content(), is_error)
        }
    };
    DispatchedResult {
        tool_call_id: call.id,
        tool_name: call.function.name,
        content,
        is_error,
        duration_ms: start.elapsed().as_millis() as u64,
    }
}

fn collect_join_result(
    res: Result<DispatchedResult, tokio::task::JoinError>,
    budget: &BudgetConfig,
    results: &mut Vec<ToolResult>,
) {
    match res {
        Ok(dr) => {
            let content = maybe_persist_tool_result(
                &dr.content,
                &dr.tool_name,
                &dr.tool_call_id,
                default_threshold_for_tool(&dr.tool_name, budget.max_result_size_chars),
            );
            results.push(ToolResult {
                tool_call_id: dr.tool_call_id,
                content,
                is_error: dr.is_error,
            });
        }
        Err(e) => results.push(ToolResult::err("unknown", format!("Task join error: {e}"))),
    }
}

async fn dispatch_tools_inner(
    calls: Vec<ToolCall>,
    registry: Arc<ToolRegistry>,
    budget: BudgetConfig,
    pool_size: usize,
    fencing: ReceiptFencing,
) -> Vec<ToolResult> {
    let concurrency = pool_size.max(1);
    let mut join_set = JoinSet::new();
    let mut results = Vec::new();
    for call in calls {
        let (registry, fencing) = (registry.clone(), fencing.clone());
        join_set.spawn(async move { run_call(call, registry, fencing).await });
        if join_set.len() >= concurrency {
            if let Some(res) = join_set.join_next().await {
                collect_join_result(res, &budget, &mut results);
            }
        }
    }
    while let Some(res) = join_set.join_next().await {
        collect_join_result(res, &budget, &mut results);
    }
    enforce_turn_budget(&mut results, &budget);
    results
}

async fn dispatch_single_inner(
    call: ToolCall,
    registry: Arc<ToolRegistry>,
    max_result_size_chars: usize,
    fencing: ReceiptFencing,
) -> ToolResult {
    let dr = run_call(call, registry, fencing).await;
    let content = maybe_persist_tool_result(
        &dr.content,
        &dr.tool_name,
        &dr.tool_call_id,
        default_threshold_for_tool(&dr.tool_name, max_result_size_chars),
    );
    ToolResult {
        tool_call_id: dr.tool_call_id,
        content,
        is_error: dr.is_error,
    }
}

/// Dispatch multiple tool calls in parallel through the registry.
///
/// Uses `tokio::JoinSet` with a configurable pool size for concurrency control.
/// Results are truncated according to the budget config. When
/// `HERMES_WRITE_RECEIPT_ROOT` and `HERMES_WRITE_RECEIPT_SESSION_ID` are set,
/// side-effecting tool calls are fenced through [`WriteReceiptJournal`] under
/// single-process session ownership.
pub async fn dispatch_tools(
    calls: Vec<ToolCall>,
    registry: Arc<ToolRegistry>,
    budget: BudgetConfig,
    pool_size: usize,
) -> Vec<ToolResult> {
    let fencing = configured_receipt_journal();
    dispatch_tools_inner(calls, registry, budget, pool_size, fencing).await
}

/// Dispatch multiple tool calls in parallel with an explicit optional write
/// receipt journal for crash-recovery replay fencing (single-process session
/// ownership).
pub async fn dispatch_tools_with_receipts(
    calls: Vec<ToolCall>,
    registry: Arc<ToolRegistry>,
    budget: BudgetConfig,
    pool_size: usize,
    receipts: Option<Arc<WriteReceiptJournal>>,
) -> Vec<ToolResult> {
    let fencing = receipts.map_or(ReceiptFencing::Disabled, ReceiptFencing::Active);
    dispatch_tools_inner(calls, registry, budget, pool_size, fencing).await
}

/// Dispatch a single tool call through the registry (convenience wrapper).
///
/// Honors `HERMES_WRITE_RECEIPT_ROOT` and `HERMES_WRITE_RECEIPT_SESSION_ID`
/// when configured (single-process session ownership).
pub async fn dispatch_single(
    call: ToolCall,
    registry: Arc<ToolRegistry>,
    max_result_size_chars: usize,
) -> ToolResult {
    let fencing = configured_receipt_journal();
    dispatch_single_inner(call, registry, max_result_size_chars, fencing).await
}

/// Dispatch a single tool call with an explicit optional write receipt journal
/// for crash-recovery replay fencing (single-process session ownership).
pub async fn dispatch_single_with_receipts(
    call: ToolCall,
    registry: Arc<ToolRegistry>,
    max_result_size_chars: usize,
    receipts: Option<Arc<WriteReceiptJournal>>,
) -> ToolResult {
    let fencing = receipts.map_or(ReceiptFencing::Disabled, ReceiptFencing::Active);
    dispatch_single_inner(call, registry, max_result_size_chars, fencing).await
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
