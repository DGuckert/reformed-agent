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
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();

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
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();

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
    let corrupt = open_tar_gz(&corrupt_path);
    let err = restore_backup_archive_with_roots(corrupt, &hermes, &roots).unwrap_err();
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
    let conflict = open_tar_gz(&conflict_path);
    let err = restore_backup_archive_with_roots(conflict, &hermes, &roots).unwrap_err();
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

    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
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
    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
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
    let original = hermes.join("a.txt");
    std::fs::write(&original, b"keep me").unwrap();
    write_tar_gz(
        &archive_path,
        &[
            ("hermes/a.txt", tar::EntryType::Regular, b"1234567890"),
            ("hermes/b.txt", tar::EntryType::Regular, b"1234567890"),
        ],
    );

    let err = restore_backup_archive_with_limits(
        open_tar_gz(&archive_path),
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
    assert_eq!(std::fs::read(&original).unwrap(), b"keep me");

    let err = restore_backup_archive_with_limits(
        open_tar_gz(&archive_path),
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
        open_tar_gz(&archive_path),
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
    assert_eq!(std::fs::read(&original).unwrap(), b"keep me");
    assert!(!hermes.join("b.txt").exists());
}

#[test]
#[cfg(unix)]
fn non_seekable_backup_reports_the_rewind_and_leaves_the_destination_alone() {
    use std::os::fd::OwnedFd;
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let (source, writer) = std::os::unix::net::UnixStream::pair().unwrap();
    drop(writer);
    let file = std::fs::File::from(OwnedFd::from(source));
    let archive = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let roots = ExternalRestoreRoots::from_declared_paths(dir.path(), &dest, []);
    let err = restore_backup_archive_with_roots(archive, &dest, &roots).unwrap_err();
    assert!(err.to_string().contains("Rewind backup:"), "{err}");
    assert!(!dest.exists());
}

#[test]
fn restore_backup_archive_succeeds_within_limits() {
    let tmp = tempdir().unwrap();
    let hermes = tmp.path().join(".hermes");
    let roots = ExternalRestoreRoots::from_declared_paths(tmp.path(), &hermes, []);
    let path = tmp.path().join("ok.tar.gz");
    write_tar_gz(
        &path,
        &[
            ("hermes/one.txt", tar::EntryType::Regular, b"hello"),
            ("hermes/two.txt", tar::EntryType::Regular, b"world"),
        ],
    );
    let limits = RestoreLimits {
        max_entries: 2,
        max_entry_bytes: 5,
        max_total_bytes: 10,
    };
    let report =
        restore_backup_archive_with_limits(open_tar_gz(&path), &hermes, &roots, limits).unwrap();
    assert_eq!((report.restored, report.restored_external), (2, 0));
    assert_eq!(std::fs::read(hermes.join("one.txt")).unwrap(), b"hello");
    assert_eq!(std::fs::read(hermes.join("two.txt")).unwrap(), b"world");
}

#[test]
fn rewriting_the_input_after_preflight_cannot_change_the_restore() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let hermes = home.join(".hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::write(hermes.join("existing"), b"keep").unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let path = tmp.path().join("backup.tar.gz");
    let limits = RestoreLimits {
        max_entries: 1,
        max_entry_bytes: 16,
        max_total_bytes: 16,
    };
    write_tar_gz(
        &path,
        &[("hermes/saved", tar::EntryType::Regular, b"original")],
    );
    let checked = checked_backup(open_tar_gz(&path), limits).unwrap();
    write_tar_gz(
        &path,
        &[
            ("hermes/existing", tar::EntryType::Regular, b"changed"),
            ("hermes/late", tar::EntryType::Regular, b"late"),
        ],
    );
    restore_checked_backup(checked, &hermes, &roots, limits).unwrap();
    assert_eq!(std::fs::read(hermes.join("existing")).unwrap(), b"keep");
    assert_eq!(std::fs::read(hermes.join("saved")).unwrap(), b"original");
    assert!(!hermes.join("late").exists());
}

#[test]
fn restore_counts_the_effective_pax_size() {
    let sandbox = tempfile::tempdir().unwrap();
    let path = sandbox.path().join("pax.tar.gz");
    let file = std::fs::File::create(&path).unwrap();
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut tar = tar::Builder::new(enc);
    tar.append_pax_extensions([("size", b"5".as_slice())])
        .unwrap();
    let mut header = tar::Header::new_ustar();
    header.set_size(0);
    header.set_mode(0o600);
    tar.append_data(&mut header, "hermes/data", b"hello".as_slice())
        .unwrap();
    tar.into_inner().unwrap().finish().unwrap();

    let home = sandbox.path().join("home");
    let dest = home.join(".hermes");
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &dest, []);
    for (max_entry_bytes, max_total_bytes, why) in [
        (4, 5, "entry exceeds uncompressed size limit"),
        (5, 4, "cumulative uncompressed size limit"),
    ] {
        let limits = RestoreLimits {
            max_entries: 1,
            max_entry_bytes,
            max_total_bytes,
        };
        let err = restore_backup_archive_with_limits(open_tar_gz(&path), &dest, &roots, limits)
            .unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
        assert!(!dest.exists());
    }
    restore_backup_archive_with_roots(open_tar_gz(&path), &dest, &roots).unwrap();
    assert_eq!(std::fs::read(dest.join("data")).unwrap(), b"hello");
}

