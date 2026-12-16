//! Budget enforcement for tool results.
//!
//! Ensures that tool output doesn't overwhelm the context window by
//! truncating individual results and enforcing aggregate size limits.

use std::collections::HashSet;

use hermes_core::{BudgetConfig, ToolCall, ToolResult};

/// Truncate a single result string to a UTF-8 boundary within `max_chars` bytes.
///
/// If the content exceeds `max_chars`, it is truncated and a sentinel
/// message is appended indicating how many characters were removed.
pub fn truncate_result(content: &str, max_chars: usize) -> String {
    if content.len() <= max_chars {
        return content.to_string();
    }
    // Limits are in bytes; cut on a character boundary, as a cut inside a
    // multi-byte character panics.
    let cut = content.floor_char_boundary(max_chars);
    let truncated = &content[..cut];
    let removed = content[cut..].chars().count();
    format!("{truncated}\n\n[... truncated {removed} characters ...]")
}

/// Enforce budget on a batch of tool results.
///
/// - Each result is individually truncated to `budget.max_result_size_chars`.
/// - If the aggregate size exceeds `budget.max_aggregate_chars`, results are
///   further truncated proportionally until the total fits.
///
/// Each result is then handed to the file tools as the model of session
/// `session_id` will see it, so a file read counts only if it survived these
/// cuts whole.
pub fn enforce_budget(results: &mut [ToolResult], budget: &BudgetConfig, session_id: Option<&str>) {
    enforce_budget_for_calls(results, &[], budget, session_id);
}

/// Enforce budget on a batch of tool results while keeping `skill_view`
/// results whole, matching `hermes -s` preloads, so a large skill neither
/// truncates itself nor crowds out small sibling results.
pub fn enforce_budget_for_calls(
    results: &mut [ToolResult],
    tool_calls: &[ToolCall],
    budget: &BudgetConfig,
    session_id: Option<&str>,
) {
    let exempt: HashSet<&str> = tool_calls
        .iter()
        .filter(|call| call.function.name == "skill_view" && !call.id.is_empty())
        .map(|call| call.id.as_str())
        .collect();
    cut_to_budget(results, budget, &exempt);
    for result in results.iter() {
        hermes_core::file_edit::settle_view(session_id, &result.tool_call_id, &result.content);
    }
}

fn is_exempt_result(result: &ToolResult, exempt_call_ids: &HashSet<&str>) -> bool {
    !result.is_error && exempt_call_ids.contains(result.tool_call_id.as_str())
}

fn cut_to_budget(
    results: &mut [ToolResult],
    budget: &BudgetConfig,
    exempt_call_ids: &HashSet<&str>,
) {
    // Step 1: Per-result truncation (non-error exempt tools load whole)
    for result in results.iter_mut() {
        if is_exempt_result(result, exempt_call_ids) {
            continue;
        }
        result.content = truncate_result(&result.content, budget.max_result_size_chars);
    }

    // Step 2: Aggregate truncation across non-exempt results only
    let total_chars: usize = results
        .iter()
        .filter(|r| !is_exempt_result(r, exempt_call_ids))
        .map(|r| r.content.len())
        .sum();
    if total_chars <= budget.max_aggregate_chars {
        return;
    }

    let ratio = budget.max_aggregate_chars as f64 / total_chars as f64;

    for result in results.iter_mut() {
        if is_exempt_result(result, exempt_call_ids) {
            continue;
        }
        let target_len = ((result.content.len() as f64) * ratio) as usize;
        result.content = truncate_result(&result.content, target_len.max(200));
    }
}

