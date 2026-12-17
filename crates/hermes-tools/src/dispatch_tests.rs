use super::*;

use async_trait::async_trait;
use hermes_core::recovery_receipt::ExternalReceipt;
use hermes_core::{tool_schema, FunctionCall, JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::tools::tool_result_storage::PERSISTED_OUTPUT_TAG;

struct LargeHandler;

#[async_trait]
impl ToolHandler for LargeHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok(format!("large-start-{}", "x".repeat(5_000)))
    }

    fn schema(&self) -> ToolSchema {
        tool_schema("large", "Large test output", JsonSchema::new("object"))
    }
}

#[test]
fn test_dispatched_result_conversion() {
    let dr = DispatchedResult {
        tool_call_id: "call_1".to_string(),
        tool_name: "test".to_string(),
        content: "result".to_string(),
        is_error: false,
        duration_ms: 100,
    };
    let tr: ToolResult = dr.into();
    assert_eq!(tr.tool_call_id, "call_1");
    assert!(!tr.is_error);
}

#[tokio::test]
async fn dispatch_batch_preserves_call_ids_and_reports_missing_tools() {
    let registry = Arc::new(ToolRegistry::new());
    register_test_tool(&registry, "large", Arc::new(LargeHandler));
    let calls: Vec<ToolCall> = [
        ("first", "large"),
        ("unknown-tool", "fixture-missing"),
        ("last", "large"),
    ]
    .into_iter()
    .map(|(id, name)| make_call(id, name, "{}"))
    .collect();

    for pool_size in [0, 2] {
        let results = dispatch_tools(
            calls.clone(),
            registry.clone(),
            BudgetConfig::default(),
            pool_size,
        )
        .await;
        assert_eq!(results.len(), calls.len());
        for call in &calls {
            let result = results.iter().find(|r| r.tool_call_id == call.id).unwrap();
            let content: Value = serde_json::from_str(&result.content).unwrap();
            if call.id == "unknown-tool" {
                assert!(result.is_error);
                assert_eq!(content["error"], "Tool not found: fixture-missing");
            } else {
                assert!(!result.is_error);
                assert_eq!(
                    content["result"].as_str().unwrap(),
                    format!("large-start-{}", "x".repeat(5_000))
                );
            }
        }
    }
}

#[test]
fn dispatch_single_persists_oversized_result() {
    let _guard = crate::test_env::lock_env();
    let tmp = tempfile::tempdir().expect("tempdir");
    std::env::set_var("HERMES_TOOL_RESULT_STORAGE_DIR", tmp.path());

    let registry = Arc::new(ToolRegistry::new());
    register_test_tool(&registry, "large", Arc::new(LargeHandler));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    let result = runtime.block_on(dispatch_single(
        make_call("large_call", "large", "{}"),
        registry,
        100,
    ));

    assert!(result.content.contains(PERSISTED_OUTPUT_TAG));
    assert!(result.content.contains("large-start"));
    let persisted =
        std::fs::read_to_string(tmp.path().join("large_call.txt")).expect("persisted result");
    assert!(persisted.contains("large-start-"));
    assert!(persisted.contains(&"x".repeat(5_000)));
    std::env::remove_var("HERMES_TOOL_RESULT_STORAGE_DIR");
}

struct JsonErrorTextHandler;

#[async_trait]
impl ToolHandler for JsonErrorTextHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok(r#"{"error":"literal-payload-from-ok-handler"}"#.to_string())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(
            "json_err_ok",
            "Returns JSON starting with error key as Ok",
            JsonSchema::new("object"),
        )
    }
}

#[tokio::test]
async fn dispatch_uses_typed_outcome_instead_of_string_sniffing() {
    let registry = Arc::new(ToolRegistry::new());
    register_test_tool(&registry, "json_err_ok", Arc::new(JsonErrorTextHandler));
    let call = make_call("c1", "json_err_ok", "{}");

    let single = dispatch_single(call.clone(), registry.clone(), 10_000).await;
    assert!(!single.is_error);

    let batch = dispatch_tools(vec![call], registry, BudgetConfig::default(), 2).await;
    assert_eq!(batch.len(), 1);
    assert!(!batch[0].is_error);
}

