use super::confined_fs::{ConfinedFsError, RestoredFileId, RestoredFileMeta};
#[cfg(unix)]
use super::hardening_tests::write_tar_gz_with_meta;
#[cfg(any(unix, windows))]
use super::tests::open_tar_gz;
#[cfg(any(target_os = "linux", windows))]
use super::tests::write_tar_gz;
use super::*;
use std::collections::HashSet;
use tempfile::tempdir;

#[test]
fn s13_i3_mtime_overflow_fails_without_residue_and_128bit_upper_bits_stay_distinct() {
    let tmp = tempdir().unwrap();
    let hermes = tmp.path().join("home/.hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    let hermes_canon = hermes.canonicalize().unwrap();

    let overflow_meta = RestoredFileMeta {
        mtime: Some(u64::MAX),
        ..RestoredFileMeta::default()
    };
    let err = write_confined_file(
        &hermes_canon,
        Path::new("overflow.txt"),
        &mut &b"data"[..],
        overflow_meta,
    )
    .unwrap_err();
    assert!(matches!(err, ConfinedFsError::Extract(_)));
    assert!(!hermes.join("overflow.txt").exists());
    let residue: Vec<_> = std::fs::read_dir(&hermes)
        .unwrap()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.contains(".hermes-restore-") || name.contains(".hermes-stage-")
        })
        .collect();
    assert!(residue.is_empty(), "temp residue leaked: {residue:?}");

    let lower_same_a = RestoredFileId {
        volume: 7,
        file_id: (1_u128 << 64) | 0x0000_0000_0000_002a_u128,
    };
    let lower_same_b = RestoredFileId {
        volume: 7,
        file_id: (2_u128 << 64) | 0x0000_0000_0000_002a_u128,
    };
    assert_ne!(lower_same_a, lower_same_b);
    let ids = HashSet::from([lower_same_a, lower_same_b]);
    assert_eq!(ids.len(), 2);
}

#[cfg(unix)]
struct FailingStageReader;

#[cfg(unix)]
impl std::io::Read for FailingStageReader {
    fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
        Err(std::io::Error::other("simulated archive read failure"))
    }
}

#[cfg(unix)]
fn open_readonly_dir(path: &Path) -> std::os::fd::OwnedFd {
    use rustix::fs::{Mode, OFlags, CWD};
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    rustix::fs::openat(CWD, path, flags, Mode::empty()).unwrap()
}

#[cfg(unix)]
fn assert_rejected_publish_preserves_existing_destination(dir: &Path) {
    use std::ffi::OsStr;
    use std::os::unix::fs::MetadataExt;

    let target = dir.join("target.txt");
    std::fs::write(&target, b"preserved-existing").unwrap();
    let before = std::fs::metadata(&target).unwrap();

    // Simulate interference through a retained handle to the staging directory:
    // pin the staged fd, swap the entry through a second retained dir handle,
    // and assert publication rejects before `renameat` with `target.txt` intact.
    let stage_dir = dir.join("retained-stage");
    std::fs::create_dir_all(&stage_dir).unwrap();
    let (parent_fd, stage_fd, tamper_fd) = (
        open_readonly_dir(dir),
        open_readonly_dir(&stage_dir),
        open_readonly_dir(&stage_dir),
    );
    let staged_path = stage_dir.join("p-staged");
    std::fs::write(&staged_path, b"expected-payload").unwrap();
    let pinned_file = std::fs::File::open(&staged_path).unwrap();
    let staged_meta = pinned_file.metadata().unwrap();
    let expected_id = RestoredFileId {
        volume: staged_meta.dev(),
        file_id: u128::from(staged_meta.ino()),
    };
    rustix::fs::unlinkat(&tamper_fd, "p-staged", rustix::fs::AtFlags::empty()).unwrap();
    std::fs::write(&staged_path, b"rogue").unwrap();

    let mismatch = super::confined_fs::publish_verified_stage_entry(
        &stage_fd,
        OsStr::new("p-staged"),
        &parent_fd,
        OsStr::new("target.txt"),
        &expected_id,
        true,
    );
    drop(pinned_file);
    assert!(matches!(mismatch, Err(ConfinedFsError::Extract(_))));
    let read_err = write_confined_file(
        dir,
        Path::new("target.txt"),
        &mut FailingStageReader,
        RestoredFileMeta::default(),
    );
    assert!(matches!(read_err, Err(ConfinedFsError::Extract(_))));
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "preserved-existing"
    );
    assert_eq!(std::fs::metadata(&target).unwrap().ino(), before.ino());
    std::fs::remove_dir_all(&stage_dir).unwrap();
}

#[cfg(unix)]
fn assert_published_file_matches(dir: &Path, rel: &str, body: &str) {
    use std::os::unix::fs::MetadataExt;
    let outcome = write_confined_file(
        dir,
        Path::new(rel),
        &mut body.as_bytes(),
        RestoredFileMeta::default(),
    )
    .unwrap();
    let path = dir.join(rel);
    let live = std::fs::metadata(&path).unwrap();
    let live_body = std::fs::read_to_string(&path).unwrap();
    assert_eq!(u128::from(live.ino()), outcome.current_id.file_id);
    assert_eq!(live_body, body);
}

