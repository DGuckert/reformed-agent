use super::*;
use std::io::Write;
use tempfile::tempdir;

pub(super) fn write_tar_gz<P: AsRef<Path>>(path: &Path, entries: &[(P, tar::EntryType, &[u8])]) {
    let file = std::fs::File::create(path).expect("create archive");
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    for (name, kind, body) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(*kind);
        header.set_mode(0o600);
        let data: &[u8] = if kind.is_file() { body } else { &[] };
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name.as_ref(), data)
            .expect("append");
    }
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .expect("finish tar.gz");
}

pub(super) fn open_tar_gz(path: &Path) -> tar::Archive<flate2::read::GzDecoder<std::fs::File>> {
    let file = std::fs::File::open(path).expect("open archive");
    tar::Archive::new(flate2::read::GzDecoder::new(file))
}

#[test]
fn undeclared_external_members_are_refused_and_reported() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("malicious.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/config.yaml", tar::EntryType::Regular, b"ok: true\n"),
            ("external/.ssh", tar::EntryType::Directory, b""),
            (
                "external/.ssh/authorized_keys",
                tar::EntryType::Regular,
                b"k1",
            ),
            (
                "external/.ssh/authorized_keys",
                tar::EntryType::Regular,
                b"k2",
            ),
            ("external/.bashrc", tar::EntryType::Regular, b"pwned\n"),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"{}",
            ),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();

    assert_eq!(report.restored, 2);
    assert_eq!(report.restored_external, 1);
    assert_eq!(
        report.skipped_external,
        vec![
            "external/.ssh/authorized_keys".to_string(),
            "external/.bashrc".to_string(),
        ]
    );
    assert!(!home.join(".ssh").exists());
    assert!(!home.join(".bashrc").exists());
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/auth.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        std::fs::read_to_string(hermes.join("config.yaml")).unwrap(),
        "ok: true\n"
    );
}

#[test]
fn declared_roots_reject_home_itself_relative_outside_hermes_and_unresolvable() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (outside, blocker) = (tmp.path().join("outside"), home.join("blocker"));
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(&blocker, b"file").unwrap();
    std::fs::write(home.join("root-secret.txt"), b"secret").unwrap();

    let bad_home = ExternalRestoreRoots::from_declared_paths(
        Path::new(""),
        &hermes,
        [home.join(".openviking")],
    );
    assert!(bad_home
        .resolve(Path::new(".openviking/auth.json"), false)
        .is_none());

    let roots = ExternalRestoreRoots::from_declared_paths(
        &home,
        &hermes,
        [
            home.clone(),
            PathBuf::from(".openviking"),
            outside,
            hermes.join("nested"),
            blocker.join("impossible"),
            home.join(".openviking"),
        ],
    );
    assert!(roots.resolve(Path::new("root-secret.txt"), false).is_none());
    assert!(roots
        .resolve(Path::new(".hermes/nested/a.txt"), false)
        .is_none());
    assert!(roots
        .resolve(Path::new(".openviking/auth.json"), false)
        .is_some());

    let collected = collect_external_backup_files_from_paths(
        [home.clone(), PathBuf::from(".openviking")],
        &hermes,
        &home,
    );
    assert!(collected.is_empty());
}

#[test]
fn duplicate_archive_entries_restore_last_copy_and_count_once() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("dup.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/config.yaml", tar::EntryType::Regular, b"v1"),
            ("hermes/config.yaml", tar::EntryType::Regular, b"v2"),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"old",
            ),
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"new",
            ),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();

    assert_eq!(report.restored, 2);
    assert_eq!(report.restored_external, 1);
    assert!(report.skipped_external.is_empty());
    assert_eq!(
        std::fs::read_to_string(hermes.join("config.yaml")).unwrap(),
        "v2"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/auth.json")).unwrap(),
        "new"
    );
}

#[test]
fn installed_providers_declare_expected_external_backup_roots() {
    let paths = installed_memory_provider_backup_paths();
    let home = dirs::home_dir().expect("home_dir");
    for expected in [".openviking", ".honcho", ".hindsight"] {
        assert!(
            paths.iter().any(|p| p == &home.join(expected)),
            "missing expected provider backup root {expected} in {paths:?}"
        );
    }
}

