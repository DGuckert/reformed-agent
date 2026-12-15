use super::*;

fn search(query: &str) -> Value {
    json!({"chat_view":"active", "catalogue":{"query":query, "search_messages":true}})
}

#[tokio::test]
async fn a_later_visible_reply_is_searchable_without_disclosing_its_text() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let chat = gateway(home.path());
    let conn = client(|_| {});
    let needle = "CAFÉ 50%_ \"A\"";
    let empty = chat
        .call(&conn, "session.list", search(needle))
        .await
        .unwrap();
    assert_eq!(empty["search_messages"], true);
    assert_eq!(empty["sessions"], json!([]));
    store
        .persist_session(
            "older",
            &[
                Message::user("First question"),
                Message::assistant("First answer"),
                Message::user("Later question"),
                Message::assistant("A café 50%_ \"a\" followed by private context"),
            ],
            None,
            Some("desktop"),
            None,
            None,
        )
        .unwrap();
    save(&store, "recent", "A cafe 50xx");
    let page = chat
        .call(
            &conn,
            "session.list",
            json!({
                "chat_view":"active", "catalogue":{"query":needle}
            }),
        )
        .await
        .unwrap();
    assert_eq!(page["search_messages"], false);
    assert_eq!(page["sessions"], json!([]));
    for query in [needle, "later question", "50%_"] {
        let found = chat
            .call(&conn, "session.list", search(query))
            .await
            .unwrap();
        let results = found["sessions"].as_array().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["id"], "older");
        assert_eq!(results[0]["message_match"], true);
        assert_eq!(results[0]["preview"], "First question");
        assert!(!found.to_string().contains("private context"));
    }
    let metadata = chat
        .call(&conn, "session.list", search("older"))
        .await
        .unwrap();
    assert_eq!(metadata["sessions"][0]["id"], "older");
    assert!(metadata["sessions"][0].get("message_match").is_none());
}

#[tokio::test]
async fn an_empty_scan_page_can_resume_and_a_single_oversized_chat_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["a", "b", "c"] {
        save(&store, id, "Opening");
    }
    let db = connection(&store).unwrap();
    db.execute_batch(
        "UPDATE sessions SET created_at='2026-01-01T00:00:00Z';
        UPDATE messages SET content='needle' WHERE session_id='a' AND role='assistant';",
    )
    .unwrap();
    // Each chat has two original messages. Add just enough short rows that
    // b fits only on a fresh page, then one more so it cannot fit at all.
    db.execute(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<?1)
        INSERT INTO messages(session_id,role,content,created_at)
        SELECT 'b','assistant','','2026-01-01T00:00:00Z' FROM n",
        [(SEARCH_BYTES / 1024 - 2) as i64],
    )
    .unwrap();
    let chat = gateway(home.path());
    let reader = client(|_| {});
    for oversized in [false, true] {
        if oversized {
            db.execute(
                "INSERT INTO messages(session_id,role,content,created_at)
                VALUES ('b','assistant','extra','2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }
        let mut request = search("needle");
        for expected in ["c", "b", "a"] {
            let page = chat
                .call(&reader, "session.list", request.clone())
                .await
                .unwrap();
            assert_eq!(
                page["search_incomplete"] == true,
                oversized && expected == "b"
            );
            if expected == "a" {
                assert_eq!(page["sessions"][0]["id"], "a");
                assert!(page["next_cursor"].is_null());
            } else {
                assert_eq!(page["sessions"], json!([]));
                assert_eq!(page["next_cursor"][1], expected);
                request["catalogue"]["before"] = page["next_cursor"].clone();
                request["offset"] = page["next_offset"].clone();
            }
        }
    }
    // The final eligible chat can be incomplete without a continuation.
    let only_b = client(|p| p.allowed_sessions = Some([String::from("b")].into()));
    let last = chat
        .call(&only_b, "session.list", search("needle"))
        .await
        .unwrap();
    assert_eq!(last["search_incomplete"], true);
    assert_eq!(last["sessions"], json!([]));
    assert!(last["next_cursor"].is_null());
    assert!(last["next_offset"].is_null());
}

#[tokio::test]
async fn message_search_requires_a_view_and_never_expands_the_selected_project() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["a", "b", "c", "d"] {
        save(&store, id, "Opening");
    }
    let db = connection(&store).unwrap();
    db.execute_batch(
        "UPDATE sessions SET created_at='2026-01-01T00:00:00Z',
        desktop_project=CASE WHEN id='d' THEN 'Other' ELSE 'Trip' END;",
    )
    .unwrap();
    let chat = gateway(home.path());
    let reader = client(|_| {});
    assert_eq!(
        chat.call(
            &reader,
            "session.list",
            json!({"catalogue":{"query":"Answer","search_messages":true}})
        )
        .await
        .unwrap_err(),
        invalid()
    );
    let mut request = search("Answer");
    request["limit"] = json!(1);
    request["catalogue"]["project"] = json!("Trip");
    for id in ["c", "b", "a"] {
        let page = chat
            .call(&reader, "session.list", request.clone())
            .await
            .unwrap();
        assert_eq!(page["sessions"][0]["id"], id);
        assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
        if id == "a" {
            assert!(page["next_cursor"].is_null());
        } else {
            request["catalogue"]["before"] = page["next_cursor"].clone();
            request["offset"] = page["next_offset"].clone();
            db.execute(
                "UPDATE sessions SET desktop_project='Other' WHERE id=?1",
                [id],
            )
            .unwrap();
        }
    }
}

#[test]
fn a_second_message_must_fit_the_remaining_budget_before_matching() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    save(&store, "a", &"word".repeat(300));
    let db = connection(&store).unwrap();
    let mut stmt = db.prepare(SEARCH_TEXT).unwrap();
    for (mut left, expected) in [(1000, None), (2048, None), (2224, Some(true))] {
        assert_eq!(
            message_match(&mut stmt, "a", "word", &mut left).unwrap(),
            expected
        );
    }
}