#[cfg(unix)]
#[test]
fn s11_unix_staged_publish_rejects_retained_handle_tamper_and_publishes_cleanly() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("stage-test");
    std::fs::create_dir_all(&dir).unwrap();
    assert_rejected_publish_preserves_existing_destination(&dir);
    assert_published_file_matches(&dir, "new-target.txt", "brand-new");
    for idx in 0..10u32 {
        assert_published_file_matches(&dir, "target.txt", &format!("valid-{idx}"));
    }
    assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| !e
        .file_name()
        .to_string_lossy()
        .starts_with(".hermes-stage-")));
}

#[cfg(target_os = "linux")]
fn assert_no_stage_residue(dir: &Path) {
    assert!(std::fs::read_dir(dir).unwrap().flatten().all(|e| !e
        .file_name()
        .to_string_lossy()
        .starts_with(".hermes-stage-")));
}

#[cfg(target_os = "linux")]
#[test]
fn s17_linux_falls_back_without_tmpfile_for_create_and_replace() {
    use super::confined_fs::write_confined_file_with_tmpfile_hooks;
    use rustix::io::Errno;
    use std::os::unix::fs::MetadataExt;

    let tmp = tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("no-tmpfile-test");
    std::fs::create_dir_all(&dir).unwrap();
    let created = write_confined_file_with_tmpfile_hooks(
        &dir,
        Path::new("no-tmpfile.txt"),
        &mut &b"created-via-fallback"[..],
        RestoredFileMeta::default(),
        Some(Errno::OPNOTSUPP),
        None,
    )
    .unwrap();
    assert!(created.previous_id.is_none());
    assert_eq!(
        std::fs::read_to_string(dir.join("no-tmpfile.txt")).unwrap(),
        "created-via-fallback"
    );
    let replaced = write_confined_file_with_tmpfile_hooks(
        &dir,
        Path::new("no-tmpfile.txt"),
        &mut &b"replaced-via-fallback"[..],
        RestoredFileMeta::default(),
        Some(Errno::OPNOTSUPP),
        None,
    )
    .unwrap();
    assert_eq!(replaced.previous_id, Some(created.current_id));
    assert_eq!(
        u128::from(std::fs::metadata(dir.join("no-tmpfile.txt")).unwrap().ino()),
        replaced.current_id.file_id
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("no-tmpfile.txt")).unwrap(),
        "replaced-via-fallback"
    );
    assert_no_stage_residue(&dir);
}

#[cfg(target_os = "linux")]
#[test]
fn s17_linux_handles_procfs_fallback_eexist_and_non_fallback_errors() {
    use super::confined_fs::write_confined_file_with_tmpfile_hooks;
    use rustix::io::Errno;

    let tmp = tempdir().unwrap();
    let dir = tmp
        .path()
        .canonicalize()
        .unwrap()
        .join("proc-fallback-test");
    std::fs::create_dir_all(&dir).unwrap();
    for (rel, body, link_err) in [
        (
            "no-proc.txt",
            &b"proc-create-fallback"[..],
            Some(Errno::NOENT),
        ),
        (
            "no-proc.txt",
            &b"proc-replace-fallback"[..],
            Some(Errno::NOENT),
        ),
    ] {
        write_confined_file_with_tmpfile_hooks(
            &dir,
            Path::new(rel),
            &mut &body[..],
            RestoredFileMeta::default(),
            None,
            link_err,
        )
        .unwrap();
        assert_eq!(std::fs::read(dir.join(rel)).unwrap(), body);
    }
    for (rel, open_err, link_err) in [
        ("eexist-race.txt", None, Some(Errno::EXIST)),
        ("err1.txt", Some(Errno::NOSPC), None),
        ("err2.txt", None, Some(Errno::IO)),
        ("no-proc.txt", None, Some(Errno::IO)),
    ] {
        let err = write_confined_file_with_tmpfile_hooks(
            &dir,
            Path::new(rel),
            &mut &b"fail"[..],
            RestoredFileMeta::default(),
            open_err,
            link_err,
        )
        .unwrap_err();
        assert!(matches!(err, ConfinedFsError::Extract(_)));
    }
    assert!(!dir.join("eexist-race.txt").exists());
    assert_no_stage_residue(&dir);
}

