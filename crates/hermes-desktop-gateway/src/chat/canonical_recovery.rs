//! Size bounding for canonical `session.resume` replies so recovery and
//! saved-chat opens fit within the desktop's single-frame WebSocket limit.

use serde_json::Value;

use super::{RpcError, REFUSED};

/// Inputs needed to assemble and size-check a canonical `session.resume` reply.
pub(super) struct ResumeSnapshotArgs<'a> {
    pub(super) id: &'a str,
    pub(super) count: usize,
    pub(super) omit: bool,
    pub(super) row_lens: &'a [usize],
    pub(super) input: Option<&'a str>,
    pub(super) instance: Option<&'a Value>,
    pub(super) receipt: Option<&'a Value>,
}

/// Exact UTF-8 JSON byte length of `snapshot` (whose `messages` field is `[]`)
/// once `row_lens` serialized message rows are placed into `messages`.
pub(super) fn total_frame_bytes(snapshot: &Value, row_lens: &[usize]) -> usize {
    let payload_bytes: usize = row_lens.iter().sum();
    let commas = row_lens.len().saturating_sub(1);
    crate::json_len(snapshot)
        .saturating_add(payload_bytes)
        .saturating_add(commas)
}

fn receipt_expects_saved_reply(snapshot: &Value) -> bool {
    let sub = &snapshot["submission"];
    sub["status"] == "terminal" && sub["outcome"] == "completed" && sub.get("error").is_none()
}

fn trim_unrelated_pending(snapshot: &mut Value, input_id: &str) {
    if let Some(pending) = snapshot["pending"].as_array_mut() {
        pending.retain(|row| row["input_id"].as_str() == Some(input_id));
    }
}

