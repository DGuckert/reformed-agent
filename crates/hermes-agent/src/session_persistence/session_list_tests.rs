use super::SessionPersistence;

fn insert(store: &SessionPersistence, id: &str, platform: Option<&str>, created: &str, count: i64) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, message_count)
             VALUES (?1, ?2, ?3, ?3, ?4)",
            rusqlite::params![id, platform, created, count],
        )
        .unwrap();
}

fn ids(page: &super::SessionPage) -> Vec<&str> {
    page.sessions.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn a_page_is_newest_first_without_tool_runs_and_names_where_the_next_starts() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    insert(&store, "a", Some("cli"), "2030-12-01T10:00:01+00:00", 4);
    insert(&store, "b", None, "2030-12-01T10:00:02+00:00", -3);
    insert(&store, "c", Some("tool"), "2030-12-01T10:00:03+00:00", 1);
    insert(&store, "d", Some("cli"), "2030-12-01T10:00:02+00:00", 1);

    let first = store.list_session_page(2, 0).unwrap();
    assert_eq!(ids(&first), ["d", "b"]);
    assert_eq!(first.next_offset, Some(2));
    // A count that is not a count reads as none.
    assert_eq!(first.sessions[1].message_count, 0);
    assert_eq!(first.sessions[1].platform, None);
    let rest = store.list_session_page(2, 2).unwrap();
    assert_eq!(ids(&rest), ["a", "seed"]);
    assert_eq!(rest.next_offset, None);
    assert_eq!(rest.sessions[0].message_count, 4);
    assert_eq!(rest.sessions[0].platform.as_deref(), Some("cli"));
    // A limit that no count can follow still answers.
    let all = store.list_session_page(usize::MAX, usize::MAX).unwrap();
    assert!(all.sessions.is_empty() && all.next_offset.is_none());
}

/// Each compression stores the replaced turns as a row ended by compression that copies the
/// session's platform, title and start; the conversation is still one entry, the live one.
#[test]
fn a_compressed_session_is_listed_once_as_its_live_conversation() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let old = vec![hermes_core::Message::user("OLD-TURN")];
    store
        .persist_session_after_compression(
            "live",
            &[old.clone(), old],
            &[hermes_core::Message::user("NEW-TURN")],
            None,
            Some("desktop"),
            None,
        )
        .unwrap();
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["live"]);
    assert_eq!(page.sessions[0].preview, "NEW-TURN");
    assert_eq!(page.next_offset, None);
}

/// Paging is by offset, as documented: a session started between 2 page reads repeats the last
/// entry of the first page, and one deleted between them skips an entry.
#[test]
fn offsets_drift_when_sessions_are_added_or_deleted_between_pages() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute("DELETE FROM sessions", [])
        .unwrap();
    for (id, second) in [("a", 1), ("b", 2), ("c", 3), ("d", 4)] {
        insert(
            &store,
            id,
            Some("cli"),
            &format!("2030-12-01T10:00:0{second}+00:00"),
            1,
        );
    }
    assert_eq!(ids(&store.list_session_page(2, 0).unwrap()), ["d", "c"]);
    insert(&store, "e", Some("cli"), "2030-12-01T10:00:05+00:00", 1);
    assert_eq!(ids(&store.list_session_page(2, 2).unwrap()), ["c", "b"]);

    assert_eq!(ids(&store.list_session_page(2, 0).unwrap()), ["e", "d"]);
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute("DELETE FROM sessions WHERE id = 'e'", [])
        .unwrap();
    assert_eq!(ids(&store.list_session_page(2, 2).unwrap()), ["b", "a"]);
}

#[test]
fn no_database_is_an_empty_page_and_makes_none_and_no_table_is_an_empty_page() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
    assert!(!store.db_path().exists());

    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch("CREATE TABLE other (id TEXT)")
        .unwrap();
    let empty = store.list_session_page(5, 0).unwrap();
    assert!(empty.sessions.is_empty() && empty.next_offset.is_none());
}

#[test]
fn a_file_that_is_not_a_database_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::write(
        store.db_path(),
        "this is not a database file at all, just text",
    )
    .unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("not a database"), "{error}");
}

#[test]
fn a_directory_in_the_databases_place_is_an_error() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    std::fs::create_dir(store.db_path()).unwrap();
    let error = store.list_session_page(5, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to"), "{error}");
}

fn user_message(store: &SessionPersistence, session: &str, content: &str) {
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES (?1, 'user', ?2, '2030-12-01T10:00:00+00:00')",
            rusqlite::params![session, content],
        )
        .unwrap();
}

