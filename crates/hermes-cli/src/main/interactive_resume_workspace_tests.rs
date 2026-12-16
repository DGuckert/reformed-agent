use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use super::{
    parse_resume_payload_file, resolve_latest_nonempty_session_file_in,
    resolve_resume_session_file_in, should_resume_fallback_to_fresh,
};

fn write_snapshot(
    dir: &Path,
    stem: &str,
    session_id: &str,
    source: Option<&str>,
    cwd: Option<&Path>,
    messages: &str,
    age_secs: u64,
) {
    let mut obj = serde_json::json!({
        "session_info": { "session_id": session_id },
        "messages": serde_json::from_str::<serde_json::Value>(messages).unwrap(),
    });
    if let Some(src) = source {
        obj["source"] = serde_json::Value::from(src);
    }
    if let Some(ws) = cwd {
        obj["cwd"] = serde_json::Value::from(ws.to_string_lossy().into_owned());
    }
    let path = dir.join(format!("{stem}.json"));
    fs::write(&path, serde_json::to_string(&obj).unwrap()).unwrap();
    let _ = fs::File::options()
        .write(true)
        .open(&path)
        .and_then(|f| f.set_modified(SystemTime::now() - Duration::from_secs(age_secs)));
}

#[test]
fn resume_latest_prefers_usable_history_over_an_empty_startup_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let messages = r#"[{"role":"user","content":"hello"}]"#;
    write_snapshot(dir, "startup", "startup", None, Some(dir), "[]", 1);
    write_snapshot(dir, "legacy", "legacy", None, None, messages, 30);
    let selected = || {
        resolve_resume_session_file_in(dir, None, Some(dir))
            .unwrap()
            .0
    };
    assert_eq!(selected(), "legacy");
    write_snapshot(dir, "current", "current", None, Some(dir), messages, 60);
    assert_eq!(selected(), "current");
}

#[test]
fn resume_latest_keeps_interactive_aliases_and_skips_background_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let messages = r#"[{"role":"user","content":"hello"}]"#;
    write_snapshot(dir, "cron-untagged", "", None, None, messages, 1);
    write_snapshot(dir, "cron-task", "id", Some("cron"), None, messages, 2);
    write_snapshot(dir, "alias", "delegate-job", None, None, messages, 3);
    write_snapshot(dir, "cron-notes", "interactive", None, None, messages, 4);
    let (id, _) = resolve_resume_session_file_in(dir, None, Some(dir)).unwrap();
    assert_eq!(id, "cron-notes");
}

#[test]
fn resume_latest_skips_cron_delegated_kanban_and_background_sources() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path().join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let msgs = r#"[{"role":"User","content":"hi"}]"#;

    write_snapshot(
        &sessions,
        "interactive-1",
        "interactive-1",
        None,
        None,
        msgs,
        600,
    );
    write_snapshot(
        &sessions,
        "cronjob-daily",
        "cronjob-daily",
        None,
        None,
        msgs,
        50,
    );
    write_snapshot(
        &sessions,
        "delegate-sub1",
        "delegate-sub1",
        None,
        None,
        msgs,
        40,
    );
    write_snapshot(
        &sessions,
        "kanban-card7",
        "kanban-card7",
        None,
        None,
        msgs,
        30,
    );
    write_snapshot(
        &sessions,
        "custom-bg",
        "custom-bg",
        Some("subagent"),
        None,
        msgs,
        20,
    );

    let (id, _) = resolve_resume_session_file_in(&sessions, Some("latest"), None)
        .expect("selects interactive session");
    assert_eq!(id, "interactive-1");

    // Explicit ID resume still finds a named background session.
    let (explicit, _) = resolve_resume_session_file_in(&sessions, Some("kanban-card7"), None)
        .expect("explicit id works");
    assert_eq!(explicit, "kanban-card7");
}

#[test]
fn resume_skips_unusable_messages_and_keeps_tool_only_history() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    for (id, body) in [("bad", "[null, {}]"), ("object", "{}")] {
        write_snapshot(dir, id, id, None, None, body, 5);
        assert!(hermes_cli::app::session_file_summary(&dir.join(format!("{id}.json"))).is_none());
    }
    write_snapshot(
        dir,
        "useful",
        "useful",
        None,
        None,
        r#"[
        null,
        {"role":"Assistant","tool_calls":[{"id":"call","name":"test","arguments":"{}"}]},
        {"role":"Tool","tool_call_id":"call","content":""}
    ]"#,
        40,
    );
    let (id, file) = resolve_latest_nonempty_session_file_in(dir, None).unwrap();
    assert_eq!(id, "useful");
    let payload = parse_resume_payload_file(id, file).unwrap();
    assert_eq!(payload.messages.len(), 2);
    assert_eq!(
        payload.messages[0].tool_calls.as_ref().unwrap()[0].id,
        "call"
    );
    assert_eq!(payload.messages[1].tool_call_id.as_deref(), Some("call"));
}

