#[cfg(windows)]
#[test]
fn s12_windows_replacement_preserves_narrower_existing_acl() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let ov = home.join(".openviking");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&ov).unwrap();
    let target = ov.join("auth.json");
    std::fs::write(&target, b"old-secret").unwrap();

    let (owner_sid, parent_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&ov);
    let narrow_sddl = format!("D:P(A;;FA;;;{owner_sid})");
    win_acl_helpers::apply_sddl_dacl(&target, &narrow_sddl, true);
    let (_, before_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_ne!(before_dacl, parent_dacl);
    assert!(
        before_dacl.starts_with("D:P"),
        "expected protected DACL, got {before_dacl}"
    );
    assert!(
        !before_dacl.contains(";ID;"),
        "expected no inherited ACEs, got {before_dacl}"
    );

    win_acl_helpers::replace_ov_auth_file(tmp.path(), &home, &hermes, b"new-secret");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new-secret");
    let (_, after_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_eq!(after_dacl, before_dacl);
}

#[cfg(windows)]
#[test]
fn s12_windows_replacement_preserves_unprotected_explicit_restrictive_acl() {
    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    let ov = home.join(".openviking");
    std::fs::create_dir_all(&hermes).unwrap();
    std::fs::create_dir_all(&ov).unwrap();
    let target = ov.join("auth.json");
    std::fs::write(&target, b"old-unprotected").unwrap();

    let (_, parent_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&ov);
    win_acl_helpers::apply_sddl_dacl(&target, "D:(D;;FR;;;BG)", false);
    let (_, before_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_ne!(before_dacl, parent_dacl);
    assert!(
        !before_dacl.starts_with("D:P"),
        "expected unprotected DACL, got {before_dacl}"
    );
    assert!(
        before_dacl.contains(";ID;"),
        "expected inherited ACEs, got {before_dacl}"
    );
    assert!(
        before_dacl.contains("(D;;FR;;;BG)"),
        "expected explicit deny ACE, got {before_dacl}"
    );

    win_acl_helpers::replace_ov_auth_file(tmp.path(), &home, &hermes, b"new-unprotected");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "new-unprotected");
    let (_, after_dacl) = win_acl_helpers::read_dacl_and_owner_sddl(&target);
    assert_eq!(after_dacl, before_dacl);
}
