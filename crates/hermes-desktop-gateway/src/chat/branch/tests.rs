use super::*;
use crate::{
    chat::{Chat, Conn},
    rpc_authorize::{RpcAuthGate, RpcCallerPolicy},
    rpc_scope::RpcScope,
};
use hermes_core::{Message, MessageRole};
use std::sync::Arc;

const PARENT: &str = "notebook";

fn gateway(home: &std::path::Path) -> Arc<Chat> {
    Arc::new(Chat::new(
        hermes_config::load_config(home.to_str()).unwrap(),
    ))
}

fn caller(edit: impl FnOnce(&mut RpcCallerPolicy)) -> Conn {
    let mut policy = RpcCallerPolicy::for_gateway_connection(false, 0);
    edit(&mut policy);
    let gate = RpcAuthGate::new(policy, Arc::default(), Arc::new(|| 1));
    let (out, _) = tokio::sync::mpsc::unbounded_channel();
    Conn::with_gate(1, out, true, gate)
}

fn history() -> Vec<Message> {
    let call =
        serde_json::from_value(json!({"id":"c1","name":"fixture","arguments":"{}"})).unwrap();
    vec![
        Message::system("parent only"),
        Message::user("First question"),
        Message::assistant_with_tool_calls(Some("working".into()), vec![call]),
        Message::tool_result("c1", "already ran"),
        Message::assistant("First answer"),
        Message::user("Later question"),
        Message::assistant("Later answer"),
    ]
}

fn save(home: &std::path::Path, rows: &[Message]) -> SessionPersistence {
    let store = SessionPersistence::new(home);
    store
        .persist_session(
            PARENT,
            rows,
            Some("local"),
            Some("desktop"),
            Some("Notes"),
            None,
        )
        .unwrap();
    store
}

async fn answers(chat: &Arc<Chat>) -> Value {
    chat.call(
        &caller(|_| {}),
        "session.branch_points",
        json!({"session_id": PARENT}),
    )
    .await
    .unwrap()
}

fn selection(point: &Value) -> Value {
    json!({
        "session_id": PARENT, "through_message_id": point["through_message_id"],
        "prefix_sha256": point["prefix_sha256"], "request_id": "1a".repeat(16)
    })
}

