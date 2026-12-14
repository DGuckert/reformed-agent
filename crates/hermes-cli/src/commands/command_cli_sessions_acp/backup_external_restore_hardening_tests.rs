use super::confined_fs::{ConfinedFsError, RestoredFileMeta};
use super::tests::{open_tar_gz, write_tar_gz};
use super::*;
use std::collections::HashSet;
use std::io::Read;
use std::time::{Duration, UNIX_EPOCH};
use tempfile::tempdir;

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated archive read error"))
    }
}

pub(super) fn write_tar_gz_with_meta(path: &Path, entries: &[(&str, u32, u64, &[u8])]) {
    let file = std::fs::File::create(path).expect("create archive");
    let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
    let mut builder = tar::Builder::new(enc);
    for (name, mode, mtime, body) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(*mode);
        header.set_mtime(*mtime);
        header.set_size(body.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name, *body)
            .expect("append");
    }
    builder
        .into_inner()
        .and_then(flate2::write::GzEncoder::finish)
        .expect("finish tar.gz");
}

#[test]
fn s3_nested_member_under_regular_file_propagates_io_error() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::write(hermes.join("a"), b"regular").unwrap();
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);

    for member in ["hermes/a/b/c", "hermes/a/b"] {
        let archive_path = tmp.path().join("notdir.tar.gz");
        write_tar_gz(&archive_path, &[(member, tar::EntryType::Regular, b"x")]);
        let mut archive = open_tar_gz(&archive_path);
        let err = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap_err();
        assert!(
            matches!(err, hermes_core::AgentError::Io(ref msg) if msg.starts_with("Create dir error: ")),
            "{member}: {err}"
        );
    }
    assert_eq!(std::fs::read(hermes.join("a")).unwrap(), b"regular");
    let direct_err = ensure_confined_dir(&hermes.canonicalize().unwrap(), Path::new("a/sub"))
        .expect_err("regular file cannot be traversed as directory");
    assert!(matches!(
        confined_fs_error_to_agent(direct_err),
        hermes_core::AgentError::Io(ref msg) if msg.starts_with("Create dir error: ")
    ));
}

#[test]
fn i1_unresolvable_hermes_disables_external_roots_and_backup_collection() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let ov = home.join(".openviking");
    std::fs::create_dir_all(&ov).unwrap();
    std::fs::write(ov.join("auth.json"), b"{}").unwrap();

    let roots = ExternalRestoreRoots::from_declared_paths(&home, Path::new(""), [ov.clone()]);
    assert!(roots
        .resolve(Path::new(".openviking/auth.json"), false)
        .is_none());
    assert!(collect_external_backup_files_from_paths([ov], Path::new(""), &home).is_empty());
}

#[test]
fn s6_newline_external_names_escape_to_single_line_and_reject_bad_confined_paths() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("escaped.tar.gz");
    write_tar_gz(
        &archive_path,
        &[(
            "external/.ssh/a\n  - forged",
            tar::EntryType::Regular,
            b"bad",
        )],
    );

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(
        report.skipped_external,
        vec!["external/.ssh/a\\n  - forged"]
    );
    assert!(report
        .skipped_external
        .iter()
        .all(|line| !line.contains('\n') && !line.contains('\r')));

    assert!(ensure_confined_dir(&hermes, Path::new("../bad")).is_err());
    let missing_root = tmp.path().canonicalize().unwrap().join("missing");
    let missing_err =
        ensure_confined_dir(&missing_root, Path::new("sub")).expect_err("missing root fails");
    assert!(matches!(
        confined_fs_error_to_agent(missing_err),
        hermes_core::AgentError::Io(ref msg) if msg.starts_with("Create dir error: ")
    ));
    let default_meta = RestoredFileMeta::default();
    assert!(write_confined_file(&hermes, Path::new(""), &mut &b"x"[..], default_meta).is_err());
    assert!(resolve_confined_target_io(Path::new("/"), Path::new(""))
        .unwrap()
        .is_none());
}