/// Check whether the aggregate size of tool results is within budget.
///
/// Returns `true` if the total character count of all results does not
/// exceed `max_aggregate`.
pub fn check_aggregate_budget(results: &[ToolResult], max_aggregate: usize) -> bool {
    let total: usize = results.iter().map(|r| r.content.len()).sum();
    total <= max_aggregate
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforce_budget_hands_the_file_tools_each_result_as_cut() {
        static SEEN: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());
        fn record(session_id: Option<&str>, call_id: &str, shown: &str) {
            // Other tests in this binary settle too; keep only this test's session.
            if session_id == Some("budget-session") {
                SEEN.lock()
                    .unwrap()
                    .push((call_id.to_string(), shown.to_string()));
            }
        }
        hermes_core::file_edit::set_view_settler(record);
        let budget = BudgetConfig {
            max_result_size_chars: 10,
            ..BudgetConfig::default()
        };
        let mut results = vec![
            ToolResult::ok("budget-call-a", "short"),
            ToolResult::ok("budget-call-b", "a".repeat(50)),
        ];
        enforce_budget(&mut results, &budget, Some("budget-session"));
        let seen: Vec<(String, String)> = SEEN
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, _)| id.starts_with("budget-call-"))
            .cloned()
            .collect();
        assert_eq!(
            seen,
            vec![
                ("budget-call-a".to_string(), "short".to_string()),
                ("budget-call-b".to_string(), results[1].content.clone()),
            ]
        );
        assert!(results[1].content.contains("truncated"));
    }

    #[test]
    fn test_truncate_result_under_limit() {
        let content = "hello world";
        let truncated = truncate_result(content, 100);
        assert_eq!(truncated, "hello world");
    }

    #[test]
    fn test_truncate_result_over_limit() {
        let content = "a".repeat(200);
        let truncated = truncate_result(&content, 100);
        assert_eq!(
            truncated,
            format!("{}\n\n[... truncated 100 characters ...]", "a".repeat(100))
        );
    }

    #[test]
    fn truncate_result_cuts_multi_byte_text_on_a_character_boundary() {
        // 'é' is 2 bytes, so a 5-byte limit falls inside the third one.
        let content = "é".repeat(10);
        let truncated = truncate_result(&content, 5);
        assert!(truncated.starts_with("éé\n"), "{truncated}");
        assert!(truncated.contains("[... truncated 8 characters ...]"));
    }

    #[test]
    fn enforce_budget_handles_multi_byte_results() {
        let mut results = vec![ToolResult {
            tool_call_id: "1".into(),
            content: "日本語".repeat(500),
            is_error: false,
        }];
        let budget = BudgetConfig {
            max_result_size_chars: 1_001,
            max_aggregate_chars: 401,
        };
        enforce_budget(&mut results, &budget, None);
        assert!(results[0].content.starts_with('日'));
        assert!(results[0].content.contains("truncated"));
    }

    #[test]
    fn test_enforce_budget_per_result() {
        let mut results = vec![
            ToolResult::ok("1", "x".repeat(500)),
            ToolResult::ok("2", "y".repeat(200)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 300,
            max_aggregate_chars: 1_000_000,
        };
        enforce_budget(&mut results, &budget, None);
        assert!(results[0].content.len() <= 350);
        assert_eq!(results[1].content.len(), 200);
    }

    #[test]
    fn test_check_aggregate_budget_pass() {
        let results = vec![ToolResult::ok("1", "hello"), ToolResult::ok("2", "world")];
        assert!(check_aggregate_budget(&results, 100));
    }

    #[test]
    fn test_check_aggregate_budget_fail() {
        let results = vec![ToolResult::ok("1", "x".repeat(500))];
        assert!(!check_aggregate_budget(&results, 100));
    }

    fn make_call(id: &str, name: &str, arguments: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            function: hermes_core::FunctionCall {
                name: name.into(),
                arguments: arguments.into(),
            },
            extra_content: None,
        }
    }

    #[test]
    fn skill_view_loads_whole_without_spilling_small_siblings() {
        let skill = "s".repeat(25_000);
        let calls = vec![
            make_call("sk", "skill_view", r#"{"name":"big"}"#),
            make_call("ok", "terminal", r#"{"command":"echo ok"}"#),
            make_call("b1", "terminal", r#"{"command":"cat a"}"#),
            make_call("b2", "terminal", r#"{"command":"cat b"}"#),
        ];
        let mut results = vec![
            ToolResult::ok("sk", skill.clone()),
            ToolResult::ok("ok", "done"),
            ToolResult::ok("b1", "x".repeat(600)),
            ToolResult::ok("b2", "y".repeat(600)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 1_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert_eq!(results[0].content, skill);
        assert_eq!(results[1].content, "done");
        assert!(results[2].content.contains("truncated"));
        assert!(results[3].content.contains("truncated"));
    }

    #[test]
    fn skill_view_alone_over_aggregate_leaves_small_sibling_untouched() {
        let skill = "s".repeat(25_000);
        let calls = vec![
            make_call("sk", "skill_view", r#"{"name":"big"}"#),
            make_call("ok", "terminal", r#"{"command":"echo ok"}"#),
        ];
        let mut results = vec![
            ToolResult::ok("sk", skill.clone()),
            ToolResult::ok("ok", "a".repeat(500)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 1_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert_eq!(results[0].content, skill);
        assert_eq!(results[1].content, "a".repeat(500));
    }

    #[test]
    fn skill_view_error_and_empty_call_id_are_not_exempt() {
        let calls = vec![
            make_call("sk_err", "skill_view", r#"{"name":"missing"}"#),
            make_call("", "skill_view", r#"{"name":"empty-id"}"#),
        ];
        let mut results = vec![
            ToolResult::err("sk_err", "e".repeat(2_000)),
            ToolResult::ok("", "x".repeat(2_000)),
        ];
        let budget = BudgetConfig {
            max_result_size_chars: 1_000,
            max_aggregate_chars: 10_000,
        };
        enforce_budget_for_calls(&mut results, &calls, &budget, None);
        assert!(results[0].content.contains("truncated"));
        assert!(results[1].content.contains("truncated"));
    }
}