#[test]
fn a_store_that_fails_whilst_being_read_is_an_error_not_an_empty_page() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    let db = rusqlite::Connection::open(store.db_path()).unwrap();
    for n in 0..400 {
        db.execute(
            "INSERT INTO sessions (id, platform, created_at, updated_at, system_prompt)
             VALUES (?1, 'cli', ?2, ?2, ?3)",
            rusqlite::params![
                format!("s{n:03}"),
                format!("2030-12-01T10:{:02}:{:02}+00:00", n / 60, n % 60),
                "p".repeat(2000)
            ],
        )
        .unwrap();
    }
    drop(db);
    // The schema page stays whole, so the query prepares and the read fails at its first step.
    let mut bytes = std::fs::read(store.db_path()).unwrap();
    let from = (bytes.len() / 4096 / 2).max(8) * 4096;
    bytes[from..].fill(0xAA);
    std::fs::write(store.db_path(), bytes).unwrap();
    store.ensure_db().unwrap();
    let error = store.list_session_page(200, 0).unwrap_err().to_string();
    assert!(error.contains("Failed to list sessions"), "{error}");
}

#[test]
fn a_store_an_older_build_made_is_listed_and_not_refused() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute_batch(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, platform TEXT DEFAULT 'cli',
                 created_at TEXT NOT NULL, updated_at TEXT NOT NULL, title TEXT,
                 message_count INTEGER DEFAULT 0);
             CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
                 session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT,
                 created_at TEXT NOT NULL);
             INSERT INTO sessions (id, created_at, updated_at)
                 VALUES ('old', '2030-12-01T10:00:00+00:00', '2030-12-01T10:00:00+00:00');",
        )
        .unwrap();
    user_message(&store, "old", "from an older build");
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["old"]);
    assert_eq!(page.sessions[0].preview, "from an older build");
}

#[test]
fn only_the_preview_is_lost_when_the_first_message_cannot_be_read_or_starts_with_blanks() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    store
        .persist_session("seed", &[], None, None, None, None)
        .unwrap();
    insert(&store, "bytes", Some("cli"), "2030-12-01T10:00:02+00:00", 1);
    insert(
        &store,
        "blanks",
        Some("cli"),
        "2030-12-01T10:00:01+00:00",
        1,
    );
    rusqlite::Connection::open(store.db_path())
        .unwrap()
        .execute(
            "INSERT INTO messages (session_id, role, content, created_at)
             VALUES ('bytes', 'user', x'ff00', '2030-12-01T10:00:00+00:00')",
            [],
        )
        .unwrap();
    user_message(&store, "blanks", &format!("{}hello", " \n\t".repeat(100)));
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["bytes", "blanks", "seed"]);
    assert_eq!(page.sessions[0].preview, "");
    assert_eq!(page.sessions[1].preview, "hello");
}

#[test]
fn saved_chats_are_not_marked_in_a_file_that_is_not_a_database() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("state.db");
    std::fs::write(&path, [b'x'; 4096]).unwrap();
    let conn = rusqlite::Connection::open(&path).unwrap();
    assert!(SessionPersistence::ensure_desktop_instances(&conn).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), [b'x'; 4096]);
}

/// The schema an older build (origin/main before saved chats) makes and checks on every open:
/// `ensure_db_inner` in `session_persistence.rs`, then its `ALTER TABLE ... ADD COLUMN` steps,
/// which treat a duplicate column as already done.
fn open_as_an_older_build(conn: &rusqlite::Connection) {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sessions (id TEXT PRIMARY KEY, model TEXT,
             platform TEXT DEFAULT 'cli', created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
             title TEXT, message_count INTEGER DEFAULT 0, system_prompt TEXT,
             parent_session_id TEXT, model_config TEXT, end_reason TEXT, ended_at TEXT,
             rewind_count INTEGER NOT NULL DEFAULT 0);
         CREATE TABLE IF NOT EXISTS messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
             session_id TEXT NOT NULL, role TEXT NOT NULL, content TEXT, tool_call_id TEXT,
             name TEXT, tool_calls TEXT, reasoning_content TEXT, created_at TEXT NOT NULL,
             active INTEGER NOT NULL DEFAULT 1, FOREIGN KEY (session_id) REFERENCES sessions(id));
         CREATE INDEX IF NOT EXISTS idx_messages_session ON messages(session_id);
         CREATE TABLE IF NOT EXISTS state_meta (key TEXT PRIMARY KEY, value TEXT);
         CREATE INDEX IF NOT EXISTS idx_messages_session_active
             ON messages(session_id, active, id);",
    )
    .unwrap();
    for (table, column) in [
        ("sessions", "system_prompt TEXT"),
        ("sessions", "spent_usd REAL NOT NULL DEFAULT 0"),
        ("sessions", "budget_pending INTEGER NOT NULL DEFAULT 0"),
        ("messages", "reasoning_content TEXT"),
    ] {
        if let Err(e) = conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {column}"), []) {
            assert!(e.to_string().contains("duplicate column"), "{e}");
        }
    }
}