#[test]
fn latest_and_nonempty_resume_follow_the_terminal_workspace() {
    if !crate::isolated_test_profile::enter(
        "interactive_resume_workspace_tests::latest_and_nonempty_resume_follow_the_terminal_workspace",
    ) {
        return;
    }
    let cwd = std::env::current_dir().unwrap();
    let selected = cwd.join("project folder");
    let sessions = tempfile::tempdir().unwrap();
    let dir = sessions.path();
    for (id, workspace, age) in [("older", &selected, 100), ("newer", &cwd, 10)] {
        write_snapshot(
            dir,
            id,
            id,
            None,
            Some(workspace),
            r#"[{"role":"user","content":"hi"}]"#,
            age,
        );
    }
    for (value, expected) in [("project folder", "older"), ("  ", "newer"), ("", "newer")] {
        std::env::set_var("TERMINAL_CWD", value);
        assert_eq!(
            super::resolve_resume_session_file(dir, Some("latest"))
                .unwrap()
                .0,
            expected
        );
        assert_eq!(
            super::resolve_latest_nonempty_session_file(dir).unwrap().0,
            expected
        );
    }
}

#[test]
fn resume_drops_unanswered_calls_without_losing_text_or_completed_pairs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let interrupted =
        r#"[{"role":"Assistant","tool_calls":[{"id":"pending","name":"test","arguments":"{}"}]}]"#;
    write_snapshot(dir, "pending", "pending", None, None, interrupted, 1);
    write_snapshot(
        dir,
        "older",
        "older",
        None,
        None,
        r#"[
        {"role":"Tool","tool_call_id":"stray","content":"orphan"},
        {"role":"User","content":"start"},
        {"role":"Assistant","content":"checking","reasoning_content":"note","tool_calls":[
            {"id":"done","name":"test","arguments":"{}"},
            {"id":"pending","name":"test","arguments":"{}"}
        ]},
        {"role":"Tool","tool_call_id":"done","content":""},
        {"role":"Tool","tool_call_id":"done","content":"duplicate"},
        {"role":"User","content":"next"},
        {"role":"Tool","tool_call_id":"pending","content":"too late"},
        {"role":"Assistant","name":"helper","content":"partial","tool_calls":[{"id":"lost","name":"test","arguments":"{}"}]},
        {"role":"Assistant","tool_calls":[{"id":"last","name":"test","arguments":"{}"}]}
    ]"#,
        30,
    );
    let (id, path) = resolve_latest_nonempty_session_file_in(dir, None).unwrap();
    assert_eq!(id, "older");
    let messages = parse_resume_payload_file(id, path).unwrap().messages;
    assert_eq!(messages.len(), 5);
    assert_eq!(messages[1].content.as_deref(), Some("checking"));
    assert_eq!(messages[1].reasoning_content.as_deref(), Some("note"));
    let calls = messages[1].tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "done");
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("done"));
    assert_eq!(messages[2].content.as_deref(), Some(""));
    assert_eq!(messages[3].content.as_deref(), Some("next"));
    assert_eq!(messages[4].content.as_deref(), Some("partial"));
    assert_eq!(messages[4].name.as_deref(), Some("helper"));
    assert!(messages[4].tool_calls.is_none());
}

