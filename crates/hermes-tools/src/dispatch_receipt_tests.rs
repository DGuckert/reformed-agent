use super::super::*;
use super::{counting_handler, make_call, register_test_tool};

use async_trait::async_trait;
use hermes_core::recovery_receipt::ExternalReceipt;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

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
    tokio::fs::create_dir(&child).await.unwrap();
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
        let _ = tokio::fs::remove_file(&self.lock_path).await;
        tokio::fs::create_dir(&self.lock_path).await.unwrap();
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
    tokio::fs::remove_dir(&lock_path).await.unwrap();

    let err_err = dispatch_single_with_receipts(
        make_call("sab_err", "sabotage_err", "{}"),
        registry,
        10_000,
        Some(journal.clone()),
    )
    .await;
    assert!(err_err.is_error && err_err.content.contains("boom"));
    tokio::fs::remove_dir(&lock_path).await.unwrap();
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