#[cfg(unix)]
#[test]
fn s14_unix_explicit_mode_000_is_preserved_for_non_secret_while_secret_uses_0600() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempdir().unwrap();
    let (home, hermes) = (tmp.path().join("home"), tmp.path().join("home/.hermes"));
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("mode000.tar.gz");
    write_tar_gz_with_meta(
        &archive_path,
        &[
            ("hermes/locked.txt", 0o000, 1_700_000_000, b"locked"),
            (
                "external/.openviking/auth.json",
                0o000,
                1_700_000_000,
                b"{}",
            ),
        ],
    );

    let roots =
        ExternalRestoreRoots::from_declared_paths(&home, &hermes, [home.join(".openviking")]);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!((report.restored, report.restored_external), (2, 1));
    assert_eq!(
        std::fs::metadata(hermes.join("locked.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o000
    );
    assert_eq!(
        std::fs::metadata(home.join(".openviking/auth.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[cfg(target_os = "linux")]
#[test]
fn s15_linux_restores_beneath_search_only_ancestor_directory() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    let tmp = tempdir().unwrap();
    let gate = tmp.path().join("gate");
    let home = gate.join("home");
    let hermes = home.join(".hermes");
    std::fs::create_dir_all(&hermes).unwrap();
    let archive_path = tmp.path().join("search_only.tar.gz");
    write_tar_gz(
        &archive_path,
        &[("hermes/ok.txt", tar::EntryType::Regular, b"traversed")],
    );

    std::fs::set_permissions(&gate, std::fs::Permissions::from_mode(0o111)).unwrap();
    let _restore = RestorePerm(gate);

    let roots = ExternalRestoreRoots::from_declared_paths(&home, &hermes, []);
    let mut archive = open_tar_gz(&archive_path);
    let report = restore_backup_archive_with_roots(&mut archive, &hermes, &roots).unwrap();
    assert_eq!(report.restored, 1);
    assert_eq!(
        std::fs::read_to_string(hermes.join("ok.txt")).unwrap(),
        "traversed"
    );
}

#[cfg(windows)]
mod win_acl_helpers {
    use super::{
        open_tar_gz, restore_backup_archive_with_roots, write_tar_gz, ExternalRestoreRoots,
    };
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        UNPROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;

    fn wide_ptr_to_string_and_free(ptr: *mut u16) -> String {
        assert!(!ptr.is_null());
        let mut len = 0usize;
        // SAFETY: Win32 SDDL/SID helper returned a NUL-terminated UTF-16 buffer allocated with LocalAlloc.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            while *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            LocalFree(ptr as HLOCAL);
            s
        }
    }

    pub(super) fn read_dacl_and_owner_sddl(path: &Path) -> (String, String) {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap();
        let mut owner_sid: PSID = std::ptr::null_mut::<c_void>() as PSID;
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `file` is open and out-pointers are valid writable slots.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let err = unsafe {
            GetSecurityInfo(
                file.as_raw_handle() as _,
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner_sid,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        assert_eq!(err, 0);
        let (mut sid_ptr, mut dacl_ptr) =
            (std::ptr::null_mut::<u16>(), std::ptr::null_mut::<u16>());
        // SAFETY: `owner_sid` and `sd` are valid outputs from `GetSecurityInfo`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        assert_ne!(
            unsafe { ConvertSidToStringSidW(owner_sid, &mut sid_ptr) },
            0
        );
        // SAFETY: `sd` is valid until `LocalFree(sd)` below.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok_dacl = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &mut dacl_ptr,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok_dacl, 0);
        let res = (
            wide_ptr_to_string_and_free(sid_ptr),
            wide_ptr_to_string_and_free(dacl_ptr),
        );
        // SAFETY: `sd` was allocated by `GetSecurityInfo`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        res
    }

    pub(super) fn apply_sddl_dacl(path: &Path, sddl: &str, protected: bool) {
        const READ_CONTROL: u32 = 0x0002_0000;
        const WRITE_DAC: u32 = 0x0004_0000;
        let wide: Vec<u16> = OsStr::new(sddl).encode_wide().chain([0]).collect();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: `wide` is NUL-terminated UTF-16 SDDL.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(ok, 0);
        let (mut present, mut defaulted, mut dacl) = (0i32, 0i32, std::ptr::null_mut::<ACL>());
        // SAFETY: `sd` is a valid security descriptor from `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let got = unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) };
        assert_ne!(got, 0);
        let flags = DACL_SECURITY_INFORMATION
            | if protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .open(path)
            .unwrap();
        // SAFETY: `file` has `READ_CONTROL | WRITE_DAC` and `dacl` lives inside `sd`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let err = unsafe {
            SetSecurityInfo(
                file.as_raw_handle() as _,
                SE_FILE_OBJECT,
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                dacl,
                std::ptr::null_mut(),
            )
        };
        // SAFETY: `sd` must be freed via `LocalFree`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        assert_eq!(err, 0);
    }

    pub(super) fn replace_ov_auth_file(tmp_dir: &Path, home: &Path, hermes: &Path, payload: &[u8]) {
        let ov = home.join(".openviking");
        let archive_path = tmp_dir.join("acl.tar.gz");
        write_tar_gz(
            &archive_path,
            &[(
                "external/.openviking/auth.json",
                tar::EntryType::Regular,
                payload,
            )],
        );
        let roots = ExternalRestoreRoots::from_declared_paths(home, hermes, [ov]);
        let mut archive = open_tar_gz(&archive_path);
        let report = restore_backup_archive_with_roots(&mut archive, hermes, &roots).unwrap();
        assert_eq!((report.restored, report.restored_external), (1, 1));
    }
}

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