#[test]
fn resume_latest_prefers_current_workspace_and_does_not_jump_across_workspaces() {
    let tmp = tempfile::tempdir().unwrap();
    let sessions = tmp.path().join("sessions");
    let ws_a = tmp.path().join("repo-a");
    let ws_b = tmp.path().join("repo-b");
    let ws_c = tmp.path().join("repo-c");
    for d in [&sessions, &ws_a, &ws_b, &ws_c] {
        fs::create_dir_all(d).unwrap();
    }
    let msgs = r#"[{"role":"User","content":"hi"}]"#;

    write_snapshot(&sessions, "sess-a", "sess-a", None, Some(&ws_a), msgs, 120);
    write_snapshot(&sessions, "sess-b", "sess-b", None, Some(&ws_b), msgs, 10);
    write_snapshot(
        &sessions,
        "unusable",
        "unusable",
        None,
        Some(&ws_a),
        r#"[null, {}, {"role":"Assistant","tool_calls":[]}]"#,
        1,
    );

    // A trailing space names a different directory on Unix.
    #[cfg(unix)]
    {
        let spaced = tmp.path().join("repo-a ");
        fs::create_dir(&spaced).unwrap();
        write_snapshot(&sessions, "spaced", "spaced", None, Some(&spaced), msgs, 5);
        let (id, _) =
            resolve_resume_session_file_in(&sessions, Some("latest"), Some(&spaced)).unwrap();
        assert_eq!(id, "spaced");
    }

    // Even though sess-b is newer, resuming from ws_a picks sess-a.
    let (id_a, _) =
        resolve_resume_session_file_in(&sessions, Some("latest"), Some(&ws_a)).expect("picks ws_a");
    assert_eq!(id_a, "sess-a");
    let (id, path) =
        resolve_resume_session_file_in(&sessions, Some("sess-b"), Some(&ws_a)).unwrap();
    let payload = parse_resume_payload_file(id, path).unwrap();
    assert_eq!(payload.cwd.as_deref(), ws_b.to_str());

    let (nonempty_a, _) =
        resolve_latest_nonempty_session_file_in(&sessions, Some(&ws_a)).expect("nonempty ws_a");
    assert_eq!(nonempty_a, "sess-a");

    // In ws_c (no matching sessions and no legacy untagged sessions), return workspace error
    // rather than silently opening repo-b's session.
    let err = resolve_resume_session_file_in(&sessions, Some("latest"), Some(&ws_c))
        .expect_err("must not jump into repo-b");
    assert!(err
        .to_string()
        .contains("No saved sessions found for workspace"));
    assert!(should_resume_fallback_to_fresh(Some("latest"), &err));

    // Legacy untagged snapshot still acts as fallback when no workspace-tagged match exists.
    write_snapshot(&sessions, "legacy-1", "legacy-1", None, None, msgs, 300);
    let (id_c, _) = resolve_resume_session_file_in(&sessions, Some("latest"), Some(&ws_c))
        .expect("falls back to legacy untagged");
    assert_eq!(id_c, "legacy-1");

    // Canonicalized path comparison, nonexistent path fallback, and empty-path guard.
    let dot_ws_a = ws_a.join(".");
    assert!(hermes_cli::app::snapshot_cwd_matches(
        &dot_ws_a.to_string_lossy(),
        &ws_a
    ));
    assert!(!hermes_cli::app::snapshot_cwd_matches("  ", &ws_a));
    let missing_ws = tmp.path().join("does-not-exist");
    assert!(!hermes_cli::app::snapshot_cwd_matches(
        &missing_ws.to_string_lossy(),
        &ws_a
    ));

    // Empty canonical snapshot, non-canonical snapshot, and empty directory paths.
    let empty_dir = tmp.path().join("empty-sessions");
    fs::create_dir_all(&empty_dir).unwrap();
    assert!(resolve_resume_session_file_in(&empty_dir, Some("latest"), Some(&ws_a)).is_err());
    assert!(resolve_latest_nonempty_session_file_in(&empty_dir, Some(&ws_a)).is_err());

    write_snapshot(
        &empty_dir,
        "alias-file",
        "real-id",
        None,
        Some(&ws_a),
        "[]",
        10,
    );
    let (alias_id, _) = resolve_resume_session_file_in(&empty_dir, Some("latest"), Some(&ws_a))
        .expect("falls back to non-canonical when only option");
    assert_eq!(alias_id, "alias-file");

    write_snapshot(
        &empty_dir,
        "empty-canon",
        "empty-canon",
        None,
        Some(&ws_a),
        "[]",
        5,
    );
    let (canon_id, _) = resolve_resume_session_file_in(&empty_dir, Some("latest"), Some(&ws_a))
        .expect("prefers canonical empty over non-canonical");
    assert_eq!(canon_id, "empty-canon");

    let newest = empty_dir.join("newest.json");
    fs::write(
        &newest,
        serde_json::json!({
            "session_info":{"session_id":"newest", "cwd":ws_a},
            "cwd":null, "messages":[{"role":"User","content":"newest"}]
        })
        .to_string(),
    )
    .unwrap();
    let paths = std::iter::once(newest.as_path())
        .chain(std::iter::once_with(|| panic!("read past the best match")));
    assert_eq!(
        hermes_cli::app::latest_interactive_snapshot(paths, Some(&ws_a), false),
        Some(0)
    );
    let payload = parse_resume_payload_file("newest".into(), newest).unwrap();
    assert_eq!(payload.cwd.as_deref(), ws_a.to_str());
}
