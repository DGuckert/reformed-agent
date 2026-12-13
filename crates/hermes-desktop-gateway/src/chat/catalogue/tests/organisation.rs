use super::*;

async fn view(chat: &Arc<Chat>, conn: &Conn, name: &str) -> Value {
    let page = chat
        .call(
            conn,
            "session.list",
            json!({"catalogue":{}, "chat_view":name}),
        )
        .await
        .unwrap();
    assert_eq!(page["chat_view"], name);
    page
}

fn mark(row: &Value, action: &str) -> Value {
    json!({"session_id":row["id"],"session_instance":row["session_instance"],
        "revision":row["organisation"]["revision"], "action":action})
}

#[tokio::test]
async fn pin_archive_and_restore_keep_the_pin_and_never_hide_a_chat_from_older_clients() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let first = view(&chat, &conn, "active").await;
    assert_eq!(first["sessions"], json!([]));
    save(&store, "one", "Keep me");
    let active = view(&chat, &conn, "active").await;
    let row = &active["sessions"][0];
    assert_eq!(
        row["organisation"],
        json!({"pinned":false,"archived":false,"revision":0})
    );
    let pin = mark(row, "pin");
    let reply = chat
        .call(&conn, "session.organize", pin.clone())
        .await
        .unwrap();
    assert_eq!(
        reply,
        json!({"session_id":"one", "session_instance":row["session_instance"], "revision":1,"action":"pin"})
    );
    assert_eq!(
        chat.call(&conn, "session.organize", pin.clone())
            .await
            .unwrap_err()
            .0,
        4090
    );
    let pinned = view(&chat, &conn, "pinned").await;
    let row = &pinned["sessions"][0];
    assert_eq!(row["organisation"]["pinned"], true);
    chat.call(&conn, "session.organize", mark(row, "archive"))
        .await
        .unwrap();
    for name in ["active", "pinned"] {
        assert_eq!(view(&chat, &conn, name).await["sessions"], json!([]));
    }
    let archived = view(&chat, &conn, "archived").await;
    let row = &archived["sessions"][0];
    assert_eq!(
        row["organisation"],
        json!({"pinned":true,"archived":true,"revision":2})
    );
    for params in [json!({}), json!({"catalogue":{}})] {
        let old = chat.call(&conn, "session.list", params).await.unwrap();
        assert_eq!(old["sessions"][0]["id"], "one");
        assert!(old.get("chat_view").is_none());
        assert!(old["sessions"][0].get("organisation").is_none());
    }
    let reopened = chat
        .call(&conn, "session.resume", json!({"session_id":"one"}))
        .await
        .unwrap();
    assert_eq!(reopened["session_id"], "one");
    assert_eq!(reopened["messages"][0]["content"], "Keep me");
    assert_eq!(reopened["messages"][1]["content"], "Answer");
    chat.call(&conn, "session.organize", mark(row, "restore"))
        .await
        .unwrap();
    let restored = view(&chat, &conn, "pinned").await;
    let row = &restored["sessions"][0];
    assert_eq!(row["organisation"]["revision"], 3);
    chat.call(&conn, "session.organize", mark(row, "unpin"))
        .await
        .unwrap();
    assert_eq!(view(&chat, &conn, "pinned").await["sessions"], json!([]));
    // The flags match the first read again. Its old revision still cannot overwrite this one.
    assert_eq!(
        chat.call(&conn, "session.organize", pin)
            .await
            .unwrap_err()
            .0,
        4090
    );
    let active = view(&chat, &conn, "active").await;
    assert_eq!(
        active["sessions"][0]["organisation"],
        json!({"pinned":false,"archived":false,"revision":4})
    );
    assert_eq!(
        store.load_session("one").unwrap()[0].content.as_deref(),
        Some("Keep me")
    );
}

#[tokio::test]
async fn a_pin_between_pages_keeps_active_order_and_filters_before_limiting() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["a", "b", "c", "hidden"] {
        save(&store, id, "Plan");
    }
    let db = connection(&store).unwrap();
    db.execute(
        "UPDATE sessions SET created_at='2026-01-01T00:00:00Z',desktop_project='Plans'",
        [],
    )
    .unwrap();
    db.execute(
        "UPDATE sessions SET desktop_pinned=1,desktop_project='Private' WHERE id='hidden'",
        [],
    )
    .unwrap();
    let chat = gateway(home.path());
    let reader = client(|p| p.allowed_sessions = Some(["a".into(), "b".into(), "c".into()].into()));
    let writer = client(|_| {});
    let first = chat
        .call(
            &reader,
            "session.list",
            json!({"chat_view":"active","limit":1,"catalogue":{"project":"Plans","query":"Plan"}}),
        )
        .await
        .unwrap();
    assert_eq!(first["projects"], json!(["Plans"]));
    assert_eq!(first["sessions"][0]["id"], "c");
    let all = view(&chat, &writer, "active").await;
    let b = all["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "b")
        .unwrap();
    chat.call(&writer, "session.organize", mark(b, "pin"))
        .await
        .unwrap();
    let mut cursor = first;
    for (offset, id) in [(1, "b"), (2, "a")] {
        cursor = chat
            .call(
                &reader,
                "session.list",
                json!({"chat_view":"active","limit":1,"offset":offset,
            "catalogue":{"before":cursor["next_cursor"],"project":"Plans","query":"Plan"}}),
            )
            .await
            .unwrap();
        assert_eq!(cursor["sessions"][0]["id"], id);
    }
    assert!(cursor["next_cursor"].is_null());
    let pins = chat
        .call(
            &reader,
            "session.list",
            json!({"chat_view":"pinned","limit":1,"catalogue":{}}),
        )
        .await
        .unwrap();
    assert_eq!(pins["sessions"][0]["id"], "b");
    assert!(pins["next_offset"].is_null());
    assert_eq!(pins["projects"], json!(["Plans"]));
}

