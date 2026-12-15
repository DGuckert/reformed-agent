use super::*;

use hermes_skills::{FileSkillStore, SkillManager};

/// The sessions and messages columns the copy reads, as Hermes Agent's
/// `SCHEMA_SQL` declares them at schema version 35.
fn state_db(path: &Path, version: Option<i64>, user_version: i64) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(&format!(
        "PRAGMA user_version = {user_version};
         CREATE TABLE sessions (id TEXT PRIMARY KEY, source TEXT NOT NULL, model TEXT,
           model_config TEXT, parent_session_id TEXT, started_at REAL NOT NULL, ended_at REAL,
           end_reason TEXT, title TEXT, last_activity_at REAL);
         CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT,
           session_id TEXT NOT NULL REFERENCES sessions(id), role TEXT NOT NULL, content TEXT,
           tool_call_id TEXT, tool_calls TEXT, timestamp REAL NOT NULL,
           active INTEGER NOT NULL DEFAULT 1);
         INSERT INTO sessions (id, source, model, started_at, ended_at, title)
           VALUES ('up_one', 'cli', 'm', 1794220200.125, 1794220260.5, 'Croft Manor');
         INSERT INTO sessions (id, source, started_at, last_activity_at, title)
           VALUES ('up_two', 'telegram', 1794220320, 1794220360, 'Second');
         INSERT INTO messages (session_id, role, content, timestamp) VALUES
           ('up_one', 'assistant', 'The croft ledger is in the attic.', 1794220202),
           ('up_two', 'session_meta', 'croft metadata', 1794220321),
           ('up_two', 'user', 'Croft again.', 1794220322);"
    ))
    .unwrap();
    conn.execute(
        "INSERT INTO messages (session_id, role, content, timestamp)
         VALUES ('up_one', 'user', ?1, 1794220201)",
        ["\u{0}json:\"Find the croft ledger, caf\\u00e9.\""],
    )
    .unwrap();
    if let Some(version) = version {
        conn.execute_batch(&format!(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES ({version});"
        ))
        .unwrap();
    }
}

fn home(version: Option<i64>, user_version: i64) -> tempfile::TempDir {
    let home = tempfile::tempdir().unwrap();
    state_db(&home.path().join("state.db"), version, user_version);
    home
}

/// This home's search, answering with fixed results.
struct Own(Value);

#[async_trait]
impl SessionSearchBackend for Own {
    async fn search(
        &self,
        _: Option<&str>,
        _: Option<&str>,
        _: usize,
        _: Option<&str>,
    ) -> Result<String, ToolError> {
        Ok(self.0.to_string())
    }
}

async fn search(own: Value, home: &Path, query: Option<&str>, limit: usize) -> Value {
    let backend = with_attached_sessions(Arc::new(Own(own)), Some(home.to_path_buf()));
    let text = backend.search(query, None, limit, None).await.unwrap();
    serde_json::from_str(&text).unwrap()
}

fn ids(payload: &Value) -> Vec<(String, Option<String>)> {
    payload["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| {
            (
                result["session_id"].as_str().unwrap().to_string(),
                result["home"].as_str().map(str::to_string),
            )
        })
        .collect()
}