/// An older build's save of a whole chat, statement for statement: `persist_session` in
/// `session_persistence/session_io.rs` at origin/main runs `upsert_session`, then
/// `flush_messages_to_session_db` and `insert_messages`, in one immediate transaction.
fn save_as_an_older_build(conn: &mut rusqlite::Connection, id: &str, turns: &[(&str, &str)]) {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let now = "2030-12-01T11:00:00+00:00";
    tx.execute(
        "INSERT INTO sessions (id, model, platform, created_at, updated_at, title, message_count, system_prompt)
         VALUES (?1, COALESCE(?2, 'unknown'), COALESCE(?3, 'cli'), ?4, ?4, ?5, ?6, ?7)
         ON CONFLICT(id) DO UPDATE SET
            updated_at = ?4,
            model = COALESCE(?2, sessions.model),
            platform = COALESCE(?3, sessions.platform),
            message_count = ?6,
            title = COALESCE(?5, sessions.title),
            system_prompt = COALESCE(?7, sessions.system_prompt)",
        rusqlite::params![id, "m", "desktop", now, "Tax", turns.len() as i64, None::<&str>],
    )
    .unwrap();
    tx.execute(
        "DELETE FROM messages WHERE session_id = ?1 AND active = 1",
        [id],
    )
    .unwrap();
    for (role, content) in turns {
        tx.execute(
            "INSERT INTO messages (session_id, role, content, tool_call_id, name, tool_calls, reasoning_content, created_at, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
            rusqlite::params![id, role, content, None::<&str>, None::<&str>, None::<&str>, None::<&str>, now],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

type Organisation = (String, Option<String>, i64, i64, i64);

fn organisation(conn: &rusqlite::Connection, id: &str) -> Organisation {
    conn.query_row(
        "SELECT desktop_instance, desktop_project, desktop_pinned, desktop_archived,
                desktop_revision FROM sessions WHERE id = ?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )
    .unwrap()
}

#[test]
fn an_older_build_can_still_save_a_chat_this_build_has_organised() {
    let home = tempfile::tempdir().unwrap();
    let store = SessionPersistence::new(home.path());
    let mut older = rusqlite::Connection::open(store.db_path()).unwrap();
    open_as_an_older_build(&older);
    let mut turns = vec![
        ("user", "What can I claim?"),
        ("assistant", "Work-related expenses you paid for."),
        ("user", "And my laptop?"),
        ("assistant", "Its work-use share, over its effective life."),
    ];
    save_as_an_older_build(&mut older, "chat", &turns);

    // This build upgrades the store, then the chat is filed, pinned and archived.
    store.ensure_db().unwrap();
    let instance = organisation(&older, "chat").0;
    older
        .execute(
            "UPDATE sessions SET desktop_project = 'Tax', desktop_pinned = 1,
                 desktop_archived = 1, desktop_revision = desktop_revision + 3 WHERE id = 'chat'",
            [],
        )
        .unwrap();
    let organised = organisation(&older, "chat");
    assert_eq!(organised, (instance.clone(), Some("Tax".into()), 1, 1, 3));

    // The older build opens the upgraded store and saves the chat with one more turn.
    open_as_an_older_build(&older);
    turns.push(("user", "Thanks."));
    save_as_an_older_build(&mut older, "chat", &turns);

    assert_eq!(organisation(&older, "chat"), organised);
    let history: Vec<_> = store
        .load_session("chat")
        .unwrap()
        .into_iter()
        .map(|m| m.content.unwrap_or_default())
        .collect();
    assert_eq!(history, turns.iter().map(|t| t.1).collect::<Vec<_>>());
    let page = store.list_session_page(5, 0).unwrap();
    assert_eq!(ids(&page), ["chat"]);
    assert_eq!(page.sessions[0].message_count, 5);
    assert_eq!(page.sessions[0].preview, "What can I claim?");

    // Opening with this build again neither re-marks the chat nor resets its organisation.
    store.ensure_db().unwrap();
    assert_eq!(organisation(&older, "chat"), organised);
}
