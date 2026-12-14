use std::collections::BTreeMap;

use super::*;
use crate::multiplex::{
    park, read_status, request_restart, take_restart_request, unpark, ChildState, ChildrenStatus,
    CHILDREN_FILE, PARKED_MARKER, RESTART_MARKER,
};

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn park_unpark_and_restart_requests_are_owner_only_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    assert!(!unpark(home).unwrap());
    park(home).unwrap();
    assert!(home.join(PARKED_MARKER).exists());
    #[cfg(unix)]
    assert_eq!(mode(&home.join(PARKED_MARKER)), 0o600);
    assert!(unpark(home).unwrap());
    assert!(!home.join(PARKED_MARKER).exists());

    assert!(!take_restart_request(home));
    request_restart(home).unwrap();
    #[cfg(unix)]
    assert_eq!(mode(&home.join(RESTART_MARKER)), 0o600);
    assert!(take_restart_request(home));
    assert!(!take_restart_request(home));
}

#[test]
fn a_marker_that_cannot_be_removed_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    fs::create_dir(tmp.path().join(PARKED_MARKER)).unwrap();
    assert!(unpark(tmp.path()).is_err());
    assert!(park(tmp.path()).is_err());
}

#[test]
fn the_status_file_round_trips_and_renders_each_state() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    assert_eq!(read_status(root), None);
    let children = BTreeMap::from([
        ("a".to_string(), ChildState::Starting),
        ("b".to_string(), ChildState::Running { pid: 7 }),
        ("c".to_string(), ChildState::Parked),
        ("d".to_string(), ChildState::Elsewhere { pid: Some(8) }),
        ("e".to_string(), ChildState::Elsewhere { pid: None }),
        ("f".to_string(), ChildState::Waiting { seconds: 4 }),
        (
            "g".to_string(),
            ChildState::Held {
                reason: "why".into(),
            },
        ),
    ]);
    let status = ChildrenStatus {
        supervisor_pid: 42,
        children,
    };
    crate::multiplex::control::write_status(root, &status).unwrap();
    #[cfg(unix)]
    assert_eq!(mode(&root.join(CHILDREN_FILE)), 0o600);
    assert_eq!(read_status(root).as_ref(), Some(&status));
    assert_eq!(
        status.render(),
        "Profiles served by this gateway (PID 42):\n\
         \x20 a: starting\n\
         \x20 b: running (PID 7)\n\
         \x20 c: parked (gateway.parked; `gateway start` serves it again)\n\
         \x20 d: served elsewhere (its own gateway, PID 8); checked again each minute\n\
         \x20 e: served elsewhere (its own gateway); checked again each minute\n\
         \x20 f: exited; starting again in 4 s\n\
         \x20 g: not served: why\n"
    );
    assert!(crate::multiplex::control::remove_status(root).unwrap());
    assert!(!crate::multiplex::control::remove_status(root).unwrap());

    fs::write(root.join(CHILDREN_FILE), "not json").unwrap();
    assert_eq!(read_status(root), None);
    assert_eq!(
        ChildrenStatus::default().render(),
        "Profiles served by this gateway (PID 0):\n  none besides default\n"
    );
}
