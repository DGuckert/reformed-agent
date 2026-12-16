use super::*;
use crate::{chat::Conn, rpc_authorize::RpcCallerPolicy, rpc_scope::RpcScope};
use hermes_agent::SessionPersistence;
use hermes_core::Message;
use std::sync::Arc;

mod messages;
mod organisation;

fn client(edit: impl FnOnce(&mut RpcCallerPolicy)) -> Conn {
    let mut policy = RpcCallerPolicy::for_gateway_connection(false, 0);
    edit(&mut policy);
    let gate = RpcAuthGate::new(policy, Arc::default(), Arc::new(|| 1));
    let (out, _) = tokio::sync::mpsc::unbounded_channel();
    Conn::with_gate(1, out, true, gate)
}

fn gateway(home: &std::path::Path) -> Arc<Chat> {
    Arc::new(Chat::new(
        hermes_config::load_config(home.to_str()).unwrap(),
    ))
}

fn save(store: &SessionPersistence, id: &str, text: &str) {
    store
        .persist_session(
            id,
            &[Message::user(text), Message::assistant("Answer")],
            None,
            Some("desktop"),
            None,
            None,
        )
        .unwrap();
}

async fn catalogue(chat: &Arc<Chat>, conn: &Conn, options: Value, offset: usize) -> Value {
    chat.call(
        conn,
        "session.list",
        json!({"catalogue": options, "limit": 1, "offset": offset}),
    )
    .await
    .unwrap()
}

