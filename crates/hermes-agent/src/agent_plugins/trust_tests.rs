use super::*;
use tempfile::TempDir;

const COMMIT_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const COMMIT_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

#[test]
fn no_file_means_no_grants() {
    let home = TempDir::new().unwrap();
    assert_eq!(load_grants(home.path()).unwrap(), Vec::new());
    assert_eq!(
        trust_path(home.path()),
        home.path().join("plugin-trust.json")
    );
    assert!(!revoke(home.path(), "demo", "srv").unwrap());
    assert!(!trust_path(home.path()).exists());
}

#[test]
fn a_grant_holds_only_at_its_commit() {
    let home = TempDir::new().unwrap();
    grant(home.path(), "demo", "srv", COMMIT_A).unwrap();
    let grants = load_grants(home.path()).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(
        (
            grants[0].plugin.as_str(),
            grants[0].server.as_str(),
            grants[0].commit.as_str()
        ),
        ("demo", "srv", COMMIT_A)
    );
    assert!(!grants[0].granted_at.is_empty());
    assert!(is_granted(&grants, "demo", "srv", Some(COMMIT_A)));
    assert!(!is_granted(&grants, "demo", "srv", Some(COMMIT_B)));
    assert!(!is_granted(&grants, "demo", "srv", None));
    assert!(!is_granted(&grants, "demo", "other", Some(COMMIT_A)));
    assert!(!is_granted(&grants, "else", "srv", Some(COMMIT_A)));

    // Granting again replaces the grant rather than adding one.
    grant(home.path(), "demo", "srv", COMMIT_B).unwrap();
    grant(home.path(), "demo", "other", COMMIT_B).unwrap();
    let grants = load_grants(home.path()).unwrap();
    assert_eq!(grants.len(), 2);
    assert!(!is_granted(&grants, "demo", "srv", Some(COMMIT_A)));
    assert!(is_granted(&grants, "demo", "srv", Some(COMMIT_B)));

    assert!(revoke(home.path(), "demo", "srv").unwrap());
    let grants = load_grants(home.path()).unwrap();
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].server, "other");
    assert!(!revoke(home.path(), "demo", "srv").unwrap());
}

#[test]
fn an_edit_cannot_overwrite_a_concurrent_revocation() {
    let home = TempDir::new().unwrap();
    let guard = lock_state(home.path()).unwrap();
    assert!(grant(home.path(), "demo", "srv", COMMIT_A).is_err());
    assert!(revoke(home.path(), "demo", "srv").is_err());
    drop(guard);
    let lock = home.path().join("plugin-state.lock");
    std::fs::hard_link(&lock, home.path().join("alias")).unwrap();
    assert!(lock_state(home.path()).is_err());
}

#[test]
fn the_file_is_versioned_json() {
    let home = TempDir::new().unwrap();
    grant(home.path(), "demo", "srv", COMMIT_A).unwrap();
    let text = std::fs::read_to_string(trust_path(home.path())).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["version"], 1);
    assert_eq!(value["grants"][0]["plugin"], "demo");
    assert_eq!(value["grants"][0]["server"], "srv");
    assert_eq!(value["grants"][0]["commit"], COMMIT_A);
    assert!(value["grants"][0]["granted_at"].is_string());
    assert!(text.ends_with("}\n"));
}

#[test]
fn an_unusable_file_is_an_error_and_is_not_replaced() {
    let home = TempDir::new().unwrap();
    let path = trust_path(home.path());
    std::fs::write(&path, r#"{"version":2,"grants":[]}"#).unwrap();
    assert_eq!(
        load_grants(home.path()).unwrap_err(),
        format!("{}: unsupported version 2", path.display())
    );
    std::fs::write(&path, "{").unwrap();
    assert!(load_grants(home.path())
        .unwrap_err()
        .starts_with(&format!("cannot parse {}: ", path.display())));
    assert!(grant(home.path(), "demo", "srv", COMMIT_A).is_err());
    assert!(revoke(home.path(), "demo", "srv").is_err());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert!(load_grants(home.path())
        .unwrap_err()
        .starts_with(&format!("cannot read {}: ", path.display())));
}

#[test]
fn a_write_into_a_missing_home_fails() {
    let home = TempDir::new().unwrap();
    let missing = home.path().join("absent");
    let err = grant(&missing, "demo", "srv", COMMIT_A).unwrap_err();
    assert!(
        err.starts_with(&format!(
            "cannot write {}: ",
            trust_path(&missing).display()
        )),
        "{err}"
    );
}
