use super::super::ConfinedFsError;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW,
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AclSizeInformation, AddAce, GetAce, GetAclInformation, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, InitializeAcl, IsValidAcl, ACE_HEADER, ACL, ACL_REVISION,
    ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, INHERITED_ACE,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    UNPROTECTED_DACL_SECURITY_INFORMATION,
};

pub(super) struct OwnedSecurityDescriptor {
    pub(super) sd: PSECURITY_DESCRIPTOR,
    dacl: *mut ACL,
    dacl_present: bool,
    dacl_protected: bool,
}

impl Drop for OwnedSecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: Win32 allocated this descriptor. LocalFree also accepts a null handle.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            LocalFree(self.sd as HLOCAL);
        }
    }
}

// BOOL APIs leave their error in the calling thread. Get/SetSecurityInfo
// return the error code directly, even if the thread's last error is stale.
fn check_win32(success: bool) -> Result<(), ConfinedFsError> {
    if !success {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    Ok(())
}

fn check_security_status(status: u32) -> Result<(), ConfinedFsError> {
    if status != 0 {
        return Err(ConfinedFsError::Extract(io::Error::from_raw_os_error(
            status as i32,
        )));
    }
    Ok(())
}

fn owned_sd_from_raw(sd: PSECURITY_DESCRIPTOR) -> Result<OwnedSecurityDescriptor, ConfinedFsError> {
    let mut owned = OwnedSecurityDescriptor {
        sd,
        dacl: std::ptr::null_mut(),
        dacl_present: false,
        dacl_protected: false,
    };
    let (mut control, mut revision) = (0u16, 0u32);
    // SAFETY: `owned.sd` is a valid security descriptor allocated by Win32.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { GetSecurityDescriptorControl(owned.sd, &mut control, &mut revision) };
    check_win32(ok != 0)?;
    let (mut present, mut defaulted, mut queried_dacl) = (0i32, 0i32, std::ptr::null_mut::<ACL>());
    // SAFETY: `owned.sd` is a valid security descriptor allocated by Win32.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetSecurityDescriptorDacl(owned.sd, &mut present, &mut queried_dacl, &mut defaulted)
    };
    check_win32(ok != 0)?;
    owned.dacl_present = present != 0;
    owned.dacl = if owned.dacl_present {
        queried_dacl
    } else {
        std::ptr::null_mut()
    };
    owned.dacl_protected = (control & SE_DACL_PROTECTED) != 0;
    Ok(owned)
}

fn descriptor_from_sddl(sddl: &str) -> Result<OwnedSecurityDescriptor, ConfinedFsError> {
    let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `wide` is NUL-terminated UTF-16 SDDL and `sd` is a writable out-pointer.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    check_win32(ok != 0)?;
    owned_sd_from_raw(sd)
}

/// Grants the file's owner, and nobody else, access through a protected DACL.
pub(super) fn restrict_to_owner(file: &File) -> Result<(), ConfinedFsError> {
    apply_preserved_dacl(file, &descriptor_from_sddl("D:P(A;;FA;;;OW)")?)
}

pub(super) fn capture_existing_dacl(
    file: &File,
) -> Result<OwnedSecurityDescriptor, ConfinedFsError> {
    let (mut dacl, mut sd) = (std::ptr::null_mut::<ACL>(), std::ptr::null_mut::<c_void>());
    // SAFETY: `file` was opened with `READ_CONTROL` and out-pointers are valid writable slots.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let err = unsafe {
        GetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    check_security_status(err)?;
    owned_sd_from_raw(sd)
}

pub(super) fn dacl_sddl(sd: PSECURITY_DESCRIPTOR) -> Result<String, ConfinedFsError> {
    let mut ptr = std::ptr::null_mut::<u16>();
    // SAFETY: `sd` is a live security descriptor with a non-null DACL.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            DACL_SECURITY_INFORMATION,
            &mut ptr,
            std::ptr::null_mut(),
        )
    };
    check_win32(ok != 0 && !ptr.is_null())?;
    let mut len = 0usize;
    // SAFETY: `ptr` is a NUL-terminated UTF-16 string allocated with `LocalAlloc`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        let sddl = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        LocalFree(ptr as HLOCAL);
        Ok(sddl)
    }
}

pub(super) fn dacl_aces_portion(sddl: &str) -> &str {
    sddl.find('(').map_or("", |idx| &sddl[idx..])
}

