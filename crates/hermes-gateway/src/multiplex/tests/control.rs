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
    assert!(home.join(RESTART_MARKER).is_file());
    #[cfg(unix)]
    assert_eq!(mode(&home.join(RESTART_MARKER)), 0o600);
    assert!(take_restart_request(home));
    assert!(!home.join(RESTART_MARKER).exists());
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

#[test]
fn concurrent_status_reads_never_see_truncated_json() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().to_path_buf();
    let initial = ChildrenStatus {
        supervisor_pid: 1,
        children: BTreeMap::from([("work".into(), ChildState::Running { pid: 100 })]),
    };
    crate::multiplex::control::write_status(&root, &initial).unwrap();

    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_writer = done.clone();
    let root_writer = root.clone();
    let writer = std::thread::spawn(move || {
        for i in 0..50u32 {
            let status = ChildrenStatus {
                supervisor_pid: i,
                children: BTreeMap::from([("work".into(), ChildState::Running { pid: 100 + i })]),
            };
            crate::multiplex::control::write_status(&root_writer, &status).unwrap();
        }
        done_writer.store(true, std::sync::atomic::Ordering::Release);
    });
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        assert!(read_status(&root).is_some(), "reader saw truncated status");
    }
    writer.join().unwrap();
    assert_eq!(read_status(&root).unwrap().supervisor_pid, 49);
    // Cover error cleanup paths (missing parent and rename over directory).
    assert!(crate::multiplex::control::write_status(&root.join("missing"), &initial).is_err());
    let dir_target = tmp.path().join("as-dir");
    fs::create_dir_all(dir_target.join(CHILDREN_FILE)).unwrap();
    assert!(crate::multiplex::control::write_status(&dir_target, &initial).is_err());
}