#[test]
fn streamed_bytes_still_obey_both_limits() {
    use std::io::Read;
    for (max_entry_bytes, max_total_bytes, why) in [
        (1, 2, "entry exceeds uncompressed size limit"),
        (2, 1, "cumulative uncompressed size limit"),
    ] {
        let mut total = 0;
        let mut bytes = &b"ok"[..];
        let mut reader = LimitedRestoreReader {
            inner: &mut bytes,
            entry_bytes: 0,
            total_bytes: &mut total,
            limits: RestoreLimits {
                max_entries: 1,
                max_entry_bytes,
                max_total_bytes,
            },
        };
        let err = reader.read_to_end(&mut Vec::new()).unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
    }
}

#[test]
fn skipped_members_count_before_any_destination_is_created() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let hermes = home.join(".hermes");
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let archive = tmp.path().join("skipped.tar.gz");
    let keep = ("hermes/keep", tar::EntryType::Regular, b"ok".as_slice());
    // A bare prefix has no relative path. Other unrecognised paths are legacy files.
    let skipped = ("hermes", tar::EntryType::Regular, b"four".as_slice());
    write_tar_gz(&archive, &[keep, skipped]);
    let reversed = tmp.path().join("skipped-first.tar.gz");
    write_tar_gz(&reversed, &[skipped, keep]);
    let extraction = home.join("extraction");
    let extraction_roots = ExternalRestoreRoots::from_declared_paths(&home, &extraction, []);
    for (max_entries, max_entry_bytes, max_total_bytes, why) in [
        (1, 4, 6, "maximum entry count"),
        (2, 3, 6, "entry exceeds uncompressed size limit"),
        (2, 4, 5, "cumulative uncompressed size limit"),
    ] {
        let limits = RestoreLimits {
            max_entries,
            max_entry_bytes,
            max_total_bytes,
        };
        let err =
            restore_backup_archive_with_limits(open_tar_gz(&archive), &hermes, &roots, limits)
                .unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
        assert!(!hermes.exists());

        // Exercise extraction independently. The skipped first member must consume budget.
        let err = restore_checked_backup(
            open_tar_gz(&reversed),
            &extraction,
            &extraction_roots,
            limits,
        )
        .unwrap_err();
        assert!(err.to_string().contains(why), "{err}");
        assert!(std::fs::read_dir(&extraction).unwrap().next().is_none());
    }
    let limits = RestoreLimits {
        max_entries: 2,
        max_entry_bytes: 4,
        max_total_bytes: 6,
    };
    let report =
        restore_backup_archive_with_limits(open_tar_gz(&archive), &hermes, &roots, limits).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 0));
    assert_eq!(std::fs::read(hermes.join("keep")).unwrap(), b"ok");
    assert!(!hermes.join("hermes").exists());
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

    let archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 1);
    let mode = std::fs::metadata(hermes.join("run.sh"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!(mode, 0o755);
}