fn strip_inherited_aces(src_dacl: *mut ACL) -> Result<Vec<u32>, ConfinedFsError> {
    // A valid ACL keeps every ACE within `AclSize`, so `GetAce` and `AceSize` stay in bounds.
    // SAFETY: `src_dacl` is non-null; `IsValidAcl` reads only within its stated `AclSize`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    if unsafe { IsValidAcl(src_dacl) } == 0 {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "existing file DACL is malformed",
        )));
    }
    let mut info = ACL_SIZE_INFORMATION {
        AceCount: 0,
        AclBytesInUse: 0,
        AclBytesFree: 0,
    };
    // SAFETY: `src_dacl` is a valid non-null ACL owned by a live security descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetAclInformation(
            src_dacl,
            (&mut info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
            std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
            AclSizeInformation,
        )
    };
    check_win32(ok != 0)?;
    let min_bytes = info.AclBytesInUse.max(std::mem::size_of::<ACL>() as u32);
    let mut words = vec![0u32; (min_bytes as usize).div_ceil(4)];
    let dst_acl = words.as_mut_ptr().cast::<ACL>();
    // SAFETY: `words` is 4-byte aligned and sized to hold up to `src_dacl`'s explicit ACEs.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe { InitializeAcl(dst_acl, (words.len() * 4) as u32, ACL_REVISION) };
    check_win32(ok != 0)?;
    copy_explicit_aces(src_dacl, dst_acl, info.AceCount)?;
    Ok(words)
}

fn copy_explicit_aces(
    src_dacl: *mut ACL,
    dst_acl: *mut ACL,
    count: u32,
) -> Result<(), ConfinedFsError> {
    for idx in 0..count {
        let mut ace_ptr = std::ptr::null_mut::<c_void>();
        // SAFETY: `idx < count` for valid `src_dacl`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let ok = unsafe { GetAce(src_dacl, idx, &mut ace_ptr) };
        check_win32(ok != 0)?;
        let ace = std::ptr::NonNull::new(ace_ptr)
            .ok_or_else(|| ConfinedFsError::Extract(io::Error::last_os_error()))?;
        // SAFETY: `GetAce` succeeded with a non-null pointer to a 4-byte aligned `ACE_HEADER`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let header = unsafe { ace.cast::<ACE_HEADER>().read() };
        if (header.AceFlags & (INHERITED_ACE as u8)) == 0 {
            // SAFETY: `dst_acl` has sufficient capacity for a subset of `src_dacl`'s ACEs.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let added = unsafe {
                AddAce(
                    dst_acl,
                    ACL_REVISION,
                    u32::MAX,
                    ace.as_ptr(),
                    u32::from(header.AceSize),
                )
            };
            check_win32(added != 0)?;
        }
    }
    Ok(())
}

fn verify_dacl_equivalence_descriptors(
    actual: &OwnedSecurityDescriptor,
    preserved: &OwnedSecurityDescriptor,
) -> Result<(), ConfinedFsError> {
    if actual.dacl_protected != preserved.dacl_protected
        || actual.dacl_present != preserved.dacl_present
        || actual.dacl.is_null() != preserved.dacl.is_null()
    {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "replacement file DACL presence or protection did not match existing file",
        )));
    }
    if !preserved.dacl_present || preserved.dacl.is_null() {
        return Ok(());
    }
    let expected_sddl = dacl_sddl(preserved.sd)?;
    let actual_sddl = dacl_sddl(actual.sd)?;
    if dacl_aces_portion(&actual_sddl) != dacl_aces_portion(&expected_sddl) {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "replacement file DACL did not match existing file",
        )));
    }
    Ok(())
}

