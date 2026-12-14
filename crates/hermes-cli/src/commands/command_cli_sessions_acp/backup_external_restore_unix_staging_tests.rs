use super::confined_fs::{ConfinedFsError, RestoredFileId, RestoredFileMeta};
use rustix::fs::{Mode, OFlags, CWD};
use std::ffi::OsStr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use tempfile::tempdir;

fn open_dir_ro(path: &Path) -> std::os::fd::OwnedFd {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    rustix::fs::openat(CWD, path, flags, Mode::empty()).unwrap()
}

#[cfg(target_os = "linux")]
#[test]
fn s22_restore_below_setgid_parent_keeps_the_parent_mode() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o2770)).unwrap();
    // Without O_TMPFILE the restore stages in a new directory, which inherits setgid.
    super::confined_fs::write_confined_file_with_tmpfile_hooks(
        &dir,
        Path::new("new.txt"),
        &mut &b"restored"[..],
        RestoredFileMeta::default(),
        Some(rustix::io::Errno::OPNOTSUPP),
        None,
    )
    .unwrap();
    assert_eq!(std::fs::read(dir.join("new.txt")).unwrap(), b"restored");
    assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o7777, 0o2770);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn s23_new_leaf_publication_keeps_a_competing_file_and_moves_the_stage_entry() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let fd = open_dir_ro(dir);
    let (source, dest) = (dir.join("staged"), dir.join("final"));
    std::fs::write(&source, b"restored").unwrap();
    let st = std::fs::metadata(&source).unwrap();
    let id = RestoredFileId {
        volume: st.dev(),
        file_id: u128::from(st.ino()),
    };
    let publish = || {
        super::confined_fs::publish_verified_stage_entry(
            &fd,
            OsStr::new("staged"),
            &fd,
            OsStr::new("final"),
            &id,
            false,
        )
    };
    std::fs::write(&dest, b"existing").unwrap();
    let err = publish().unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing");
    std::fs::remove_file(&dest).unwrap();
    publish().unwrap();
    assert_eq!(std::fs::read(&dest).unwrap(), b"restored");
    // tmpfs and ext4 support the exclusive rename, so no hard link remains.
    assert!(!source.try_exists().unwrap());
}

#[test]
fn s23_new_leaf_falls_back_to_a_link_only_where_exclusive_rename_is_unsupported() {
    use rustix::io::Errno;

    let tmp = tempdir().unwrap();
    let dir = tmp.path();
    let fd = open_dir_ro(dir);
    std::fs::write(dir.join("staged"), b"restored").unwrap();
    let publish = |renamed, leaf: &str| {
        super::confined_fs::publish_new_leaf(renamed, &fd, OsStr::new("staged"), &fd, OsStr::new(leaf))
    };
    for (n, unsupported) in [Errno::NOSYS, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP]
        .into_iter()
        .enumerate()
    {
        let leaf = format!("linked-{n}");
        publish(Err(unsupported), &leaf).unwrap();
        assert_eq!(std::fs::read(dir.join(&leaf)).unwrap(), b"restored");
    }
    // A completed rename or a collision is final: nothing is linked.
    publish(Ok(()), "renamed").unwrap();
    let err = publish(Err(Errno::EXIST), "collided").unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.kind() == std::io::ErrorKind::AlreadyExists),
        "{err:?}"
    );
    assert!(!dir.join("renamed").exists() && !dir.join("collided").exists());
}

#[test]
fn staged_publication_refuses_a_leaf_created_after_inspection() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let private = dir.join("private-stage");
    std::fs::create_dir(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("final"), b"competing").unwrap();

    let (parent_fd, stage_fd) = (open_dir_ro(&dir), open_dir_ro(&private));
    let err = super::confined_fs::publish_in_opened_stage_dir(
        &stage_fd,
        OsStr::new("p-new"),
        &parent_fd,
        OsStr::new("final"),
        &mut &b"restored"[..],
        RestoredFileMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)), "{err:?}");
    assert_eq!(std::fs::read(dir.join("final")).unwrap(), b"competing");
}

#[cfg(target_os = "linux")]
#[test]
fn tmpfile_replacement_refuses_a_swapped_stage_entry() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    std::fs::write(dir.join("auth.json"), b"existing").unwrap();
    // With no link error the hook stages an impostor instead of the payload.
    let err = super::confined_fs::write_confined_file_with_tmpfile_hooks(
        &dir,
        Path::new("auth.json"),
        &mut &b"restored"[..],
        RestoredFileMeta::default(),
        None,
        None,
    )
    .unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("identity changed")),
        "{err:?}"
    );
    assert_eq!(std::fs::read(dir.join("auth.json")).unwrap(), b"existing");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
}

#[test]
fn s19_unix_rejects_nonprivate_stage_dir_before_reading_payload() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("s19");
    let nonprivate = dir.join("public-stage");
    std::fs::create_dir_all(&nonprivate).unwrap();
    std::fs::set_permissions(&nonprivate, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (parent_fd, stage_fd) = (open_dir_ro(&dir), open_dir_ro(&nonprivate));
    let mut payload = std::io::Cursor::new(b"secret-payload");
    let err = super::confined_fs::publish_in_opened_stage_dir(
        &stage_fd,
        OsStr::new("p-secret"),
        &parent_fd,
        OsStr::new("secret.txt"),
        &mut payload,
        RestoredFileMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert_eq!(
        payload.position(),
        0,
        "payload bytes must not be read into a non-private stage dir"
    );
    assert!(!dir.join("secret.txt").exists());
    assert!(!nonprivate.join("p-secret").exists());
}

#[test]
fn s20_unix_absent_leaf_collision_rejects_without_mutating_competing_symlink() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("s20");
    let private = dir.join("private-stage");
    std::fs::create_dir_all(&private).unwrap();
    std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();

    let outside = tmp.path().join("outside-untouched.txt");
    std::fs::write(&outside, b"outside-untouched").unwrap();
    let competing = dir.join("competing-link");
    std::os::unix::fs::symlink(&outside, &competing).unwrap();

    let staged = private.join("p-ok");
    std::fs::write(&staged, b"payload").unwrap();
    let st = std::fs::metadata(&staged).unwrap();
    let staged_id = RestoredFileId {
        volume: st.dev(),
        file_id: u128::from(st.ino()),
    };
    let (parent_fd, stage_fd) = (open_dir_ro(&dir), open_dir_ro(&private));
    let err = super::confined_fs::publish_verified_stage_entry(
        &stage_fd,
        OsStr::new("p-ok"),
        &parent_fd,
        OsStr::new("competing-link"),
        &staged_id,
        false,
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert!(std::fs::symlink_metadata(&competing)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(std::fs::read_link(&competing).unwrap(), outside);
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "outside-untouched"
    );
}