fn change(store: &SessionPersistence, id: &str, from: &str, to: &str) -> Value {
    let instance: String = connection(store)
        .unwrap()
        .query_row(
            "SELECT desktop_instance FROM sessions WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .unwrap();
    json!({"session_id":id,"session_instance":instance,"previous":from,"project":to})
}

#[tokio::test]
async fn the_catalogue_searches_beyond_page_one_and_only_counts_visible_matches() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let chat = gateway(home.path());
    let all = client(|_| {});
    let restricted =
        client(|p| p.allowed_sessions = Some(["older".into(), "recent".into()].into()));
    let empty = catalogue(&chat, &restricted, json!({}), 0).await;
    assert_eq!(empty["projects"], json!([]));
    save(&store, "older", "Café 50%_off");
    save(&store, "recent", "Budget");
    let db = connection(&store).unwrap();
    db.execute(
        "UPDATE sessions SET created_at='2022-01-01T00:00:00Z' WHERE id='older'",
        [],
    )
    .unwrap();
    chat.call(
        &all,
        "session.project.set",
        change(&store, "older", "", "Goodman"),
    )
    .await
    .unwrap();
    let before = catalogue(&chat, &restricted, json!({}), 0).await;
    assert_eq!(before["sessions"][0]["id"], "recent");
    assert_eq!(before["next_offset"], 1);
    assert_eq!(before["projects"], json!(["Goodman"]));
    assert!(before["next_project"].is_null());
    // Insert more than a page of later rows, each with a private project.
    let tx = db.unchecked_transaction().unwrap();
    for n in 0..34 {
        let id = format!("hidden_{n:02}");
        tx.execute(
            "INSERT INTO sessions (id, created_at, updated_at, desktop_project)
            VALUES (?1,'2029-01-01T00:00:00Z','2029-01-01T00:00:00Z',?1)",
            [&id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO messages(session_id,role,content,created_at)
            VALUES (?1,'user','private','2029-01-01T00:00:00Z')",
            [&id],
        )
        .unwrap();
    }
    tx.commit().unwrap();
    assert_eq!(before, catalogue(&chat, &restricted, json!({}), 0).await);
    let last = catalogue(
        &chat,
        &restricted,
        json!({"before":before["next_cursor"]}),
        1,
    )
    .await;
    assert_eq!(last["sessions"][0]["id"], "older");
    assert!(last["next_offset"].is_null());
    for options in [
        json!({"query":"CAFÉ 50%_"}),
        json!({"project":"Goodman"}),
        json!({"query":"goodman"}),
    ] {
        let found = catalogue(&chat, &all, options, 0).await;
        assert_eq!(found["sessions"], last["sessions"]);
        assert!(found["next_offset"].is_null());
    }
    let unassigned = catalogue(&chat, &restricted, json!({"project":""}), 0).await;
    assert_eq!(unassigned["sessions"][0]["id"], "recent");
    assert!(unassigned["next_offset"].is_null());
    assert_eq!(
        catalogue(&chat, &restricted, json!({"query":"%zz"}), 0).await["sessions"],
        json!([])
    );
    let first = catalogue(&chat, &all, json!({}), 0).await;
    assert_eq!(first["projects"].as_array().unwrap().len(), NAME_PAGE);
    let rest = catalogue(
        &chat,
        &all,
        json!({"after_project": first["next_project"]}),
        0,
    )
    .await;
    assert_eq!(
        rest["projects"],
        json!([
            "hidden_29",
            "hidden_30",
            "hidden_31",
            "hidden_32",
            "hidden_33"
        ])
    );
    assert!(rest["next_project"].is_null());
    assert!(rest.get("sessions").is_none());
    let ordinary = chat
        .call(&restricted, "session.list", json!({}))
        .await
        .unwrap();
    assert!(ordinary.get("projects").is_none());
    assert!(ordinary["sessions"][0].get("project").is_none());
}

#[tokio::test]
async fn moving_the_previous_page_does_not_skip_the_next_chat() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["a", "b", "c"] {
        save(&store, id, "Shared");
    }
    connection(&store)
        .unwrap()
        .execute(
            "UPDATE sessions SET created_at='2026-01-01T00:00:00Z', desktop_project='Team'",
            [],
        )
        .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let first = catalogue(&chat, &conn, json!({"project":"Team"}), 0).await;
    assert_eq!(first["sessions"][0]["id"], "c");
    chat.call(
        &conn,
        "session.project.set",
        change(&store, "c", "Team", "Other"),
    )
    .await
    .unwrap();
    let next = catalogue(
        &chat,
        &conn,
        json!({"project":"Team", "before":first["next_cursor"]}),
        1,
    )
    .await;
    assert_eq!(next["sessions"][0]["id"], "b");
    store.delete_session("b").unwrap();
    let last = catalogue(
        &chat,
        &conn,
        json!({"project":"Team", "before":next["next_cursor"]}),
        2,
    )
    .await;
    assert_eq!(last["sessions"][0]["id"], "a");
    assert!(last["next_cursor"].is_null());
    assert!(last["next_offset"].is_null());
    for options in [
        json!({}),
        json!({"before":["bad","b"]}),
        json!({"before":["2026-01-01T00:00:00Z","/"]}),
    ] {
        assert_eq!(
            chat.call(
                &conn,
                "session.list",
                json!({"offset":1,"catalogue":options})
            )
            .await
            .unwrap_err(),
            invalid()
        );
    }
}