pub(super) fn apply_preserved_dacl(
    file: &File,
    preserved: &OwnedSecurityDescriptor,
) -> Result<(), ConfinedFsError> {
    let mut explicit_buf = None;
    let (flags, dacl_ptr) = if preserved.dacl_protected {
        (
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            preserved.dacl,
        )
    } else if !preserved.dacl_present || preserved.dacl.is_null() {
        (
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
        )
    } else {
        let buf = explicit_buf.insert(strip_inherited_aces(preserved.dacl)?);
        (
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            buf.as_mut_ptr().cast::<ACL>(),
        )
    };
    // SAFETY: `file` has `READ_CONTROL | WRITE_DAC` and `dacl_ptr` lives in `preserved` or `explicit_buf`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let err = unsafe {
        SetSecurityInfo(
            file.as_raw_handle() as _,
            SE_FILE_OBJECT,
            flags,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl_ptr,
            std::ptr::null_mut(),
        )
    };
    check_security_status(err)?;
    let actual = capture_existing_dacl(file)?;
    verify_dacl_equivalence_descriptors(&actual, preserved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;

    fn capture_null_dacl_file(path: &std::path::Path) -> OwnedSecurityDescriptor {
        const READ_CONTROL: u32 = 0x0002_0000;
        const WRITE_DAC: u32 = 0x0004_0000;
        std::fs::write(path, b"null-dacl").unwrap();
        let file = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .open(path)
            .unwrap();
        // SAFETY: `file` has `READ_CONTROL | WRITE_DAC`; NULL DACL + PROTECTED sets a NULL DACL.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let err = unsafe {
            SetSecurityInfo(
                file.as_raw_handle() as _,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(err, 0);
        capture_existing_dacl(&file).unwrap()
    }

    #[test]
    fn security_status_preserves_the_returned_os_error() {
        assert!(check_security_status(0).is_ok());
        assert!(matches!(
            check_security_status(5),
            Err(ConfinedFsError::Extract(err)) if err.raw_os_error() == Some(5)
        ));
    }

    #[test]
    fn a_dacl_whose_last_ace_overruns_its_size_is_refused() {
        // `AclSize` 20 holds an inherited 8-byte ACE at 8, but the explicit ACE at 16 claims
        // 8 bytes, 4 past the ACL. The buffer is longer, so a read past `AclSize` stays in it.
        let mut words = [0u32; 8];
        words[0] = u32::from_le_bytes([ACL_REVISION as u8, 0, 20, 0]);
        words[1] = u32::from_le_bytes([2, 0, 0, 0]);
        words[2] = u32::from_le_bytes([0, INHERITED_ACE as u8, 8, 0]);
        words[4] = u32::from_le_bytes([0, 0, 8, 0]);
        let err = strip_inherited_aces(words.as_mut_ptr().cast::<ACL>()).unwrap_err();
        assert!(
            matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("malformed")),
            "{err:?}"
        );
    }

    #[test]
    fn s18_null_dacl_matches_null_and_rejects_empty_dacl() {
        let tmp = tempfile::tempdir().unwrap();
        let null_a = capture_null_dacl_file(&tmp.path().join("null-a.txt"));
        let null_b = capture_null_dacl_file(&tmp.path().join("null-b.txt"));
        let empty = descriptor_from_sddl("D:P").unwrap();

        assert!(null_a.dacl_present && null_a.dacl.is_null() && null_a.dacl_protected);
        assert!(empty.dacl_present && !empty.dacl.is_null() && empty.dacl_protected);
        assert!(verify_dacl_equivalence_descriptors(&null_a, &null_b).is_ok());
        assert!(verify_dacl_equivalence_descriptors(&empty, &empty).is_ok());
        assert!(matches!(
            verify_dacl_equivalence_descriptors(&null_a, &empty),
            Err(ConfinedFsError::Extract(_))
        ));
        assert!(matches!(
            verify_dacl_equivalence_descriptors(&empty, &null_a),
            Err(ConfinedFsError::Extract(_))
        ));
    }

    #[test]
    fn differing_aces_and_an_unreproducible_absent_dacl_fail_closed() {
        let full = descriptor_from_sddl("D:P(A;;FA;;;WD)").unwrap();
        let read = descriptor_from_sddl("D:P(A;;FR;;;WD)").unwrap();
        assert!(matches!(
            descriptor_from_sddl("D:(bad"),
            Err(ConfinedFsError::Extract(_))
        ));
        assert!(matches!(
            verify_dacl_equivalence_descriptors(&full, &read),
            Err(ConfinedFsError::Extract(_))
        ));

        // NTFS always reports a DACL, so a descriptor without one cannot be matched.
        let absent = descriptor_from_sddl("O:BA").unwrap();
        assert!(!absent.dacl_present && absent.dacl.is_null() && !absent.dacl_protected);
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("absent.txt");
        std::fs::write(&path, b"absent").unwrap();
        // READ_CONTROL | WRITE_DAC
        let file = std::fs::OpenOptions::new()
            .access_mode(0x0002_0000 | 0x0004_0000)
            .open(&path)
            .unwrap();
        assert!(matches!(
            apply_preserved_dacl(&file, &absent),
            Err(ConfinedFsError::Extract(_))
        ));
    }
}