#[tokio::test]
async fn archived_search_applies_the_project_and_query_before_paging() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["a", "b", "c", "d", "e"] {
        save(&store, id, if id == "c" { "Budget" } else { "Itinerary" });
    }
    connection(&store)
        .unwrap()
        .execute(
            "UPDATE sessions SET created_at='2026-01-01T00:00:00Z',
            desktop_archived=(id!='e'),
            desktop_project=CASE WHEN id='d' THEN 'Other' ELSE 'Trip' END",
            [],
        )
        .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let mut cursor = Value::Null;
    for (offset, id) in ["b", "a"].into_iter().enumerate() {
        let page = chat
            .call(
                &conn,
                "session.list",
                json!({
                    "chat_view":"archived", "limit":1, "offset":offset,
                    "catalogue":{"project":"Trip", "query":"itinerary", "before":cursor}
                }),
            )
            .await
            .unwrap();
        assert_eq!(page["sessions"][0]["id"], id);
        cursor = page["next_cursor"].clone();
        assert_eq!(cursor.is_null(), offset == 1);
    }
}

#[tokio::test]
async fn marks_require_read_and_write_access_and_a_current_instance() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "Old");
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let active = view(&chat, &conn, "active").await;
    let pin = mark(&active["sessions"][0], "pin");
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
            chat.call(&forbidden, "session.organize", pin.clone())
                .await
                .unwrap_err()
                .0,
            -32003
        );
    }
    for (key, value) in [
        ("action", json!("delete")),
        ("revision", json!(-1)),
        ("revision", json!(i64::MAX)),
        ("session_id", json!("bad/path")),
        ("directory", json!("other")),
    ] {
        let mut bad = pin.clone();
        bad[key] = value;
        assert_eq!(
            chat.call(&conn, "session.organize", bad).await.unwrap_err(),
            invalid()
        );
    }
    for name in [Value::Null, json!("hidden"), json!(2)] {
        assert_eq!(
            chat.call(
                &conn,
                "session.list",
                json!({"catalogue":{},"chat_view":name})
            )
            .await
            .unwrap_err(),
            invalid()
        );
    }
    assert!(store.delete_session("one").unwrap());
    save(&store, "one", "New");
    assert_eq!(
        chat.call(&conn, "session.organize", pin)
            .await
            .unwrap_err()
            .0,
        4090
    );
    let fresh = view(&chat, &conn, "active").await;
    let row = &fresh["sessions"][0];
    assert_eq!(row["organisation"]["revision"], 0);
    let (a, b) = tokio::join!(
        chat.call(&conn, "session.organize", mark(row, "pin")),
        chat.call(&conn, "session.organize", mark(row, "archive"))
    );
    assert!(matches!(
        (a, b),
        (Ok(_), Err((4090, _))) | (Err((4090, _)), Ok(_))
    ));
}

#[tokio::test]
async fn upgrades_preserve_flags_on_the_original_but_never_copy_them_to_a_branch() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "one", "Draft");
    let db = connection(&store).unwrap();
    db.execute_batch(
        "ALTER TABLE sessions DROP COLUMN desktop_pinned;
                      ALTER TABLE sessions DROP COLUMN desktop_archived;
                      ALTER TABLE sessions DROP COLUMN desktop_revision;",
    )
    .unwrap();
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let active = view(&chat, &conn, "active").await;
    let row = &active["sessions"][0];
    assert_eq!(
        row["organisation"],
        json!({"pinned":false,"archived":false,"revision":0})
    );
    chat.call(&conn, "session.organize", mark(row, "pin"))
        .await
        .unwrap();
    chat.call(
        &conn,
        "session.project.set",
        change(&store, "one", "", "Work"),
    )
    .await
    .unwrap();
    let pinned = view(&chat, &conn, "pinned").await;
    chat.call(
        &conn,
        "session.organize",
        mark(&pinned["sessions"][0], "archive"),
    )
    .await
    .unwrap();
    let page = chat
        .call(&conn, "session.branch_points", json!({"session_id":"one"}))
        .await
        .unwrap();
    let point = &page["points"][0];
    let child = chat
        .call(
            &conn,
            "session.branch",
            json!({"session_id":"one",
        "through_message_id":point["through_message_id"],"prefix_sha256":point["prefix_sha256"],
        "request_id":"c".repeat(32)}),
        )
        .await
        .unwrap();
    let children = view(&chat, &conn, "active").await;
    let branch = &children["sessions"][0];
    assert_eq!(branch["id"], child["branched_session_id"]);
    assert_eq!(branch["project"], "Work");
    assert_eq!(branch["organisation"], row["organisation"]);
    save(&store, "one", "Another turn");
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
    let archived = view(&chat, &conn, "archived").await;
    assert_eq!(archived["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(
        archived["sessions"][0]["organisation"],
        json!({"pinned":true,"archived":true,"revision":2})
    );
    assert_eq!(archived["sessions"][0]["project"], "Work");
    assert_eq!(
        archived["sessions"][0]["session_instance"],
        row["session_instance"]
    );
    assert_eq!(
        view(&chat, &conn, "active").await["sessions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