#[tokio::test]
async fn an_old_profile_upgrades_once_and_labels_follow_the_live_chat_only() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "First");
    let db = connection(&store).unwrap();
    db.execute_batch(
        "DROP TRIGGER sessions_instance;
                      ALTER TABLE sessions DROP COLUMN desktop_instance;
                      ALTER TABLE sessions DROP COLUMN desktop_project;",
    )
    .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let before = catalogue(&chat, &conn, json!({}), 0).await;
    assert_eq!(before["sessions"][0]["project"], "");
    let instance = &before["sessions"][0]["session_instance"];
    assert_eq!(instance.as_str().unwrap().len(), 32);
    let set = change(&store, "one", "", "Audit");
    for _ in 0..2 {
        chat.call(&conn, "session.project.set", set.clone())
            .await
            .unwrap();
    }
    save(&store, "one", "Same conversation");
    let history = store.load_session("one").unwrap();
    store
        .persist_session_after_compression(
            "one",
            &[history],
            &[Message::user("Summary")],
            None,
            Some("desktop"),
            None,
        )
        .unwrap();
    store.ensure_db().unwrap();
    let after = catalogue(&chat, &conn, json!({}), 0).await;
    assert_eq!(after["sessions"][0]["project"], "Audit");
    assert_eq!(after["sessions"][0]["session_instance"], *instance);
    assert!(after["next_offset"].is_null());
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sessions WHERE end_reason='compression'
        AND desktop_project IS NULL",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    assert!(store.delete_session("one").unwrap());
    assert_eq!(
        catalogue(&chat, &conn, json!({}), 0).await["projects"],
        json!([])
    );
    save(&store, "one", "Another chat using the same ID");
    let open = json!({"session_id":"one", "session_instance":instance});
    for method in ["session.resume", "session.branch_points"] {
        assert_eq!(
            chat.call(&conn, method, open.clone()).await.unwrap_err().0,
            4090
        );
    }
    assert_eq!(
        chat.call(&conn, "session.project.set", set)
            .await
            .unwrap_err()
            .0,
        4091
    );
    let refreshed = catalogue(&chat, &conn, json!({}), 0).await;
    let other = &refreshed["sessions"][0];
    assert_eq!(other["project"], "");
    assert_ne!(other["session_instance"], *instance);
    let resume = json!({"session_id":"one","session_instance":other["session_instance"]});
    let snapshot = chat.call(&conn, "session.resume", resume).await.unwrap();
    assert_eq!(
        snapshot["messages"][0]["content"],
        "Another chat using the same ID"
    );
}

#[tokio::test]
async fn retrying_a_branch_does_not_move_it_when_its_parent_changed_projects() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "Plans");
    let chat = gateway(home.path());
    let conn = client(|_| {});
    chat.call(
        &conn,
        "session.project.set",
        change(&store, "one", "", "Drafts"),
    )
    .await
    .unwrap();
    let page = chat
        .call(&conn, "session.branch_points", json!({"session_id":"one"}))
        .await
        .unwrap();
    let point = &page["points"][0];
    let selection = json!({"session_id":"one", "through_message_id":point["through_message_id"],
        "prefix_sha256":point["prefix_sha256"],"request_id":"b".repeat(32)});
    let child = chat
        .call(&conn, "session.branch", selection.clone())
        .await
        .unwrap();
    chat.call(
        &conn,
        "session.project.set",
        change(&store, "one", "Drafts", "Done"),
    )
    .await
    .unwrap();
    assert_eq!(
        chat.call(&conn, "session.branch", selection).await.unwrap(),
        child
    );
    let drafts = catalogue(&chat, &conn, json!({"project":"Drafts"}), 0).await;
    assert_eq!(drafts["sessions"][0]["id"], child["branched_session_id"]);
    assert!(drafts["next_offset"].is_null());
    assert_eq!(drafts["projects"], json!(["Done", "Drafts"]));
}

#[tokio::test]
async fn a_damaged_row_does_not_hide_a_valid_chat_or_expose_a_bad_project() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "good", "Still readable");
    save(&store, "bad", "No date");
    let db = connection(&store).unwrap();
    db.execute_batch(
        "UPDATE sessions SET desktop_project=' bad ' WHERE id='good';
         UPDATE sessions SET updated_at='invalid', desktop_project=x'ff' WHERE id='bad';",
    )
    .unwrap();
    let page = catalogue(&gateway(home.path()), &client(|_| {}), json!({}), 0).await;
    assert_eq!(page["projects"], json!([]));
    assert_eq!(page["sessions"][0]["id"], "good");
    assert_eq!(page["sessions"][0]["project"], "");
    assert!(page["next_offset"].is_null());
}

#[tokio::test]
async fn a_refused_project_write_does_not_report_success_or_leak_database_details() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "Draft");
    connection(&store)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER refuse_move BEFORE UPDATE OF desktop_project ON sessions
         BEGIN SELECT RAISE(ABORT, 'private diagnostic'); END;",
        )
        .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let req = change(&store, "one", "", "Moved");
    assert_eq!(
        chat.call(&conn, "session.project.set", req)
            .await
            .unwrap_err(),
        failed(())
    );
    assert_eq!(
        catalogue(&chat, &conn, json!({}), 0).await["projects"],
        json!([])
    );
}