struct PanickingHandler;

#[async_trait]
impl ToolHandler for PanickingHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        panic!("simulated tool panic");
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(
            "panicking_tool",
            "Panics on execute",
            JsonSchema::new("object"),
        )
    }
}

#[tokio::test]
async fn dispatch_tools_maps_panicking_task_to_join_error_result() {
    let registry = Arc::new(ToolRegistry::new());
    register_test_tool(&registry, "panicking_tool", Arc::new(PanickingHandler));
    let batch = dispatch_tools(
        vec![make_call("c-panic", "panicking_tool", "{}")],
        registry,
        BudgetConfig::default(),
        2,
    )
    .await;
    assert_eq!(batch.len(), 1);
    assert!(batch[0].is_error);
    assert!(batch[0].content.contains("Task join error"));
}

fn register_test_tool(registry: &ToolRegistry, name: &str, handler: Arc<dyn ToolHandler>) {
    registry.register(
        name,
        "test",
        handler.schema(),
        handler,
        Arc::new(|| true),
        vec![],
        false,
        name,
        "",
        None,
    );
}

fn make_call(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        function: FunctionCall {
            name: name.to_string(),
            arguments: args.to_string(),
        },
        extra_content: None,
    }
}

struct CountingHandler {
    name: String,
    hits: Arc<AtomicUsize>,
    fail: bool,
}

#[async_trait]
impl ToolHandler for CountingHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        let n = self.hits.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail {
            Err(ToolError::ExecutionFailed(format!("failed attempt {n}")))
        } else {
            Ok(format!("ok-{n}"))
        }
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(&self.name, "Counting handler", JsonSchema::new("object"))
    }
}

fn counting_handler(name: &str, fail: bool) -> (Arc<dyn ToolHandler>, Arc<AtomicUsize>) {
    let hits = Arc::new(AtomicUsize::new(0));
    let handler: Arc<dyn ToolHandler> = Arc::new(CountingHandler {
        name: name.to_string(),
        hits: hits.clone(),
        fail,
    });
    (handler, hits)
}