#[tokio::test]
async fn a_retry_across_restart_finds_one_independent_child_even_after_a_parent_save() {
    let home = tempfile::tempdir().unwrap();
    let parent = history();
    let store = save(home.path(), &parent);
    let chat = gateway(home.path());
    let page = answers(&chat).await;
    let rows = page["points"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(page["next_before"].is_null());
    assert_eq!(rows[0]["answer"], "Later answer");
    assert_eq!(rows[1]["number"], 1);
    assert_eq!(rows[1]["question"], "First question");
    assert_eq!(rows[1]["answer"], "First answer");
    assert!(!page.to_string().contains("already ran"));
    let input = selection(&rows[1]);
    let conn = caller(|_| {});
    let (a, b) = tokio::join!(
        chat.call(&conn, "session.branch", input.clone()),
        chat.call(&conn, "session.branch", input.clone())
    );
    let receipt = a.unwrap();
    assert_eq!(receipt, b.unwrap());
    let child = receipt["branched_session_id"].as_str().unwrap();
    assert_ne!(child, PARENT);
    assert_eq!(store.load_session(PARENT).unwrap(), parent);
    let saved = store.load_session(child).unwrap();
    assert_eq!(saved, parent[1..5]);
    assert_eq!(saved[2].role, MessageRole::Tool);
    assert_eq!(store.get_compression_tip(PARENT).unwrap(), PARENT);
    assert_eq!(store.list_session_page(10, 0).unwrap().sessions.len(), 2);
    let db = connection(&store).unwrap();
    let (parent_id, count, metadata, last): (String, i64, String, i64) = db.query_row(
        "SELECT parent_session_id, message_count, model_config, (SELECT max(id) FROM messages WHERE session_id=?1)
         FROM sessions WHERE id=?1", [child], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
    ).unwrap();
    assert_eq!(parent_id, PARENT);
    assert_eq!(count, saved.len() as i64);
    let metadata: Value = serde_json::from_str(&metadata).unwrap();
    assert_eq!(metadata["_branched_from"], PARENT);
    assert_eq!(metadata["_fork_after_row_id"], last);
    assert!(chat
        .call(&conn, "session.branch", selection(&rows[0]))
        .await
        .is_err());
    drop(chat);

    save(home.path(), &[Message::user("different")]);
    let restarted = gateway(home.path());
    assert_eq!(
        restarted
            .call(&conn, "session.branch", input.clone())
            .await
            .unwrap(),
        receipt
    );
    let snapshot = restarted
        .call(&conn, "session.resume", json!({"session_id": child}))
        .await
        .unwrap();
    assert_eq!(snapshot["session_id"], child);
    assert_eq!(snapshot["running"], false);
    assert_eq!(snapshot["pending"], json!([]));
    assert_eq!(store.load_session(child).unwrap(), saved);
    assert_eq!(store.list_session_page(10, 0).unwrap().sessions.len(), 2);
    // Recheck the same authorisation even when returning a receipt.
    let excluded = caller(|p| p.allowed_sessions = Some(["other".into()].into()));
    assert_eq!(
        restarted
            .call(
                &excluded,
                "session.branch_points",
                json!({"session_id":PARENT})
            )
            .await
            .unwrap_err()
            .0,
        -32003
    );
    for restricted in [
        caller(|p| {
            p.scopes.remove(&RpcScope::SessionCreate);
        }),
        caller(|p| {
            p.scopes.remove(&RpcScope::SessionRead);
        }),
        caller(|p| p.allowed_sessions = Some([PARENT.into()].into())),
        caller(|p| p.allowed_sessions = Some(["other".into()].into())),
    ] {
        assert_eq!(
            restarted
                .call(&restricted, "session.branch", input.clone())
                .await
                .unwrap_err()
                .0,
            -32003
        );
    }
}

#[tokio::test]
async fn stale_rows_prefix_changes_and_rewind_never_select_another_reply() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    for change in [
        "UPDATE messages SET content='changed' WHERE role='user'",
        "UPDATE messages SET active=0 WHERE role='assistant'",
        "UPDATE messages SET content='changed' WHERE role='tool'",
        "UPDATE sessions SET desktop_instance=lower(hex(randomblob(16)))",
        "UPDATE sessions SET end_reason='compression'",
        "UPDATE sessions SET platform='tool'",
        "DELETE FROM messages WHERE role='tool'",
    ] {
        let store = save(home.path(), &history());
        let db = connection(&store).unwrap();
        db.execute("UPDATE sessions SET end_reason=NULL", [])
            .unwrap();
        let req = selection(&answers(&chat).await["points"][0]);
        db.execute(change, []).unwrap();
        assert_eq!(
            chat.call(&conn, "session.branch", req).await.unwrap_err(),
            stale(),
            "{change}"
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );
    }
    let before = save(home.path(), &history());
    let req = selection(&answers(&chat).await["points"][0]);
    save(home.path(), &history());
    assert_eq!(
        chat.call(&conn, "session.branch", req).await.unwrap_err(),
        stale()
    );
    assert_eq!(before.list_session_page(2, 0).unwrap().sessions.len(), 1);
}

#[tokio::test]
async fn a_recovered_turn_with_unknown_outcome_blocks_a_new_branch() {
    let home = tempfile::tempdir().unwrap();
    let store = save(home.path(), &history());
    let chat = gateway(home.path());
    let req = selection(&answers(&chat).await["points"][0]);
    let live = chat.restore_session(PARENT);
    let prompt = crate::chat::canonical::Admission::new(
        &chat,
        "interrupted".into(),
        None,
        "More detail".into(),
    );
    live.recover(1, 1, vec![prompt], VecDeque::new());
    chat.lock_sessions().insert(PARENT.into(), live);
    assert_eq!(
        chat.call(&caller(|_| {}), "session.branch", req)
            .await
            .unwrap_err()
            .0,
        SESSION_BUSY
    );
    assert_eq!(store.list_session_page(2, 0).unwrap().sessions.len(), 1);
}

#[tokio::test]
async fn no_branch_can_cross_an_unanswered_prompt_or_interrupted_tool_turn() {
    let home = tempfile::tempdir().unwrap();
    let chat = gateway(home.path());
    for end in [2, 4] {
        let mut rows = vec![Message::user("one"), Message::assistant("saved")];
        rows.extend_from_slice(&history()[1..end]);
        rows.extend([Message::user("two"), Message::assistant("later")]);
        let store = save(home.path(), &rows);
        let page = answers(&chat).await;
        assert_eq!(page["points"].as_array().unwrap().len(), 1);
        assert_eq!(page["points"][0]["answer"], "saved");
        let mut req = selection(&page["points"][0]);
        let last: i64 = connection(&store)
            .unwrap()
            .query_row(
                "SELECT max(id) FROM messages WHERE session_id=?1",
                [PARENT],
                |r| r.get(0),
            )
            .unwrap();
        req["through_message_id"] = last.into();
        assert_eq!(
            chat.call(&caller(|_| {}), "session.branch", req)
                .await
                .unwrap_err(),
            stale()
        );
    }
}

