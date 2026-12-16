use super::tests::{open_tar_gz, write_tar_gz};
use super::*;
use tempfile::tempdir;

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

#[cfg(windows)]
#[test]
fn an_undecodable_later_path_preserves_the_first_file() {
    let tmp = tempdir().unwrap();
    let hermes = tmp.path().join("hermes");
    std::fs::create_dir(&hermes).unwrap();
    let original = hermes.join("first.txt");
    std::fs::write(&original, b"keep").unwrap();

    let archive = tmp.path().join("names.tar.gz");
    let file = std::fs::File::create(&archive).unwrap();
    let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    let mut builder = tar::Builder::new(encoder);
    for name in [b"hermes/first.txt".as_slice(), b"hermes/\xff"] {
        let mut header = tar::Header::new_gnu();
        header.as_gnu_mut().unwrap().name[..name.len()].copy_from_slice(name);
        header.set_entry_type(tar::EntryType::Regular);
        header.set_size(3);
        header.set_mode(0o600);
        header.set_cksum();
        builder.append(&header, b"new".as_slice()).unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap();

    let roots = ExternalRestoreRoots::from_declared_paths(tmp.path(), &hermes, []);
    let err =
        restore_backup_archive_with_roots(open_tar_gz(&archive), &hermes, &roots).unwrap_err();
    assert!(err.to_string().contains("Archive entry error"), "{err}");
    assert_eq!(std::fs::read(original).unwrap(), b"keep");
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