#[test]
fn s7_hardlinked_target_is_replaced_without_modifying_outside_file_and_cleans_failed_temp() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (ov, outside) = (home.join(".openviking"), tmp.path().join("outside"));
    for dir in [&hermes, &ov, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let outside_file = outside.join("precious.json");
    std::fs::write(&outside_file, b"untouched-outside").unwrap();
    std::fs::hard_link(&outside_file, ov.join("auth.json")).unwrap();

    let archive_path = tmp.path().join("hardlink.tar.gz");
    write_tar_gz(
        &archive_path,
        &[(
            "external/.openviking/auth.json",
            tar::EntryType::Regular,
            b"restored",
        )],
    );
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [ov.clone()]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert_eq!(
        std::fs::read_to_string(ov.join("auth.json")).unwrap(),
        "restored"
    );
    assert_eq!(
        std::fs::read_to_string(&outside_file).unwrap(),
        "untouched-outside"
    );

    let hermes_canon = hermes.canonicalize().unwrap();
    let err = write_confined_file(
        &hermes_canon,
        Path::new("aborted.txt"),
        &mut FailingReader,
        RestoredFileMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(
        confined_fs_error_to_agent(err),
        hermes_core::AgentError::Io(ref msg) if msg.starts_with("Extract error: ")
    ));
    let leftover: Vec<_> = std::fs::read_dir(&hermes)
        .unwrap()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.contains(".hermes-restore-") || name.contains(".hermes-stage-")
        })
        .collect();
    assert!(leftover.is_empty(), "temp file leaked: {leftover:?}");
}

#[test]
fn s8_non_secret_executable_restores_mode_and_mtime_while_secret_stays_private() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let mtime = 1_700_000_000_u64;
    let archive_path = tmp.path().join("meta.tar.gz");
    write_tar_gz_with_meta(
        &archive_path,
        &[
            (
                "hermes/bin/helper.sh",
                0o700,
                mtime,
                b"#!/bin/sh\necho ok\n",
            ),
            ("external/.openviking/auth.json", 0o700, mtime, b"{\"k\":1}"),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (2, 1));

    let helper_meta = std::fs::metadata(hermes.join("bin/helper.sh")).unwrap();
    assert_eq!(
        helper_meta.modified().unwrap(),
        UNIX_EPOCH + Duration::from_secs(mtime)
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(helper_meta.permissions().mode() & 0o777, 0o700);
        let secret_mode = std::fs::metadata(home.join(".openviking/auth.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(secret_mode, 0o600);
    }
}

#[test]
fn s4_single_file_and_outside_guards_for_declared_backup_entries() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let single = home.join(".honcho.json");
    let out_file = outside.join("out.txt");
    std::fs::write(&single, b"{}").unwrap();
    std::fs::write(&out_file, b"out").unwrap();

    let collected = collect_external_backup_files_from_paths(
        [
            hermes.join("nested"),
            home.join(".missing-root"),
            single.clone(),
        ],
        &hermes,
        &home,
    );
    assert_eq!(collected.len(), 1);
    assert_eq!(collected[0].1, PathBuf::from("external/.honcho.json"));

    let home_res = home.canonicalize().unwrap();
    let hermes_res = hermes.canonicalize().unwrap();
    let mut seen = HashSet::new();
    assert!(resolve_declared_external_backup_entry(
        &out_file,
        &home_res.join(".honcho.json"),
        Path::new(".honcho.json"),
        &home_res,
        &hermes_res,
        &mut seen,
    )
    .is_none());
}

#[cfg(windows)]
#[test]
fn s5_s9_windows_case_insensitive_dedup_and_distinct_128bit_ids() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("case.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            ("external/.openviking/data", tar::EntryType::Regular, b"v1"),
            ("external/.openviking/DATA", tar::EntryType::Regular, b"v2"),
            ("external/.openviking/other", tar::EntryType::Regular, b"v3"),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (2, 2));
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/data")).unwrap(),
        "v2"
    );
    assert_eq!(
        std::fs::read_to_string(home.join(".openviking/other")).unwrap(),
        "v3"
    );
}