#[tokio::test]
async fn a_delayed_retry_cannot_recreate_a_removed_child_or_open_a_reused_id() {
    let home = tempfile::tempdir().unwrap();
    let store = save(home.path(), &history());
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    let req = selection(&answers(&chat).await["points"][1]);
    let reply = chat
        .call(&conn, "session.branch", req.clone())
        .await
        .unwrap();
    let child = reply["branched_session_id"].as_str().unwrap();
    let (created, config): (String, String) = connection(&store)
        .unwrap()
        .query_row(
            "SELECT created_at, model_config FROM sessions WHERE id=?1",
            [child],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let resume = json!({"session_id":child, "session_instance":reply["session_instance"]});
    let original = chat
        .call(&conn, "session.resume", resume.clone())
        .await
        .unwrap();
    assert_eq!(original["session_id"], child);
    assert_eq!(original["session_instance"], reply["session_instance"]);
    for (field, value) in [
        ("submission_id", json!("an-unrelated-submission")),
        ("omit_messages", json!(true)),
        ("session_instance", Value::Null),
    ] {
        let mut invalid = resume.clone();
        invalid[field] = value;
        assert_eq!(
            chat.call(&conn, "session.resume", invalid)
                .await
                .unwrap_err()
                .0,
            4001
        );
    }
    assert_eq!(
        chat.call(
            &conn,
            "session.resume",
            json!({"session_id":child, "session_instance":"0".repeat(32)})
        )
        .await
        .unwrap_err(),
        stale()
    );
    assert!(store.delete_session(child).unwrap());
    assert_eq!(
        chat.call(&conn, "session.branch", req.clone())
            .await
            .unwrap_err(),
        stale()
    );
    assert_eq!(store.list_session_page(10, 0).unwrap().sessions.len(), 1);
    // An import can preserve the ID, dates and lineage verbatim. It cannot
    // prove it is the copy created by the original local request.
    store
        .import_sessions(|import| {
            import.add_session(&hermes_agent::session_persistence::ImportedSession {
                id: child,
                model: None,
                platform: Some("desktop"),
                title: None,
                system_prompt: None,
                model_config: Some(&config),
                parent_session_id: Some(PARENT),
                created_at: &created,
                updated_at: &created,
                ended_at: None,
                end_reason: None,
                messages: &[(Message::user("Other chat"), created.clone())],
            })
        })
        .unwrap();
    assert_eq!(
        chat.call(&conn, "session.branch", req).await.unwrap_err(),
        stale()
    );
    // A replacement between a successful branch call and its resume also
    // fails, even when the earlier session is still live in the gateway.
    assert_eq!(
        chat.call(&conn, "session.resume", resume)
            .await
            .unwrap_err(),
        stale()
    );
    assert_eq!(
        chat.call(&conn, "session.resume", json!({"session_id": child}))
            .await
            .unwrap()["messages"][0]["content"],
        "Other chat"
    );
    assert_eq!(
        store.load_session(child).unwrap()[0].content.as_deref(),
        Some("Other chat")
    );
}

#[tokio::test]
async fn receipt_failure_rolls_back_all_rows_and_the_child_can_be_retried() {
    let home = tempfile::tempdir().unwrap();
    let store = save(home.path(), &history());
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    let db = connection(&store).unwrap();
    let req = selection(&answers(&chat).await["points"][1]);
    db.execute_batch("CREATE TRIGGER fail_receipt BEFORE INSERT ON state_meta
        WHEN new.key LIKE 'desktop.branch.%' BEGIN SELECT RAISE(ABORT,'private fixture detail'); END;").unwrap();
    assert_eq!(
        chat.call(&conn, "session.branch", req.clone())
            .await
            .unwrap_err(),
        unavailable(())
    );
    assert_eq!(
        db.query_row("SELECT COUNT(*) FROM messages", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        history().len() as i64
    );
    assert_eq!(store.list_session_page(10, 0).unwrap().sessions.len(), 1);
    db.execute_batch("DROP TRIGGER fail_receipt").unwrap();
    let receipt = chat.call(&conn, "session.branch", req).await.unwrap();
    assert!(receipt["branched_session_id"].is_string());
    assert_eq!(store.list_session_page(10, 0).unwrap().sessions.len(), 2);
}

#[tokio::test]
async fn reply_paging_checks_the_boundary_even_when_older_answers_survive() {
    let home = tempfile::tempdir().unwrap();
    let rows: Vec<_> = (0..2 * PAGE_SIZE + 1)
        .flat_map(|i| {
            [
                Message::user(format!("q{i}")),
                Message::assistant(format!("a{i}")),
            ]
        })
        .collect();
    let store = save(home.path(), &rows);
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    let page = answers(&chat).await;
    let cursor = &page["next_before"];
    let req = json!({"session_id":PARENT, "before":cursor});
    let second = chat
        .call(&conn, "session.branch_points", req.clone())
        .await
        .unwrap();
    assert_eq!(second["points"].as_array().unwrap().len(), PAGE_SIZE);
    assert_eq!(second["points"][0]["number"], PAGE_SIZE + 1);
    let last = chat
        .call(
            &conn,
            "session.branch_points",
            json!({"session_id":PARENT, "before":second["next_before"]}),
        )
        .await
        .unwrap();
    assert_eq!(last["points"][0]["number"], 1);
    assert!(last["next_before"].is_null());

    let db = connection(&store).unwrap();
    let id = cursor[0].as_i64().unwrap();
    db.execute("UPDATE messages SET content='Edited' WHERE id=?1", [id])
        .unwrap();
    assert_eq!(
        chat.call(&conn, "session.branch_points", req)
            .await
            .unwrap_err(),
        stale()
    );
    let current = answers(&chat).await;
    db.execute("UPDATE messages SET active=0 WHERE id>=?1", [id])
        .unwrap();
    assert_eq!(
        chat.call(
            &conn,
            "session.branch_points",
            json!({"session_id":PARENT,"before":current["next_before"]})
        )
        .await
        .unwrap_err(),
        stale()
    );
    assert_eq!(answers(&chat).await["points"][0]["number"], PAGE_SIZE + 1);
}

#[tokio::test]
async fn answer_pages_are_bounded_and_exclude_broken_tool_exchanges() {
    let home = tempfile::tempdir().unwrap();
    let mut rows = vec![];
    for i in 0..PAGE_SIZE + 1 {
        rows.extend([
            Message::user(format!("q{i}")),
            Message::assistant(format!("a{i}")),
        ]);
    }
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    save(home.path(), &rows);
    let page = answers(&chat).await;
    assert_eq!(page["points"].as_array().unwrap().len(), PAGE_SIZE);
    assert_eq!(page["points"][0]["answer"], format!("a{PAGE_SIZE}"));
    let more = chat
        .call(
            &conn,
            "session.branch_points",
            json!({"session_id": PARENT, "before": page["next_before"]}),
        )
        .await
        .unwrap();
    assert_eq!(more["points"].as_array().unwrap().len(), 1);
    assert_eq!(more["points"][0]["answer"], "a0");
    assert!(more["next_before"].is_null());
    save(home.path(), &rows);
    assert_eq!(
        chat.call(
            &conn,
            "session.branch_points",
            json!({"session_id":PARENT, "before":page["next_before"]})
        )
        .await
        .unwrap_err(),
        stale()
    );
    let fresh = answers(&chat).await;
    let older = chat
        .call(
            &conn,
            "session.branch_points",
            json!({"session_id":PARENT, "before":fresh["next_before"]}),
        )
        .await
        .unwrap();
    assert_eq!(older["points"][0]["number"], 1);
    for index in [2, 3] {
        let mut damaged = history();
        damaged.remove(index);
        save(home.path(), &damaged);
        assert_eq!(answers(&chat).await["points"], json!([]));
    }
    let store = save(home.path(), &history());
    let db = connection(&store).unwrap();
    for raw in ["broken", r#"[{"id":"","name":"fixture","arguments":"{}"}]"#] {
        db.execute(
            "UPDATE messages SET tool_calls=?1 WHERE tool_calls IS NOT NULL",
            [raw],
        )
        .unwrap();
        assert_eq!(answers(&chat).await["points"], json!([]));
    }
    save(home.path(), &[Message::assistant("No user prompt")]);
    assert_eq!(answers(&chat).await["points"], json!([]));
}

#[tokio::test]
async fn invalid_branch_fields_and_cursors_are_rejected_before_lookup() {
    let home = tempfile::tempdir().unwrap();
    save(home.path(), &history());
    let chat = gateway(home.path());
    let conn = caller(|_| {});
    let input = selection(&answers(&chat).await["points"][0]);
    for (field, bad) in [
        ("session_id", json!("bad/path")),
        ("through_message_id", json!(0)),
        ("prefix_sha256", json!("?")),
        ("request_id", json!("short")),
        ("unexpected", json!(1)),
    ] {
        let mut request = input.clone();
        request[field] = bad;
        assert_eq!(
            chat.call(&conn, "session.branch", request)
                .await
                .unwrap_err(),
            invalid(),
            "{field}"
        );
    }
    for value in [
        json!(0),
        json!(-1),
        json!("1"),
        json!([0, input["prefix_sha256"]]),
        json!([input["through_message_id"], "?"]),
    ] {
        assert_eq!(
            chat.call(
                &conn,
                "session.branch_points",
                json!({"session_id": PARENT, "before": value})
            )
            .await
            .unwrap_err(),
            invalid()
        );
    }
}