/// Stored messages carry no submission ID. A later turn may have appended
/// more rows, so only a full history can confirm a saved completion.
/// For other outcomes keep the suffix that fits and the stored message count.
pub(super) fn bound_recovery_history(
    snapshot: &mut Value,
    row_lens: &[usize],
    limit: usize,
    input_id: &str,
) -> Result<usize, RpcError> {
    if !snapshot["messages"].is_array() {
        return Err((REFUSED, "invalid_recovery_history".into()));
    }
    let expects_reply = receipt_expects_saved_reply(snapshot);
    let required = if expects_reply { row_lens } else { &[] };
    if total_frame_bytes(snapshot, required) > limit {
        trim_unrelated_pending(snapshot, input_id);
    }
    let mut budget = limit
        .checked_sub(crate::json_len(snapshot))
        .ok_or_else(|| (REFUSED, "recovery_metadata_too_large".into()))?;
    let mut keep = 0usize;
    for &row_len in row_lens.iter().rev() {
        let needed = if keep == 0 { row_len } else { row_len + 1 };
        let Some(left) = budget.checked_sub(needed) else {
            break;
        };
        budget = left;
        keep += 1;
    }
    if expects_reply && keep != row_lens.len() {
        return Err((REFUSED, "recovery_reply_too_large".into()));
    }
    Ok(keep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recovery_snapshot_rejects_a_frame_that_cannot_hold_the_metadata() {
        let mut snapshot = json!({"messages": [], "pending": [{"input_id": "pending"}]});
        assert_eq!(
            bound_recovery_history(&mut snapshot, &[], 8, "pending"),
            Err((REFUSED, "recovery_metadata_too_large".into()))
        );
        let mut no_pending = json!({"messages": []});
        assert_eq!(
            bound_recovery_history(&mut no_pending, &[], 8, "pending"),
            Err((REFUSED, "recovery_metadata_too_large".into()))
        );
        assert_eq!(
            bound_recovery_history(&mut json!({}), &[], 1024, "pending"),
            Err((REFUSED, "invalid_recovery_history".into()))
        );
    }

    #[test]
    fn a_later_reply_cannot_displace_the_requested_completion() {
        let mut snapshot = json!({
            "messages": [], "pending": [],
            "submission": {"status": "terminal", "outcome": "completed", "input_id": "ours"}
        });
        let rows = [40, 60, 12, 8];
        let limit = total_frame_bytes(&snapshot, &rows);
        assert_eq!(
            bound_recovery_history(&mut snapshot, &rows, limit - 1, "ours"),
            Err((REFUSED, "recovery_reply_too_large".into()))
        );
        assert_eq!(
            bound_recovery_history(&mut snapshot, &rows, limit, "ours"),
            Ok(4)
        );
        snapshot["pending"] = json!([{"input_id": "other"}]);
        assert_eq!(
            bound_recovery_history(&mut snapshot, &rows, limit, "ours"),
            Ok(4)
        );
        assert_eq!(snapshot["pending"], json!([]));
    }

    #[test]
    fn recovery_rejects_oversized_completed_reply_instead_of_hiding_it() {
        let big_reply = json!({"role": "assistant", "content": "x".repeat(512)});
        let row_lens = [crate::json_len(&big_reply)];
        let mut completed = json!({
            "messages": [],
            "pending": [],
            "submission": {"status": "terminal", "outcome": "completed", "input_id": "s-1"},
        });
        assert_eq!(
            bound_recovery_history(&mut completed, &row_lens, 256, "s-1"),
            Err((REFUSED, "recovery_reply_too_large".into()))
        );

        let mut running = json!({
            "messages": [],
            "pending": [{"input_id": "s-1", "status": "started"}],
            "submission": {"status": "pending", "input_id": "s-1"},
        });
        assert_eq!(
            bound_recovery_history(&mut running, &row_lens, 256, "s-1"),
            Ok(0)
        );
    }

    #[test]
    fn recovery_trims_unrelated_pending_prompts_so_current_submission_recovers() {
        let reply = json!({"role": "assistant", "content": "saved answer"});
        let row_lens = [crate::json_len(&reply)];
        let mut snapshot = json!({
            "messages": [],
            "pending": [
                {"input_id": "old-unknown", "status": "unknown", "text": "z".repeat(1024)},
                {"input_id": "current", "status": "started", "text": "hello"},
            ],
            "submission": {"status": "terminal", "outcome": "completed", "input_id": "current"},
        });
        let keep = bound_recovery_history(&mut snapshot, &row_lens, 512, "current").unwrap();
        assert_eq!(keep, 1);
        let pending = snapshot["pending"].as_array().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0]["input_id"], "current");
        assert!(total_frame_bytes(&snapshot, &row_lens) <= 512);
    }

    #[test]
    fn total_frame_bytes_matches_serialized_snapshot_exactly() {
        let rows = vec![json!({"a": 1}), json!({"b": "two"})];
        let lens: Vec<usize> = rows.iter().map(crate::json_len).collect();
        let empty = json!({"messages": [], "message_count": 2});
        let full = json!({"messages": rows, "message_count": 2});
        assert_eq!(total_frame_bytes(&empty, &lens), crate::json_len(&full));
    }

    #[test]
    fn bound_recovery_history_preserves_pending_at_exact_limit_and_counts_commas() {
        // base_len == limit: must NOT trim unrelated pending rows
        let mut at_base = json!({
            "messages": [],
            "pending": [{"input_id": "other"}, {"input_id": "cur"}],
        });
        let base_len = crate::json_len(&at_base);
        assert_eq!(
            bound_recovery_history(&mut at_base, &[], base_len, "cur"),
            Ok(0)
        );
        assert_eq!(at_base["pending"].as_array().unwrap().len(), 2);

        // At the exact frame limit unrelated pending rows still fit.
        let mut at_reply = json!({
            "messages": [],
            "pending": [{"input_id": "other"}, {"input_id": "cur"}],
            "submission": {"status": "terminal", "outcome": "completed", "input_id": "cur"},
        });
        let reply_base = crate::json_len(&at_reply);
        assert_eq!(
            bound_recovery_history(&mut at_reply, &[20], reply_base + 20, "cur"),
            Ok(1)
        );
        assert_eq!(at_reply["pending"].as_array().unwrap().len(), 2);

        // Comma accounting: two 20-byte rows need 41 bytes (20 + 1 + 20), so budget 40 keeps 1
        let mut two_rows = json!({"messages": [], "pending": []});
        let two_base = crate::json_len(&two_rows);
        assert_eq!(
            bound_recovery_history(&mut two_rows, &[20, 20], two_base + 40, "cur"),
            Ok(1)
        );
        assert_eq!(
            bound_recovery_history(&mut two_rows, &[20, 20], two_base + 41, "cur"),
            Ok(2)
        );
    }

    #[test]
    fn build_resume_snapshot_enforces_exact_byte_limit_and_propagates_recovery_error() {
        let chat = crate::chat::Chat::new(hermes_config::GatewayConfig::default());
        let make_state = || crate::chat::session::ResumeStatus {
            running: false,
            last_sequence: 0,
            generation: 0,
            pending: Vec::new(),
        };
        let instance = json!("inst-1");
        let probe = ResumeSnapshotArgs {
            id: "s-1",
            count: 1,
            omit: false,
            row_lens: &[],
            input: None,
            instance: Some(&instance),
            receipt: None,
        };
        let (base_snap, _) = chat.build_resume_snapshot(&probe, make_state()).unwrap();
        assert_eq!(
            crate::chat::canonical::DESKTOP_RESUME_BYTES,
            crate::MAX_MESSAGE_BYTES - 1024
        );
        let exact_row = crate::chat::canonical::DESKTOP_RESUME_BYTES - crate::json_len(&base_snap);

        let at_limit = ResumeSnapshotArgs {
            row_lens: &[exact_row],
            ..probe
        };
        assert_eq!(
            chat.build_resume_snapshot(&at_limit, make_state())
                .unwrap()
                .1,
            1
        );

        let over_limit = ResumeSnapshotArgs {
            row_lens: &[exact_row + 1],
            ..probe
        };
        assert_eq!(
            chat.build_resume_snapshot(&over_limit, make_state()),
            Err((REFUSED, "saved_chat_too_large".into()))
        );

        let receipt = json!({"status": "terminal", "outcome": "completed", "input_id": "in-1"});
        let oversized_recovery = ResumeSnapshotArgs {
            id: "s-1",
            count: 1,
            omit: false,
            row_lens: &[crate::chat::canonical::DESKTOP_RESUME_BYTES + 1],
            input: Some("in-1"),
            instance: Some(&instance),
            receipt: Some(&receipt),
        };
        assert_eq!(
            chat.build_resume_snapshot(&oversized_recovery, make_state()),
            Err((REFUSED, "recovery_reply_too_large".into()))
        );
    }

    #[test]
    fn bound_recovery_history_trims_pending_for_metadata_or_completed_reply_only() {
        // Non-completed terminal receipt does not expect a saved reply (kills && -> ||).
        let mut cancelled = json!({
            "messages": [],
            "submission": {"status": "terminal", "outcome": "cancelled"},
        });
        let cancelled_limit = crate::json_len(&cancelled) + 4;
        assert_eq!(
            bound_recovery_history(
                &mut cancelled,
                &[cancelled_limit + 10],
                cancelled_limit,
                "in-1"
            ),
            Ok(0)
        );

        // base_len > limit with expects_reply == false still trims unrelated pending (kills || -> &&).
        let mut meta_heavy = json!({
            "messages": [],
            "pending": [
                {"input_id": "other", "text": "x".repeat(48)},
                {"input_id": "ours"},
            ],
        });
        let full_len = crate::json_len(&meta_heavy);
        assert_eq!(
            bound_recovery_history(&mut meta_heavy, &[], full_len - 10, "ours"),
            Ok(0)
        );
        assert_eq!(meta_heavy["pending"], json!([{"input_id": "ours"}]));

        // Trim unrelated pending rows only when the full reply would not fit.
        let mut reply_crowded = json!({
            "messages": [],
            "submission": {"status": "terminal", "outcome": "completed"},
            "pending": [
                {"input_id": "other", "text": "y".repeat(48)},
                {"input_id": "ours"},
            ],
        });
        let crowded_base = crate::json_len(&reply_crowded);
        let limit = crowded_base + 10;
        assert_eq!(
            bound_recovery_history(&mut reply_crowded, &[20], limit, "ours"),
            Ok(1)
        );
        assert_eq!(reply_crowded["pending"], json!([{"input_id": "ours"}]));
    }
}