#[test]
fn receipt_helpers_classify_tools_and_canonicalize_ids_and_args() {
    for ro in [
        "read_file",
        "search_files",
        "web_search",
        "ha_get_state",
        "skills_list",
    ] {
        assert!(is_read_only_tool(ro), "{ro} should be read-only");
    }
    for rw in [
        "write_file",
        "patch",
        "terminal",
        "send_message",
        "cronjob_manage",
        "mcp__srv__create_issue",
        "unclassified_custom",
    ] {
        assert!(!is_read_only_tool(rw), "{rw} should require fencing");
    }

    assert_eq!(dispatch_intent_id("call_1").unwrap(), "call_1");
    assert!(dispatch_intent_id("   ").is_err());
    assert!(dispatch_intent_id("functions.write:0")
        .unwrap()
        .starts_with(HASHED_ID_PREFIX));
    assert_ne!(dispatch_intent_id("h256-spoof").unwrap(), "h256-spoof");
    assert!(dispatch_intent_id(&"a".repeat(MAX_ID_LEN + 1))
        .unwrap()
        .starts_with(HASHED_ID_PREFIX));

    let v1: Value = serde_json::from_str(r#"{"a":1,"b":2}"#).unwrap();
    let v2: Value = serde_json::from_str(r#"{ "b": 2, "a": 1 }"#).unwrap();
    let v3: Value = serde_json::from_str(r#"{"a":1,"b":3}"#).unwrap();
    assert_eq!(
        hash_tool_arguments(r#"{"a":1,"b":2}"#, Some(&v1)),
        hash_tool_arguments(r#"{ "b": 2, "a": 1 }"#, Some(&v2))
    );
    assert_ne!(
        hash_tool_arguments(r#"{"a":1,"b":2}"#, Some(&v1)),
        hash_tool_arguments(r#"{"a":1,"b":3}"#, Some(&v3))
    );
    assert_ne!(
        hash_tool_arguments("not-json", None),
        hash_tool_arguments("null", Some(&Value::Null))
    );
}

#[test]
fn duplicate_refusal_and_outcome_label_cover_every_variant() {
    let cases = [
        (Some(WriteOutcome::InFlight), "in_flight", "in_flight"),
        (
            Some(WriteOutcome::Confirmed {
                receipt_id: "ok-1".into(),
                summary: "done".into(),
                confirmed_at_ms: 1,
            }),
            "confirmed",
            "confirmed",
        ),
        (
            Some(WriteOutcome::Reconciled {
                receipt_id: "ext-1".into(),
                summary: "matched".into(),
                reconciled_at_ms: 2,
            }),
            "reconciled",
            "reconciled",
        ),
        (
            Some(WriteOutcome::OutcomeUnknown {
                reason: "lost".into(),
                inspect_ref: "receipt:s:i".into(),
                marked_at_ms: 3,
            }),
            "outcome_unknown",
            "outcome_unknown",
        ),
        (None, "recorded", "unresolved"),
    ];
    for (outcome, refusal_state, label) in cases {
        assert_eq!(outcome_label(outcome.as_ref()), label);
        let parsed: Value = serde_json::from_str(&format_duplicate_refusal(
            "write_file",
            "i",
            outcome.as_ref(),
        ))
        .unwrap();
        assert_eq!(parsed["replay_policy"], "do_not_replay");
        assert_eq!(parsed["outcome"], refusal_state);
        assert_eq!(parsed["intent_id"], "i");
    }
}

#[test]
fn canonical_journal_key_converges_aliases_and_relative_paths() {
    let root = tempfile::tempdir().unwrap();
    let sub = root.path().join("child");
    std::fs::create_dir(&sub).unwrap();
    let direct = WriteReceiptJournal::open(root.path(), "sess-a").unwrap();
    let via_dot = WriteReceiptJournal::open(root.path().join("."), "sess-a").unwrap();
    let via_parent = WriteReceiptJournal::open(sub.join(".."), "sess-a").unwrap();
    assert_eq!(
        canonical_journal_key(direct.path()),
        canonical_journal_key(via_dot.path())
    );
    assert_eq!(
        canonical_journal_key(direct.path()),
        canonical_journal_key(via_parent.path())
    );

    let cwd = std::env::current_dir().unwrap();
    let rel_key = canonical_journal_key(Path::new("./sessions/sess-rel/write_receipts.json"));
    let abs_key = canonical_journal_key(&cwd.join("sessions/sess-rel/write_receipts.json"));
    assert_eq!(rel_key, abs_key);
    assert_eq!(normalize_lexical(Path::new("./a/../b")), PathBuf::from("b"));
}

#[tokio::test]
async fn fenced_dispatch_settles_blocks_replays_and_allows_distinct_calls() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-clean").unwrap());
    let registry = Arc::new(ToolRegistry::new());
    let (write_handler, hits) = counting_handler("write_file", false);
    register_test_tool(&registry, "write_file", write_handler);
    let call = |id| make_call(id, "write_file", r#"{"path":"a"}"#);

    let first = dispatch_tools_with_receipts(
        vec![call("call_1")],
        registry.clone(),
        BudgetConfig::default(),
        2,
        Some(journal.clone()),
    )
    .await;
    assert!(!first[0].is_error && hits.load(Ordering::SeqCst) == 1);
    assert!(matches!(
        journal.get_record("call_1").unwrap().unwrap().outcome,
        WriteOutcome::Confirmed { ref receipt_id, ref summary, .. }
            if receipt_id.starts_with("ok-") && summary.contains("write_file")
    ));

    let replay = dispatch_single_with_receipts(
        call("call_1"),
        registry.clone(),
        10_000,
        Some(journal.clone()),
    )
    .await;
    let replay_json: Value = serde_json::from_str(&replay.content).unwrap();
    assert!(replay.is_error && hits.load(Ordering::SeqCst) == 1);
    assert_eq!(replay_json["replay_policy"], "do_not_replay");
    assert_eq!(replay_json["outcome"], "confirmed");

    let second =
        dispatch_single_with_receipts(call("call_2"), registry.clone(), 10_000, Some(journal))
            .await;
    assert!(!second.is_error && hits.load(Ordering::SeqCst) == 2);

    let unfenced = dispatch_tools_with_receipts(
        vec![call("call_1")],
        registry,
        BudgetConfig::default(),
        2,
        None,
    )
    .await;
    assert!(!unfenced[0].is_error && hits.load(Ordering::SeqCst) == 3);
}

#[tokio::test]
async fn fenced_dispatch_bypasses_readonly_and_missing_and_hashes_unsafe_ids() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-ro").unwrap());
    let registry = Arc::new(ToolRegistry::new());
    let (read_handler, read_hits) = counting_handler("read_file", false);
    let (custom_handler, custom_hits) = counting_handler("ns:custom/write", false);
    register_test_tool(&registry, "read_file", read_handler);
    register_test_tool(&registry, "ns:custom/write", custom_handler);

    for _ in 0..2 {
        let res = dispatch_single_with_receipts(
            make_call("ro_1", "read_file", r#"{"path":"a"}"#),
            registry.clone(),
            10_000,
            Some(journal.clone()),
        )
        .await;
        assert!(!res.is_error);
    }
    assert_eq!(read_hits.load(Ordering::SeqCst), 2);
    assert_eq!(journal.get_record("ro_1").unwrap(), None);

    let missing = dispatch_single_with_receipts(
        make_call("missing_1", "no_such_tool", "{}"),
        registry.clone(),
        10_000,
        Some(journal.clone()),
    )
    .await;
    assert!(missing.is_error && missing.content.contains("Tool not found"));
    assert_eq!(journal.get_record("missing_1").unwrap(), None);

    let custom = dispatch_single_with_receipts(
        make_call("call:unsafe/1", "ns:custom/write", "{}"),
        registry.clone(),
        10_000,
        Some(journal.clone()),
    )
    .await;
    let replay = dispatch_single_with_receipts(
        make_call("call:unsafe/1", "ns:custom/write", "{}"),
        registry,
        10_000,
        Some(journal),
    )
    .await;
    assert!(!custom.is_error && replay.is_error);
    assert_eq!(custom_hits.load(Ordering::SeqCst), 1);
}

struct BlockingHandler {
    name: String,
    hits: Arc<AtomicUsize>,
    entered: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ToolHandler for BlockingHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        self.entered.notify_one();
        self.release.notified().await;
        Ok("released".to_string())
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(&self.name, "Blocking handler", JsonSchema::new("object"))
    }
}

fn setup_blocking_registry() -> (
    Arc<ToolRegistry>,
    Arc<AtomicUsize>,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
) {
    let registry = Arc::new(ToolRegistry::new());
    let hits = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    register_test_tool(
        &registry,
        "send_message",
        Arc::new(BlockingHandler {
            name: "send_message".into(),
            hits: hits.clone(),
            entered: entered.clone(),
            release: release.clone(),
        }),
    );
    (registry, hits, entered, release)
}

#[tokio::test]
async fn crash_before_ack_surfaces_unknown_outcome_and_blocks_replay() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-crash").unwrap());
    let (registry, hits, entered, _release) = setup_blocking_registry();

    let handle = tokio::spawn(dispatch_tools_with_receipts(
        vec![make_call("crash_1", "send_message", r#"{"to":"ops"}"#)],
        registry.clone(),
        BudgetConfig::default(),
        2,
        Some(journal.clone()),
    ));
    entered.notified().await;
    assert_eq!(
        journal.get_record("crash_1").unwrap().unwrap().outcome,
        WriteOutcome::InFlight
    );
    handle.abort();
    let _ = handle.await;

    let restarted = Arc::new(WriteReceiptJournal::open(root.path(), "sess-crash").unwrap());
    let retry = dispatch_single_with_receipts(
        make_call("crash_1", "send_message", r#"{"to":"ops"}"#),
        registry,
        10_000,
        Some(restarted),
    )
    .await;
    assert!(retry.is_error && hits.load(Ordering::SeqCst) == 1);
    let retry_json: Value = serde_json::from_str(&retry.content).unwrap();
    assert_eq!(retry_json["replay_policy"], "do_not_replay");
    assert_eq!(retry_json["outcome"], "outcome_unknown");
    assert_eq!(retry_json["inspect_ref"], "receipt:sess-crash:crash_1");
}

#[tokio::test]
async fn recover_interrupted_dispatches_and_reconciled_replay_refusal() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-rec").unwrap());
    journal
        .record_dispatch("inflight_a", "send_message", "idem-a", "hash-a", 1)
        .unwrap();
    journal
        .record_dispatch("unknown_b", "send_message", "idem-b", "hash-b", 2)
        .unwrap();
    journal
        .record_outcome_unknown("unknown_b", "prior error", 3)
        .unwrap();

    let unresolved = recover_interrupted_dispatches(&journal).unwrap();
    let ids: Vec<&str> = unresolved.iter().map(|r| r.intent_id.as_str()).collect();
    assert_eq!(ids, vec!["inflight_a", "unknown_b"]);
    assert!(unresolved
        .iter()
        .all(|r| matches!(r.outcome, WriteOutcome::OutcomeUnknown { .. })));

    journal
        .reconcile_after_restart(
            "inflight_a",
            Some(ExternalReceipt {
                receipt_id: "ext-42".into(),
                idempotency_key: "idem-a".into(),
                summary: "delivered externally".into(),
            }),
            99,
        )
        .unwrap();
    let registry = Arc::new(ToolRegistry::new());
    let (handler, hits) = counting_handler("send_message", false);
    register_test_tool(&registry, "send_message", handler);
    let after = dispatch_single_with_receipts(
        make_call("inflight_a", "send_message", "{}"),
        registry,
        10_000,
        Some(journal),
    )
    .await;
    let rec_json: Value = serde_json::from_str(&after.content).unwrap();
    assert!(after.is_error && hits.load(Ordering::SeqCst) == 0);
    assert_eq!(rec_json["outcome"], "reconciled");
    assert_eq!(rec_json["receipt_id"], "ext-42");
}

#[tokio::test]
async fn concurrent_in_flight_duplicate_through_aliased_path_does_not_clobber_winner() {
    let root = tempfile::tempdir().unwrap();
    let child = root.path().join("alias_dir");
    std::fs::create_dir(&child).unwrap();
    let journal_a = Arc::new(WriteReceiptJournal::open(root.path(), "sess-live").unwrap());
    let journal_alias = Arc::new(WriteReceiptJournal::open(child.join(".."), "sess-live").unwrap());
    let (registry, hits, entered, release) = setup_blocking_registry();

    let winner = tokio::spawn(dispatch_single_with_receipts(
        make_call("live_1", "send_message", "{}"),
        registry.clone(),
        10_000,
        Some(journal_a.clone()),
    ));
    entered.notified().await;
    let dup_live = dispatch_single_with_receipts(
        make_call("live_1", "send_message", "{}"),
        registry,
        10_000,
        Some(journal_alias),
    )
    .await;
    let dup_json: Value = serde_json::from_str(&dup_live.content).unwrap();
    assert!(dup_live.is_error);
    assert_eq!(dup_json["outcome"], "in_flight");
    assert_eq!(dup_json["replay_policy"], "do_not_replay");
    release.notify_one();
    assert!(!winner.await.unwrap().is_error);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(matches!(
        journal_a.get_record("live_1").unwrap().unwrap().outcome,
        WriteOutcome::Confirmed { .. }
    ));
}

#[tokio::test]
async fn fenced_dispatch_marks_handler_errors_unknown_and_refuses_replay() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-err").unwrap());
    let registry = Arc::new(ToolRegistry::new());
    let (fail_handler, hits) = counting_handler("write_file", true);
    register_test_tool(&registry, "write_file", fail_handler);

    let err_res = dispatch_single_with_receipts(
        make_call("err_1", "write_file", "{}"),
        registry.clone(),
        10_000,
        Some(journal.clone()),
    )
    .await;
    assert!(err_res.is_error);
    assert!(matches!(
        journal.get_record("err_1").unwrap().unwrap().outcome,
        WriteOutcome::OutcomeUnknown { .. }
    ));

    let err_replay = dispatch_single_with_receipts(
        make_call("err_1", "write_file", "{}"),
        registry,
        10_000,
        Some(journal),
    )
    .await;
    assert!(err_replay.is_error && hits.load(Ordering::SeqCst) == 1);
}

#[tokio::test]
async fn fenced_dispatch_refuses_empty_call_id_and_unwritable_state_root() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-bad").unwrap());
    let registry = Arc::new(ToolRegistry::new());
    let (handler, hits) = counting_handler("write_file", false);
    register_test_tool(&registry, "write_file", handler);

    let empty_id = dispatch_single_with_receipts(
        make_call("  ", "write_file", "{}"),
        registry.clone(),
        10_000,
        Some(journal),
    )
    .await;
    assert!(empty_id.is_error && hits.load(Ordering::SeqCst) == 0);

    let missing_root =
        Arc::new(WriteReceiptJournal::open(root.path().join("missing-root"), "sess-bad").unwrap());
    let io_refused = dispatch_single_with_receipts(
        make_call("io_1", "write_file", "{}"),
        registry,
        10_000,
        Some(missing_root),
    )
    .await;
    assert!(io_refused.is_error && hits.load(Ordering::SeqCst) == 0);
    assert!(io_refused
        .content
        .contains("failed to record write receipt"));
}

struct LockSabotageHandler {
    name: String,
    lock_path: PathBuf,
    fail: bool,
}

#[async_trait]
impl ToolHandler for LockSabotageHandler {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        let _ = std::fs::remove_file(&self.lock_path);
        std::fs::create_dir(&self.lock_path).unwrap();
        if self.fail {
            Err(ToolError::ExecutionFailed("boom".into()))
        } else {
            Ok("executed".into())
        }
    }

    fn schema(&self) -> ToolSchema {
        tool_schema(&self.name, "Sabotage settlement", JsonSchema::new("object"))
    }
}

#[tokio::test]
async fn settlement_failures_preserve_in_flight_fence() {
    let root = tempfile::tempdir().unwrap();
    let journal = Arc::new(WriteReceiptJournal::open(root.path(), "sess-sab").unwrap());
    let lock_path = journal.path().with_extension("lock");
    let registry = Arc::new(ToolRegistry::new());
    for (name, fail) in [("sabotage_ok", false), ("sabotage_err", true)] {
        register_test_tool(
            &registry,
            name,
            Arc::new(LockSabotageHandler {
                name: name.into(),
                lock_path: lock_path.clone(),
                fail,
            }),
        );
    }

    let ok_err = dispatch_single_with_receipts(
        make_call("sab_ok", "sabotage_ok", "{}"),
        registry.clone(),
        10_000,
        Some(journal.clone()),
    )
    .await;
    let ok_json: Value = serde_json::from_str(&ok_err.content).unwrap();
    assert!(ok_err.is_error && ok_json["outcome"] == "in_flight");
    std::fs::remove_dir(&lock_path).unwrap();

    let err_err = dispatch_single_with_receipts(
        make_call("sab_err", "sabotage_err", "{}"),
        registry,
        10_000,
        Some(journal.clone()),
    )
    .await;
    assert!(err_err.is_error && err_err.content.contains("boom"));
    std::fs::remove_dir(&lock_path).unwrap();
    assert_eq!(
        journal.get_record("sab_err").unwrap().unwrap().outcome,
        WriteOutcome::InFlight
    );
}

#[test]
fn settlement_invalid_transition_reports_actual_persisted_outcome() {
    let root = tempfile::tempdir().unwrap();
    let journal = WriteReceiptJournal::open(root.path(), "sess-inv").unwrap();
    journal
        .record_dispatch("inv_1", "write_file", "idem-inv", "hash-inv", 10)
        .unwrap();
    journal
        .record_outcome_unknown("inv_1", "preempted", 55)
        .unwrap();
    let (body, is_err) = settle_dispatch_outcome(
        &journal,
        "write_file",
        "inv_1",
        ToolExecutionOutcome::Success("ok".into()),
    );
    let settled_json: Value = serde_json::from_str(&body).unwrap();
    assert!(is_err);
    assert_eq!(settled_json["outcome"], "outcome_unknown");
    assert_eq!(settled_json["replay_policy"], "do_not_replay");
}

#[test]
fn receipt_env_config_parses_all_combinations() {
    let root = tempfile::tempdir().unwrap();
    let root_str = root.path().to_string_lossy().into_owned();
    assert!(matches!(
        configured_receipt_journal_from(None, None),
        ReceiptFencing::Disabled
    ));
    assert!(matches!(
        configured_receipt_journal_from(Some(root_str.clone()), Some("sess-ok".into())),
        ReceiptFencing::Active(_)
    ));
    assert!(matches!(
        configured_receipt_journal_from(Some(root_str.clone()), Some("../bad".into())),
        ReceiptFencing::ConfigError(_)
    ));
    assert!(matches!(
        configured_receipt_journal_from(Some(root_str), None),
        ReceiptFencing::ConfigError(_)
    ));
    assert!(matches!(
        configured_receipt_journal_from(None, Some("sess-only".into())),
        ReceiptFencing::ConfigError(_)
    ));

    crate::test_env::with_env(
        &[(
            "HERMES_DISPATCH_TEST_ENV_PROBE",
            Some(Path::new("  value  ")),
        )],
        || {
            assert_eq!(
                non_empty_env("HERMES_DISPATCH_TEST_ENV_PROBE").as_deref(),
                Some("value")
            );
        },
    );
    crate::test_env::with_env(
        &[("HERMES_DISPATCH_TEST_ENV_PROBE", Some(Path::new("   ")))],
        || {
            assert_eq!(non_empty_env("HERMES_DISPATCH_TEST_ENV_PROBE"), None);
        },
    );
}

#[tokio::test]
async fn config_error_fails_closed_for_writes_and_allows_readonly() {
    let root = tempfile::tempdir().unwrap();
    let missing_sess =
        configured_receipt_journal_from(Some(root.path().to_string_lossy().into_owned()), None);
    let registry = Arc::new(ToolRegistry::new());
    let (write_handler, write_hits) = counting_handler("write_file", false);
    let (read_handler, _) = counting_handler("read_file", false);
    register_test_tool(&registry, "write_file", write_handler);
    register_test_tool(&registry, "read_file", read_handler);

    let cfg_refused = dispatch_single_inner(
        make_call("cfg_1", "write_file", "{}"),
        registry.clone(),
        10_000,
        missing_sess.clone(),
    )
    .await;
    assert!(cfg_refused.is_error);
    assert!(cfg_refused
        .content
        .contains("invalid write receipt configuration"));
    assert_eq!(write_hits.load(Ordering::SeqCst), 0);

    let cfg_ro = dispatch_single_inner(
        make_call("cfg_ro", "read_file", "{}"),
        registry,
        10_000,
        missing_sess,
    )
    .await;
    assert!(!cfg_ro.is_error);
}
