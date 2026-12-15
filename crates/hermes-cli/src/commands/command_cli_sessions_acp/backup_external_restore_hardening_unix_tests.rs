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