#[test]
fn restore_reports_corrupt_archive_and_obstructed_file_extract_errors() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    let corrupt_path = tmp.path().join("corrupt.tar.gz");
    std::fs::File::create(&corrupt_path)
        .unwrap()
        .write_all(b"not-a-valid-gzip-stream")
        .unwrap();
    let mut corrupt = open_tar_gz(&corrupt_path);
    let err = restore_backup_archive_with_roots(&mut corrupt, &hermes, &roots).unwrap_err();
    assert!(
        matches!(err, hermes_core::AgentError::Io(ref msg) if msg.starts_with("Archive entry error: ")),
        "{err}"
    );

    std::fs::create_dir_all(hermes.join("dir_target")).unwrap();
    let conflict_path = tmp.path().join("conflict.tar.gz");
    write_tar_gz(
        &conflict_path,
        &[("hermes/dir_target", tar::EntryType::Regular, b"bytes")],
    );
    let mut conflict = open_tar_gz(&conflict_path);
    let err = restore_backup_archive_with_roots(&mut conflict, &hermes, &roots).unwrap_err();
    assert!(
        matches!(err, hermes_core::AgentError::Io(ref msg) if msg.starts_with("Extract error: ")),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn declared_symlink_root_restores_while_escaping_dangling_and_leaf_links_fail_closed() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (outside, real_ov, ssh_dir) = (
        tmp.path().join("outside"),
        home.join("real-openviking"),
        home.join(".ssh"),
    );
    for dir in [&hermes, &outside, &real_ov, &ssh_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    symlink(&real_ov, home.join(".openviking")).unwrap();
    symlink(&ssh_dir, real_ov.join("escape_ssh")).unwrap();
    symlink(outside.join("missing-dir"), real_ov.join("dangling")).unwrap();
    symlink(outside.join("secret.txt"), real_ov.join("leaf_link.json")).unwrap();
    symlink(&outside, hermes.join("escape_out")).unwrap();

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let archive_path = tmp.path().join("links.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                b"{\"ok\":1}",
            ),
            (
                "external/.openviking/escape_ssh/authorized_keys",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.openviking/dangling/file.txt",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.openviking/leaf_link.json",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "hermes/escape_out/pwned.txt",
                tar::EntryType::Regular,
                b"bad",
            ),
        ],
    );

    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(
        (
            report.restored,
            report.restored_external,
            report.skipped_external.len()
        ),
        (1, 1, 3)
    );
    assert_eq!(
        std::fs::read_to_string(real_ov.join("auth.json")).unwrap(),
        "{\"ok\":1}"
    );
    assert!(!ssh_dir.join("authorized_keys").exists());
    assert!(!outside.join("secret.txt").exists());
    assert!(!outside.join("pwned.txt").exists());
}

#[test]
fn declared_single_file_allows_exact_match_only_even_when_absent() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".honcho.json")]);
    assert!(roots.resolve(Path::new(".honcho.json"), false).is_some());
    assert!(roots.resolve(Path::new(".honcho.json"), true).is_none());
    assert!(roots
        .resolve(Path::new(".honcho.json/subdir/payload"), false)
        .is_none());

    let archive_path = tmp.path().join("single-file.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (
                "external/.honcho.json/subdir/payload",
                tar::EntryType::Regular,
                b"bad",
            ),
            (
                "external/.honcho.json",
                tar::EntryType::Regular,
                b"{\"ok\":true}",
            ),
        ],
    );
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(
        report.skipped_external,
        vec!["external/.honcho.json/subdir/payload"]
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".honcho.json")).unwrap(),
        "{\"ok\":true}"
    );
}

#[test]
fn restore_limits_enforce_entry_count_per_file_and_cumulative_byte_caps() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    let archive_path = tmp.path().join("limits.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/a.txt", tar::EntryType::Regular, b"1234567890"),
            ("hermes/b.txt", tar::EntryType::Regular, b"1234567890"),
        ],
    );

    let err = restore_backup_archive_with_limits(
        &mut open_tar_gz(&archive_path),
        &hermes,
        &roots,
        RestoreLimits {
            max_entries: 1,
            max_entry_bytes: 1024,
            max_total_bytes: 1024,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("maximum entry count"), "{err}");

    let err = restore_backup_archive_with_limits(
        &mut open_tar_gz(&archive_path),
        &hermes,
        &roots,
        RestoreLimits {
            max_entries: 10,
            max_entry_bytes: 8,
            max_total_bytes: 1024,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("entry exceeds uncompressed size limit"),
        "{err}"
    );

    let err = restore_backup_archive_with_limits(
        &mut open_tar_gz(&archive_path),
        &hermes,
        &roots,
        RestoreLimits {
            max_entries: 10,
            max_entry_bytes: 16,
            max_total_bytes: 15,
        },
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("cumulative uncompressed size limit"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn privileged_mode_bits_are_stripped_on_restore() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    let archive_path = tmp.path().join("suid.tar.gz");
    let file = std::fs::File::create(&archive_path).unwrap();
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(enc);
    let data = b"#!/bin/sh\necho hi\n";
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(data.len() as u64);
    header.set_mode(0o4755);
    header.set_cksum();
    tar.append_data(&mut header, "hermes/run.sh", &data[..])
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();

    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 1);
    let mode = std::fs::metadata(hermes.join("run.sh"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o755);
}