#[test]
fn sidecars_are_checked_before_an_immutable_open() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    state_db(&db, Some(35), 0);
    let side = |suffix: &str| dir.path().join(format!("state.db{suffix}"));
    fs::write(side("-wal"), b"").unwrap();
    fs::write(side("-shm"), b"").unwrap();
    assert!(open_state_db(&db).is_ok());
    fs::write(side("-wal"), b"pending").unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("state.db-wal"));
    fs::remove_file(side("-wal")).unwrap();
    fs::write(side("-journal"), b"pending").unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("state.db-journal"));
    fs::remove_file(side("-journal")).unwrap();
    fs::remove_file(side("-shm")).unwrap();
    fs::create_dir(side("-shm")).unwrap();
    assert!(open_state_db(&db).unwrap_err().contains("special file"));
    fs::remove_dir(side("-shm")).unwrap();
    fs::write(&db, b"not a database").unwrap();
    let error = open_attached_state_db(&db).unwrap_err();
    assert!(error.starts_with("could not be read"), "{error}");
    let error = open_state_db(&dir.path().join("absent.db")).unwrap_err();
    assert!(error.starts_with("could not be read"), "{error}");

    assert!(state_db_failure(&rusqlite::Error::InvalidQuery).ends_with("database"));
    assert!(state_db_failure(&rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(1),
        None
    ))
    .contains('('));
    #[cfg(unix)]
    let uri = immutable_uri(Path::new("/tmp/my db#1/state.db")).unwrap();
    #[cfg(windows)]
    let uri = immutable_uri(Path::new(r"C:\tmp\my db#1\state.db")).unwrap();
    assert!(uri.contains("%20") && uri.contains("%23"), "{uri}");
    assert!(uri.ends_with("?mode=ro&immutable=1"), "{uri}");
    #[cfg(windows)]
    assert!(immutable_uri(Path::new(r"\\server\share\state.db"))
        .unwrap_err()
        .contains("local drive"));
}

#[test]
fn only_a_pinned_schema_version_opens() {
    let missing = tempfile::tempdir().unwrap();
    assert_eq!(
        open_attached_state_db(&missing.path().join("state.db")).unwrap_err(),
        "not in the attached home"
    );
    let pinned = home(Some(35), 0);
    assert!(open_attached_state_db(&pinned.path().join("state.db")).is_ok());
    let newer = home(Some(36), 0);
    let error = open_attached_state_db(&newer.path().join("state.db")).unwrap_err();
    assert_eq!(
        error,
        "schema version 36 found; this build reads version 35 only"
    );
    let stamped = home(Some(35), 7);
    let error = open_attached_state_db(&stamped.path().join("state.db")).unwrap_err();
    assert!(error.starts_with("its user_version is 7"), "{error}");
    let unversioned = home(None, 0);
    let error = open_attached_state_db(&unversioned.path().join("state.db")).unwrap_err();
    assert!(
        error.starts_with("no Hermes schema version found;"),
        "{error}"
    );
}

