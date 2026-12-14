use super::*;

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

#[test]
fn reading_replies_from_a_database_without_saved_chats_fails() {
    let db = Connection::open_in_memory().unwrap();
    assert!(points(&db, PARENT, 1).is_err());
}
