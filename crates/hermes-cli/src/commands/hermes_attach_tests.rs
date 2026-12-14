//! An upstream Hermes home from the migration fixture, attached read-only.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use hermes_core::SkillProvider;
use hermes_skills::{FileSkillStore, SkillManager};
use hermes_tools::backends::attached_home::{with_attached_sessions, with_attached_skills};
use hermes_tools::{SessionSearchBackend, SqliteSessionSearchBackend};
use serde_json::Value;

use super::{attach_notices, KNOWN_CONFIG_VERSION};
use crate::commands::hermes_migrate::tests::{hermes_home, state_db, tree};

const CANARY: &str = "REFORMED_ATTACH_TEST_CANARY";

/// The fixture home at schema version 35, with a canary in its `.env`.
fn upstream(root: &Path) -> std::path::PathBuf {
    let home = hermes_home(root);
    rusqlite::Connection::open(home.join("state.db"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES (35);",
        )
        .unwrap();
    let mut env = fs::read_to_string(home.join(".env")).unwrap();
    env.push_str(&format!("{CANARY}=leaked\n"));
    fs::write(home.join(".env"), env).unwrap();
    home
}

/// A keyword search and a recent listing from an empty home find the
/// attached home's sessions.
async fn attached_sessions_are_found(own: &Path, upstream: &Path) {
    let own_sessions =
        SqliteSessionSearchBackend::new(own.join("sessions.db").to_str().unwrap()).unwrap();
    let sessions = with_attached_sessions(Arc::new(own_sessions), Some(upstream.to_path_buf()));
    for query in [Some("notes"), None] {
        let text = sessions.search(query, None, 5, None).await.unwrap();
        let found: Value = serde_json::from_str(&text).unwrap();
        assert!(found["count"].as_u64() >= Some(1), "{found}");
        assert_eq!(found["results"][0]["home"], "attached", "{found}");
    }
}

#[tokio::test]
async fn a_session_with_an_attached_home_changes_nothing_in_it() {
    let root = tempfile::tempdir().unwrap();
    let upstream = upstream(root.path());
    let own = root.path().join("own");
    fs::create_dir_all(own.join("memories")).unwrap();
    fs::write(own.join("memories/MEMORY.md"), "Own note.\n").unwrap();
    fs::create_dir_all(own.join("skills/notes")).unwrap();
    fs::write(
        own.join("skills/notes/SKILL.md"),
        "---\nname: notes\n---\nOwn notes.\n",
    )
    .unwrap();
    let before = tree(&upstream);

    let notices = attach_notices(&upstream);
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert!(notices[0].contains("read-only"), "{notices:?}");

    let (memory, user) = hermes_agent::context::load_memory_snapshot_with(&own, Some(&upstream));
    let memory = memory.unwrap();
    assert!(
        memory.ends_with("Own note.\n§\nPrefers metric units."),
        "{memory}"
    );
    assert!(user.unwrap().ends_with("Lives in Hobart."));

    let own_skills: Arc<dyn SkillProvider> = Arc::new(SkillManager::new(Arc::new(
        FileSkillStore::new(own.join("skills")),
    )));
    let skills = with_attached_skills(own_skills, Some(upstream.clone()));
    let notes = skills.get_skill("notes").await.unwrap().unwrap();
    assert!(notes.content.contains("Own notes."), "{}", notes.content);
    assert_eq!(skills.list_skills().await.unwrap().len(), 1);
    let commands = hermes_agent::skill_orchestrator::scan_skill_commands_with(
        &own.join("skills"),
        Some(&upstream.join("skills")),
        &[],
        &[],
    );
    assert!(commands["/notes"].skill_dir.starts_with(&own));

    attached_sessions_are_found(&own, &upstream).await;

    assert_eq!(tree(&upstream), before);
    for sidecar in ["state.db-wal", "state.db-shm", "state.db-journal"] {
        assert!(!upstream.join(sidecar).exists(), "{sidecar}");
    }
    assert!(std::env::var_os(CANARY).is_none());
}

#[test]
fn notices_name_a_missing_home_a_newer_config_and_an_unread_state_db() {
    let root = tempfile::tempdir().unwrap();
    let missing = root.path().join("missing");
    assert_eq!(
        attach_notices(&missing),
        [format!(
            "Attached Hermes home {} is not a folder, so nothing is attached.",
            missing.display()
        )]
    );

    let home = root.path().join("hermes");
    fs::create_dir(&home).unwrap();
    let config = |version: u64| {
        fs::write(
            home.join("config.yaml"),
            format!("_config_version: {version}\n"),
        )
        .unwrap();
        attach_notices(&home)
    };
    let known = config(KNOWN_CONFIG_VERSION);
    assert_eq!(known.len(), 2, "{known:?}");
    assert_eq!(
        known[1],
        "Its sessions are not searched: state.db: not in the attached home."
    );
    let newer = config(KNOWN_CONFIG_VERSION + 1);
    assert_eq!(
        newer[1],
        "Warning: its config.yaml is version 59, newer than version 58, the newest this build knows; the home stays attached read-only."
    );

    state_db(&home.join("state.db"));
    let unversioned = attach_notices(&home);
    assert!(
        unversioned[2].starts_with("Its sessions are not searched: state.db: no Hermes schema"),
        "{unversioned:?}"
    );
}