#[test]
fn windows_sqlite_paths_require_an_absolute_local_drive() {
    assert_eq!(windows_uri_path(r"c:\").unwrap(), "/c:/");
    assert_eq!(
        windows_uri_path(r"\\?\Z:\home folder\state.db").unwrap(),
        "/Z:/home folder/state.db"
    );
    for path in [
        "",
        "C:",
        "C:state.db",
        r"0:\state.db",
        r"\state.db",
        r"\\server\share\state.db",
    ] {
        assert!(
            windows_uri_path(path).unwrap_err().contains("local drive"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn attached_sessions_follow_this_homes_and_yield_on_a_shared_id() {
    let home = home(Some(35), 0);
    let own = json!({"success": true, "results": [{"session_id": "up_one", "summary": "own"}],
                     "count": 1, "sessions_searched": 1});
    let merged = search(own, home.path(), Some("croft"), 3).await;
    assert_eq!(
        ids(&merged),
        [
            ("up_one".to_string(), None),
            ("up_two".to_string(), Some("attached".to_string()))
        ]
    );
    assert_eq!(merged["count"], 2);
    assert_eq!(merged["sessions_searched"], 3);
    assert!(merged["results"][1]["summary"]
        .as_str()
        .unwrap()
        .contains("Croft again."));

    let own = json!({"success": true, "results": [{"session_id": "mine"}], "count": 1});
    let full = search(own.clone(), home.path(), Some("croft"), 1).await;
    assert_eq!(ids(&full), [("mine".to_string(), None)]);
    let five: Vec<_> = (1..=5)
        .map(|n| json!({ "session_id": format!("own{n}") }))
        .collect();
    let five = json!({"success": true, "results": five, "count": 5});
    let shared = search(five, home.path(), Some("croft"), 5).await;
    assert_eq!(shared["count"], 5);
    assert_eq!(shared["results"][1]["home"], "attached");
    assert_eq!(shared["results"][3]["home"], "attached");
    let recent = search(own, home.path(), None, 5).await;
    assert_eq!(recent["count"], 3);
    assert_eq!(recent.get("sessions_searched"), None);
}

#[tokio::test]
async fn the_copy_decodes_content_and_leaves_metadata_rows_out() {
    let home = home(Some(35), 0);
    let empty = json!({"success": true, "results": []});
    let found = search(empty.clone(), home.path(), Some("ledger"), 5).await;
    let summary = found["results"][0]["summary"].as_str().unwrap();
    assert!(
        summary.contains("Find the croft ledger, café."),
        "{summary}"
    );
    assert!(
        !summary.contains("json:") && !summary.contains("\"Find"),
        "{summary}"
    );
    let metadata = search(empty, home.path(), Some("metadata"), 5).await;
    assert_eq!(metadata["count"], 0);
}

#[tokio::test]
async fn an_unpinned_schema_keeps_this_homes_results_and_names_the_version() {
    let home = home(Some(36), 0);
    let own = json!({"success": true, "results": [{"session_id": "mine"}], "count": 1});
    let merged = search(own, home.path(), Some("croft"), 5).await;
    assert_eq!(ids(&merged), [("mine".to_string(), None)]);
    assert_eq!(
        merged["attached_home_error"],
        "state.db: schema version 36 found; this build reads version 35 only"
    );
    let broken = with_attached_sessions(Arc::new(Own(json!("x"))), None);
    let text = broken.search(None, None, 1, None).await.unwrap();
    assert_eq!(text, "\"x\"");
    let unparsed = with_attached_sessions(
        Arc::new(OwnText("not json")),
        Some(home.path().to_path_buf()),
    );
    assert!(unparsed.search(None, None, 1, None).await.is_err());
}

#[tokio::test]
async fn a_copy_that_fails_is_reported_without_this_homes_results_changing() {
    let home = tempfile::tempdir().unwrap();
    Connection::open(home.path().join("state.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES (35);
             CREATE TABLE sessions (id TEXT PRIMARY KEY);",
        )
        .unwrap();
    let own = json!({"success": true, "results": [], "count": 0});
    let merged = search(own, home.path(), Some("croft"), 5).await;
    let error = merged["attached_home_error"].as_str().unwrap();
    assert!(error.starts_with("state.db: "), "{error}");
    assert!(error.contains("Failed to load sessions"), "{error}");
    assert_eq!(merged["count"], 0);
}

fn session_ids(results: &[Value]) -> Vec<&str> {
    results
        .iter()
        .map(|result| result["session_id"].as_str().unwrap())
        .collect()
}

#[test]
fn query_results_alternate_so_neither_home_crowds_the_other_out() {
    let session = |id: &str| json!({ "session_id": id });
    let own: Vec<_> = ["own1", "own2", "own3", "own4", "own5"]
        .map(session)
        .to_vec();
    let attached = ["up1", "own2", "up2"].map(session).to_vec();
    let merged = merge_results(own.clone(), attached, false, 5);
    assert_eq!(session_ids(&merged), ["own1", "up1", "own2", "up2", "own3"]);
    assert_eq!(merged[1]["home"], "attached");
    assert_eq!(merged[2].get("home"), None);
    let few = merge_results(
        own[..1].to_vec(),
        ["up1", "up2"].map(session).to_vec(),
        false,
        5,
    );
    assert_eq!(session_ids(&few), ["own1", "up1", "up2"]);
}

#[test]
fn recent_sessions_merge_newest_first_and_this_homes_win_a_tie() {
    let session = |id: &str, active: &str| json!({ "session_id": id, "last_active": active });
    let own = vec![
        session("old", "2026-12-01T00:00:00Z"),
        session("tie_own", "2026-12-10T00:00:00Z"),
        json!({ "session_id": "undated" }),
    ];
    let attached = vec![
        session("new", "2026-12-12T00:00:00.000Z"),
        session("tie_up", "2026-12-10T00:00:00.000Z"),
        session("old", "2026-12-13T00:00:00.000Z"),
    ];
    let merged = merge_results(own, attached, true, 4);
    assert_eq!(session_ids(&merged), ["new", "tie_own", "tie_up", "old"]);
    assert_eq!(merged[3]["last_active"], "2026-12-01T00:00:00Z");
}

#[tokio::test]
async fn an_attached_search_that_fails_is_reported() {
    let failing = AttachedSessionSearch {
        own: Arc::new(Own(json!({"success": true, "results": []}))),
        state_db: PathBuf::new(),
        attached: OnceLock::from(Ok(
            Box::new(OwnText("not json")) as Box<dyn SessionSearchBackend>
        )),
    };
    let text = failing.search(Some("croft"), None, 5, None).await.unwrap();
    let merged: Value = serde_json::from_str(&text).unwrap();
    let error = merged["attached_home_error"].as_str().unwrap();
    assert!(error.starts_with("state.db: "), "{error}");
}

#[cfg(unix)]
#[test]
fn session_copy_is_private_even_before_schema_validation() {
    use std::os::unix::fs::PermissionsExt;

    let source = home(None, 0);
    let db = source.path().join("state.db");
    let copy = copy_nofollow_state_db(&db).unwrap();
    let copied = copy.path().join("state.db");
    for path in [copy.path(), copied.as_path()] {
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    assert_eq!(fs::read(&copied).unwrap(), fs::read(db).unwrap());
    drop(copy);
    assert!(!copied.exists());
}

#[cfg(unix)]
#[test]
fn session_copy_refuses_a_fifo_without_a_writer() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("state.db");
    assert!(std::process::Command::new("mkfifo")
        .arg(&db)
        .status()
        .unwrap()
        .success());
    assert!(copy_nofollow_state_db(&db).is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_state_db_is_refused() {
    let outside = home(Some(35), 0);
    let attached = tempfile::tempdir().unwrap();
    let link = attached.path().join("state.db");
    std::os::unix::fs::symlink(outside.path().join("state.db"), &link).unwrap();
    let err = open_attached_state_db(&link).unwrap_err();
    assert_eq!(err, "not in the attached home");
}

#[tokio::test]
async fn overlapping_ids_still_fill_limit_with_unique_attached_matches() {
    let attached = home(Some(35), 0);
    let conn = Connection::open(attached.path().join("state.db")).unwrap();
    for (i, id) in ["s1", "s2", "s3", "s4", "s5", "u6"].iter().enumerate() {
        let ts = 1_700_000_000i64 - (i as i64) * 60;
        conn.execute(
            "INSERT INTO sessions (id, source, model, title, started_at, last_activity_at)
             VALUES (?1, 'cli', 'm', ?1, ?2, ?2)",
            rusqlite::params![id, ts],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO messages (session_id, role, content, timestamp, active)
             VALUES (?1, 'user', 'croft match', ?2, 1)",
            rusqlite::params![id, ts],
        )
        .unwrap();
    }
    drop(conn);
    let own_rows: Vec<Value> = ["s1", "s2", "s3", "s4", "s5"]
        .into_iter()
        .map(|id| json!({"session_id": id}))
        .collect();
    let own = json!({
        "success": true,
        "results": own_rows,
        "count": 5
    });
    let merged = search(own, attached.path(), Some("croft"), 5).await;
    let found = ids(&merged);
    assert!(
        found
            .iter()
            .any(|(id, h)| id == "u6" && h.as_deref() == Some("attached")),
        "expected unique 6th attached session u6 after 5 overlapping IDs: {found:?}"
    );
}

struct OwnText(&'static str);

#[async_trait]
impl SessionSearchBackend for OwnText {
    async fn search(
        &self,
        _: Option<&str>,
        _: Option<&str>,
        _: usize,
        _: Option<&str>,
    ) -> Result<String, ToolError> {
        Ok(self.0.to_string())
    }
}

fn skills(root: &Path) -> Arc<dyn SkillProvider> {
    Arc::new(SkillManager::new(Arc::new(FileSkillStore::new(
        root.join("skills"),
    ))))
}

fn write_skill(root: &Path, name: &str, body: &str) {
    let dir = root.join("skills").join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: {body}\n---\n{body}\n"),
    )
    .unwrap();
}

/// This home with a `notes` skill, attached to one with `notes` and `ledger`.
fn skill_homes() -> (tempfile::TempDir, tempfile::TempDir, Arc<dyn SkillProvider>) {
    let (own_home, upstream) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write_skill(own_home.path(), "notes", "Own notes.");
    write_skill(upstream.path(), "notes", "Upstream notes.");
    write_skill(upstream.path(), "ledger", "Upstream ledger.");
    let provider =
        with_attached_skills(skills(own_home.path()), Some(upstream.path().to_path_buf()));
    (own_home, upstream, provider)
}

#[tokio::test]
async fn this_homes_skill_wins_a_shared_name() {
    let (_own_home, _upstream, provider) = skill_homes();
    let notes = provider.get_skill("notes").await.unwrap().unwrap();
    assert!(notes.content.contains("Own notes."));
    let ledger = provider.get_skill("ledger").await.unwrap().unwrap();
    assert!(ledger.content.contains("Upstream ledger."));
    assert!(provider.get_skill("absent").await.unwrap().is_none());
    let mut names: Vec<_> = provider
        .list_skills()
        .await
        .unwrap()
        .into_iter()
        .map(|meta| meta.name)
        .collect();
    names.sort();
    assert_eq!(names, ["ledger", "notes"]);
}

#[tokio::test]
async fn edits_to_skills_stay_in_this_home() {
    let (own_home, upstream, provider) = skill_homes();
    let before = fs::read(upstream.path().join("skills/ledger/SKILL.md")).unwrap();
    provider
        .update_skill("ledger", "## Steps\n1. Edited ledger.")
        .await
        .unwrap();
    assert_eq!(
        fs::read(upstream.path().join("skills/ledger/SKILL.md")).unwrap(),
        before
    );
    let own_ledger = fs::read_to_string(own_home.path().join("skills/ledger/SKILL.md")).unwrap();
    assert!(own_ledger.contains("Edited ledger."), "{own_ledger}");
    provider
        .update_skill("notes", "## Steps\n1. Edited notes.")
        .await
        .unwrap();
    let own_notes = fs::read_to_string(own_home.path().join("skills/notes/SKILL.md")).unwrap();
    assert!(own_notes.contains("Edited notes."), "{own_notes}");
    assert!(provider.update_skill("absent", "x").await.is_err());
    provider
        .create_skill("fresh", "## Steps\n1. Fresh.", None)
        .await
        .unwrap();
    assert!(own_home.path().join("skills/fresh/SKILL.md").is_file());
    provider.delete_skill("notes").await.unwrap();
    assert!(!own_home.path().join("skills/notes").exists());
    assert!(upstream.path().join("skills/notes/SKILL.md").is_file());
}

#[test]
fn skills_attach_only_from_an_existing_folder() {
    let own_home = tempfile::tempdir().unwrap();
    let own = skills(own_home.path());
    assert!(Arc::ptr_eq(&with_attached_skills(own.clone(), None), &own));
    let upstream = tempfile::tempdir().unwrap();
    let attached = with_attached_skills(own.clone(), Some(upstream.path().to_path_buf()));
    assert!(Arc::ptr_eq(&attached, &own));
    assert!(!upstream.path().join("skills").exists());
}