#[tokio::test]
async fn assignments_check_scope_and_refuse_conflicting_or_invalid_moves() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "Draft");
    let chat = gateway(home.path());
    let method = "session.project.set";
    for forbidden in [
        client(|p| {
            p.scopes.remove(&RpcScope::SessionRead);
        }),
        client(|p| {
            p.scopes.remove(&RpcScope::SessionWrite);
        }),
        client(|p| p.allowed_sessions = Some(["other".into()].into())),
    ] {
        assert_eq!(
            chat.call(&forbidden, method, change(&store, "one", "", "Secret"))
                .await
                .unwrap_err()
                .0,
            -32003
        );
    }
    let conn = client(|_| {});
    let instance = &change(&store, "one", "", "Name")["session_instance"];
    for bad in [
        change(&store, "one", "", "   "),
        change(&store, "one", "", "a\u{202e}b"),
        change(&store, "one", "", &"x".repeat(65)),
        change(&store, "one", "\t", "Name"),
        json!({"session_id":"one","previous":"","project":"Name"}),
        json!({"session_id":"one","session_instance":instance,"project":"No comparison"}),
        json!({"session_id":"one","session_instance":instance,"previous":"","project":"Name","cwd":"/test"}),
    ] {
        assert_eq!(chat.call(&conn, method, bad).await.unwrap_err(), invalid());
    }
    for opts in [
        json!({"query":"x".repeat(129)}),
        json!({"after_project":""}),
        json!({"project":" A"}),
        json!({"x":true}),
        json!({"query":"x","search_messages":null}),
    ] {
        assert_eq!(
            chat.call(&conn, "session.list", json!({"catalogue": opts}))
                .await
                .unwrap_err(),
            invalid()
        );
    }
    let (a, b) = tokio::join!(
        chat.call(&conn, method, change(&store, "one", "", "A")),
        chat.call(&conn, method, change(&store, "one", "", "B"))
    );
    let winner = match (a, b) {
        (Ok(a), Err((4091, _))) => a,
        (Err((4091, _)), Ok(b)) => b,
        replies => panic!("expected exactly one move, got {replies:?}"),
    };
    let name = winner["project"].as_str().unwrap();
    assert_eq!(
        catalogue(&chat, &conn, json!({}), 0).await["projects"],
        json!([name])
    );
    chat.call(&conn, method, change(&store, "one", name, ""))
        .await
        .unwrap();
    assert_eq!(
        catalogue(&chat, &conn, json!({}), 0).await["projects"],
        json!([])
    );
    assert_eq!(
        store.load_session("one").unwrap()[0].content.as_deref(),
        Some("Draft")
    );
}

#[test]
fn catalogue_error_and_limit_constants_match_contract() {
    assert_eq!(
        invalid(),
        (INVALID_PARAMS, "Invalid saved chat request.".into())
    );
    assert_eq!(
        failed("io"),
        (5000, "Could not access the saved chat list.".into())
    );
    assert!(cursor_timestamp_within_limit(&"0".repeat(100)));
    assert!(!cursor_timestamp_within_limit(&"0".repeat(101)));
    assert_eq!(SEARCH_BYTES, 16_777_216);
}

#[tokio::test]
async fn catalogue_list_accepts_128_char_query_and_rejects_after_project_with_nonzero_offset() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "hello");
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let exact_128 = "a".repeat(128);
    let ok = catalogue(&chat, &conn, json!({"query": exact_128}), 0).await;
    assert!(ok["sessions"].is_array());
    let err = chat
        .call(
            &conn,
            "session.list",
            json!({
                "limit": 10,
                "offset": 1,
                "catalogue": {
                    "after_project": "Work",
                    "before": ["2026-01-01T00:00:00Z", "one"]
                }
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err, invalid());
}