#[tokio::test]
async fn transcript_matches_obey_read_access_visibility_and_active_message_roles() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    for id in ["visible", "restricted", "compressed", "bot", "archived"] {
        save(&store, id, "Opening");
    }
    let db = connection(&store).unwrap();
    db.execute_batch(
        "
      UPDATE sessions SET platform='email' WHERE id='bot';
      UPDATE sessions SET end_reason='compression' WHERE id='compressed';
      UPDATE sessions SET desktop_archived=1, desktop_pinned=1 WHERE id='archived';
      UPDATE messages SET content='target' WHERE role='assistant' AND session_id!='visible';
      UPDATE messages SET reasoning_content='target', tool_calls='[]' WHERE session_id='visible';
      INSERT INTO messages (session_id,role,content,active,created_at) VALUES
        ('visible','tool','target',1,'2026-01-01T00:00:00Z'),
        ('visible','system','target',1,'2026-01-01T00:00:00Z'),
        ('visible','user','target',0,'2026-01-01T00:00:00Z'),
        ('visible','assistant','target',0,'2026-01-01T00:00:00Z');",
    )
    .unwrap();
    let chat = gateway(home.path());
    let conn = client(|p| {
        p.allowed_sessions = Some(
            ["visible", "compressed", "bot", "archived"]
                .map(String::from)
                .into(),
        );
        p.scopes.remove(&RpcScope::SessionWrite);
    });
    for view in ["active", "pinned", "archived"] {
        let mut request = search("target");
        request["chat_view"] = json!(view);
        let found = chat.call(&conn, "session.list", request).await.unwrap();
        let rows = found["sessions"].as_array().unwrap();
        if view == "archived" {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["id"], "archived");
        } else {
            assert!(rows.is_empty());
        }
        assert!(found["next_cursor"].is_null());
    }
    let denied = client(|p| {
        p.scopes.remove(&RpcScope::SessionRead);
    });
    assert!(chat
        .call(&denied, "session.list", search("target"))
        .await
        .is_err());
    for bad in [
        json!({"search_messages":true, "query":" "}),
        json!({"search_messages":1, "query":"ok"}),
        json!({"search_messages":true, "query":"ok","after_project":"Z"}),
        json!({"search_messages":true, "query":"a".repeat(129)}),
    ] {
        assert_eq!(
            chat.call(
                &conn,
                "session.list",
                json!({"catalogue":bad,"chat_view":"active"})
            )
            .await
            .unwrap_err(),
            invalid()
        );
    }
}

async fn assert_refused_open_under_live_publish_delivers_no_events(
    chat: &Arc<Chat>,
    session: &Arc<crate::chat::LiveSession>,
    conn: &Conn,
    events: &mut tokio::sync::mpsc::UnboundedReceiver<crate::chat::Outgoing>,
    params: Value,
) {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let publisher = tokio::spawn({
        let session = Arc::clone(session);
        let stop = Arc::clone(&stop);
        async move {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                session.publish(json!({"type":"message.delta","payload":{"text":"x"}}), None);
                tokio::task::yield_now().await;
            }
        }
    });
    assert_eq!(
        chat.call(conn, "session.resume", params).await.unwrap_err(),
        (4001, "saved_chat_too_large".into())
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    publisher.await.unwrap();
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn a_saved_chat_larger_than_the_reply_frame_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    // The stored quotes fit, but escaping them exceeds the wire limit.
    save(&store, "large", &"\"".repeat(crate::MAX_MESSAGE_BYTES / 2));
    let chat = gateway(home.path());
    let (conn, mut events) = super::super::super::admissions_tests::canonical(1);
    let page = catalogue(&chat, &conn, json!({}), 0).await;
    let row = &page["sessions"][0];
    let params = json!({"session_id": row["id"], "session_instance": row["session_instance"]});
    assert_eq!(
        chat.call(&conn, "session.resume", params.clone())
            .await
            .unwrap_err(),
        (4001, "saved_chat_too_large".into())
    );
    let session = Arc::clone(&chat.lock_sessions()["large"]);
    assert_eq!(session.publish(json!({"type":"test"}), None), 0);
    assert!(events.try_recv().is_err());
    assert_refused_open_under_live_publish_delivers_no_events(
        &chat,
        &session,
        &conn,
        &mut events,
        params.clone(),
    )
    .await;

    // An existing subscription is preserved on refusal.
    session.subscribe(conn.id, &conn.outbox);
    assert_eq!(
        chat.call(&conn, "session.resume", params)
            .await
            .unwrap_err(),
        (4001, "saved_chat_too_large".into())
    );
    assert_eq!(session.publish(json!({"type":"test"}), None), 1);
    assert!(events.try_recv().is_ok());
    assert_eq!(
        catalogue(&chat, &conn, json!({}), 0).await["sessions"][0]["id"],
        "large"
    );
}