#[cfg(windows)]
#[test]
fn s1_windows_post_resolution_junction_parent_swap_fails_closed() {
    use hermes_core::subprocess::CommandNoWindowExt;

    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let hermes = home.join(".hermes");
    let ov = home.join(".openviking");
    let sub = ov.join("sub");
    let outside = tmp.path().join("outside");
    for dir in [&hermes, &sub, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [ov]);
    let plan = roots
        .resolve_plan(Path::new(".openviking/sub/auth.json"), false)
        .unwrap()
        .expect("resolved before junction swap");

    std::fs::remove_dir(&sub).unwrap();
    let mut cmd = std::process::Command::new("cmd");
    cmd.suppress_windows_console().args([
        "/C",
        "mklink",
        "/J",
        &sub.to_string_lossy(),
        &outside.to_string_lossy(),
    ]);
    let status = cmd.status().expect("create NTFS junction");
    assert!(status.success(), "mklink /J failed");

    let err = write_confined_file(
        &plan.root,
        &plan.confined_rel,
        &mut &b"secret"[..],
        RestoredFileMeta::default(),
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::SymlinkRefused));
    assert!(!outside.join("auth.json").exists());
}

#[cfg(unix)]
#[test]
fn s1_s10_post_resolution_parent_and_root_ancestor_symlink_swaps_fail_closed() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (home, hermes) = (base.join("home"), base.join("home/.hermes"));
    let (ov, sub, outside) = (
        home.join(".openviking"),
        home.join(".openviking/sub"),
        base.join("outside"),
    );
    for dir in [&hermes, &sub, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, [ov]);
    let plan = roots
        .resolve_plan(Path::new(".openviking/sub/auth.json"), false)
        .unwrap()
        .expect("resolved before swap");
    let secret_meta = RestoredFileMeta {
        restrict_secret: true,
        ..RestoredFileMeta::default()
    };

    std::fs::remove_dir(&sub).unwrap();
    symlink(&outside, &sub).unwrap();
    let err = write_confined_file(
        &plan.root,
        &plan.confined_rel,
        &mut &b"secret"[..],
        secret_meta,
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::SymlinkRefused));
    assert!(confined_fs_error_to_agent(err)
        .to_string()
        .contains("refused symlink"));
    assert!(!outside.join("auth.json").exists());

    let dir_err = ensure_confined_dir(&plan.root, Path::new(".openviking/sub/nested")).unwrap_err();
    assert!(matches!(dir_err, ConfinedFsError::SymlinkRefused));

    let root_link = base.join("root_link");
    symlink(&outside, &root_link).unwrap();
    let ancestor_err =
        ensure_confined_dir(&root_link.join("nested"), Path::new("sub")).unwrap_err();
    assert!(matches!(ancestor_err, ConfinedFsError::SymlinkRefused));
}

#[cfg(unix)]
#[test]
fn s1_s10_leaf_symlink_long_name_and_default_mode_on_unix() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let tmp = tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let (home, hermes) = (base.join("home"), base.join("home/.hermes"));
    let (ov, outside) = (home.join(".openviking"), base.join("outside"));
    for dir in [&hermes, &ov, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let secret_meta = RestoredFileMeta {
        restrict_secret: true,
        ..RestoredFileMeta::default()
    };
    symlink(outside.join("escaped.json"), ov.join("swapped.json")).unwrap();
    let leaf_err = write_confined_file(
        &home,
        Path::new(".openviking/swapped.json"),
        &mut &b"x"[..],
        secret_meta,
    )
    .unwrap_err();
    assert!(matches!(leaf_err, ConfinedFsError::SymlinkRefused));
    assert!(!outside.join("escaped.json").exists());

    let long_name = "a".repeat(300);
    assert!(
        write_confined_file(&home, Path::new(&long_name), &mut &b"x"[..], secret_meta).is_err()
    );

    let plain = ov.join("plain.txt");
    write_confined_file(
        &home,
        Path::new(".openviking/plain.txt"),
        &mut &b"ok"[..],
        RestoredFileMeta::default(),
    )
    .unwrap();
    assert_eq!(
        std::fs::metadata(&plain).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[cfg(unix)]
#[test]
fn s2_directory_member_at_in_root_symlink_is_refused_while_valid_ancestor_link_works() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let (real_ov, sibling) = (
        home.join("real-openviking"),
        home.join("real-openviking/real_sub"),
    );
    for dir in [&hermes, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
    }
    symlink(&real_ov, home.join(".openviking")).unwrap();
    symlink(&sibling, real_ov.join("link_sub")).unwrap();

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    assert!(roots
        .resolve(Path::new(".openviking/link_sub"), true)
        .is_none());
    assert!(roots
        .resolve(Path::new(".openviking/new_dir"), true)
        .is_some());

    let archive_path = tmp.path().join("dir_link.tar.gz");
    write_tar_gz(
        &archive_path,
        &[
            (
                "external/.openviking/link_sub",
                tar::EntryType::Directory,
                b"",
            ),
            (
                "external/.openviking/new_dir",
                tar::EntryType::Directory,
                b"",
            ),
        ],
    );
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 0);
    assert!(real_ov.join("new_dir").is_dir());
}

