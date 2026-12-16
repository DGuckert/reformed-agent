#[tokio::test]
async fn slash_resume_replays_only_answered_calls_before_the_next_prompt() {
    let _guard = test_env_lock::lock_async().await;
    let tmp = tempdir().unwrap();
    let _home_guard = TempHomeGuard::new(tmp.path());
    let mut app = build_test_app_with_stream(tmp.path()).await;
    let sessions = tmp.path().join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let snapshot = serde_json::json!({
        "session_info":{"session_id":"interrupted"},
        "messages":[
            {"role":"User","content":"start"},
            {"role":"Assistant","tool_calls":[
                {"id":"x","name":"test","arguments":"{}"},
                {"id":"y","name":"test","arguments":"{}"}
            ]},
            {"role":"Tool","tool_call_id":"y","content":"complete"},
            {"role":"Assistant","tool_calls":[{"id":"z","name":"test","arguments":"{}"}]}
        ]
    });
    std::fs::write(sessions.join("interrupted.json"), snapshot.to_string()).unwrap();
    handle_slash_command(&mut app, "/resume", &["interrupted"])
        .await
        .unwrap();
    app.messages.push(hermes_core::Message::user("continue"));
    assert_eq!(app.messages.len(), 4);
    let calls = app.messages[1].tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].id, "y");
    assert_eq!(app.messages[2].tool_call_id.as_deref(), Some("y"));
    assert_eq!(app.messages[3].content.as_deref(), Some("continue"));
}

#[tokio::test]
async fn slash_resume_uses_the_terminal_workspace_and_preserves_explicit_choices() {
    if !crate::isolated_test_profile::enter(
        "commands::tests::slash_resume_uses_the_terminal_workspace_and_preserves_explicit_choices",
    ) {
        return;
    }
    let cwd = std::env::current_dir().unwrap();
    let selected = cwd.join("selected");
    std::fs::create_dir(&selected).unwrap();
    std::env::set_var("TERMINAL_CWD", "selected");
    let home = hermes_config::hermes_home();
    let mut app = build_test_app_with_stream(&home).await;
    let sessions = home.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    for (id, dir) in [("picked", &selected), ("explicit", &cwd)] {
        let snapshot = serde_json::json!({
            "session_info":{"session_id":id}, "cwd":dir,
            "messages":[{"role":"User","content":"hi"}]
        });
        std::fs::write(sessions.join(format!("{id}.json")), snapshot.to_string()).unwrap();
    }
    handle_resume_command(&mut app, &[]).unwrap();
    assert_eq!(app.session_id, "picked");
    handle_resume_command(&mut app, &["explicit"]).unwrap();
    let saved = app.persist_session_snapshot(None).unwrap();
    let read =
        |path| serde_json::from_slice::<serde_json::Value>(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(crate::app::snapshot_cwd(&read(saved)), cwd.to_str());
    app.new_session();
    app.messages.push(hermes_core::Message::user("new"));
    let fresh = app.persist_session_snapshot(None).unwrap();
    assert_eq!(crate::app::snapshot_cwd(&read(fresh)), selected.to_str());
}