#[cfg(unix)]
#[test]
fn s4_linked_provider_root_backup_restores_into_clean_home_without_widening_allowlist() {
    use std::os::unix::fs::symlink;

    let tmp = tempdir().unwrap();
    let (src_home, src_hermes) = (tmp.path().join("src"), tmp.path().join("src/.hermes"));
    let (real_ov, outside) = (src_home.join("real-openviking"), tmp.path().join("outside"));
    for dir in [&src_hermes, &real_ov, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(real_ov.join("auth.json"), b"{\"ok\":true}").unwrap();
    std::fs::write(outside.join("secret.txt"), b"nope").unwrap();
    symlink(&real_ov, src_home.join(".openviking")).unwrap();
    symlink(&outside, src_home.join(".escape-out")).unwrap();

    let collected = collect_external_backup_files_from_paths(
        [
            src_home.join(".escape-out"),
            src_home.join(".openviking"),
            real_ov.clone(),
        ],
        &src_hermes,
        &src_home,
    );
    assert_eq!(collected.len(), 1);
    assert_eq!(
        collected[0].1,
        PathBuf::from("external/.openviking/auth.json")
    );

    let archive_path = tmp.path().join("roundtrip.tar.gz");
    let body = std::fs::read(&collected[0].0).unwrap();
    write_tar_gz(
        &archive_path,
        &[(&collected[0].1, tar::EntryType::Regular, &body)],
    );

    let (clean_home, clean_hermes) = (tmp.path().join("clean"), tmp.path().join("clean/.hermes"));
    std::fs::create_dir_all(&clean_hermes).unwrap();
    let clean_roots = ExternalRestoreRoots::from_declared_paths(
        &clean_home,
        &clean_hermes,
        [clean_home.join(".openviking")],
    );
    let mut archive = open_tar_gz(&archive_path);
    let report =
        restore_backup_archive_with_roots(&mut archive, &clean_hermes, &clean_roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (1, 1));
    assert!(report.skipped_external.is_empty());
    assert_eq!(
        std::fs::read_to_string(clean_home.join(".openviking/auth.json")).unwrap(),
        "{\"ok\":true}"
    );
}

#[cfg(unix)]
#[test]
fn s6_non_utf8_and_newline_skipped_external_names_stay_distinct_and_single_line() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("nonutf8.tar.gz");
    let name_fe = Path::new(OsStr::from_bytes(b"external/.ssh/key_\xfe"));
    let name_ff = Path::new(OsStr::from_bytes(b"external/.ssh/key_\xff"));
    let name_nl = Path::new("external/.ssh/a\n  - forged");
    write_tar_gz(
        &archive_path,
        &[
            (name_fe, tar::EntryType::Regular, b"1"),
            (name_ff, tar::EntryType::Regular, b"2"),
            (name_nl, tar::EntryType::Regular, b"3"),
        ],
    );

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    let unique: HashSet<&str> = report.skipped_external.iter().map(String::as_str).collect();
    assert_eq!(
        report.skipped_external.len(),
        3,
        "{:?}",
        report.skipped_external
    );
    assert_eq!(unique.len(), 3);
    assert!(report
        .skipped_external
        .iter()
        .all(|entry| !entry.contains('\n') && !entry.contains('\r')));
}
