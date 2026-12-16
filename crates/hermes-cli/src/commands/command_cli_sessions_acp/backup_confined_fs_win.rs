use super::{checked_mtime, ConfinedFsError, RestoredFileId, RestoredFileMeta, WrittenFileOutcome};
#[path = "backup_confined_fs_win_acl.rs"]
mod acl;
use acl::{
    apply_preserved_dacl, capture_existing_dacl, restrict_to_owner, OwnedSecurityDescriptor,
};
use std::ffi::{c_void, OsStr};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use windows_sys::Win32::Storage::FileSystem::{
    FileDispositionInfo, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx,
    SetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_NORMAL,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_RENAME_INFO, FILE_RENAME_INFO_0,
};

static TEMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

const FILE_READ_ATTRIBUTES: u32 = 0x0000_0080;
const FILE_WRITE_DATA: u32 = 0x0000_0002;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
const DELETE_ACCESS: u32 = 0x0001_0000;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_SHARE_ALL: u32 = 0x0000_0007;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const OBJ_CASE_INSENSITIVE: u32 = 0x0000_0040;
const FILE_DIRECTORY_FILE: u32 = 0x0000_0001;
const FILE_NON_DIRECTORY_FILE: u32 = 0x0000_0040;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x0000_0020;
const FILE_OPEN_REPARSE_POINT_NT: u32 = 0x0020_0000;
const FILE_RENAME_INFORMATION_CLASS: u32 = 10;
const STATUS_OBJECT_NAME_NOT_FOUND: i32 = 0xC000_0034_u32 as i32;

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: *mut c_void,
    object_name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut c_void,
    security_quality_of_service: *mut c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: i32,
    information: usize,
}

struct NtOpenSpec {
    desired_access: u32,
    disposition: u32,
    options: u32,
    share_access: u32,
}

struct ExistingLeaf {
    id: RestoredFileId,
    security: OwnedSecurityDescriptor,
}

fn reject_reparse_point(meta: &Metadata) -> Result<(), ConfinedFsError> {
    if meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err(ConfinedFsError::SymlinkRefused);
    }
    Ok(())
}

fn nt_create_relative(parent: &File, name: &OsStr, spec: NtOpenSpec) -> Result<File, i32> {
    let create_fn = nt_create_file_fn().ok_or(-1)?;
    let utf16: Vec<u16> = name.encode_wide().collect();
    let byte_len = u16::try_from(utf16.len().saturating_mul(2)).map_err(|_| -1)?;
    let ustr = UnicodeString {
        length: byte_len,
        maximum_length: byte_len,
        buffer: utf16.as_ptr(),
    };
    let oa = ObjectAttributes {
        length: std::mem::size_of::<ObjectAttributes>() as u32,
        root_directory: parent.as_raw_handle(),
        object_name: &ustr,
        attributes: OBJ_CASE_INSENSITIVE,
        security_descriptor: std::ptr::null_mut(),
        security_quality_of_service: std::ptr::null_mut(),
    };
    let (mut iosb, mut handle) = (
        IoStatusBlock {
            status: 0,
            information: 0,
        },
        std::ptr::null_mut(),
    );
    // SAFETY: the stack structs remain live for `NtCreateFile`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        create_fn(
            &mut handle,
            spec.desired_access,
            &oa,
            &mut iosb,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            spec.share_access,
            spec.disposition,
            spec.options,
            std::ptr::null_mut(),
            0,
        )
    };
    if status < 0 || handle.is_null() {
        return Err(status);
    }
    // SAFETY: `NtCreateFile` returned success with a newly opened kernel handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(unsafe { File::from_raw_handle(handle as RawHandle) })
}

fn open_volume_root(root: &Path) -> Result<File, ConfinedFsError> {
    let mut base = PathBuf::new();
    for component in root.components() {
        match component {
            Component::Prefix(prefix) => base.push(prefix.as_os_str()),
            Component::RootDir => {
                base.push(component.as_os_str());
                break;
            }
            _ => break,
        }
    }
    if base.as_os_str().is_empty() {
        return Err(ConfinedFsError::CreateDir(io::Error::new(
            ErrorKind::InvalidInput,
            "confined root must be absolute",
        )));
    }
    OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&base)
        .map_err(ConfinedFsError::CreateDir)
}

fn nt_step_dir(parent: &File, name: &OsStr, create: bool) -> Result<File, ConfinedFsError> {
    let spec = NtOpenSpec {
        desired_access: FILE_READ_ATTRIBUTES | SYNCHRONIZE,
        disposition: if create { FILE_OPEN_IF } else { FILE_OPEN },
        options: FILE_DIRECTORY_FILE | FILE_OPEN_REPARSE_POINT_NT | FILE_SYNCHRONOUS_IO_NONALERT,
        share_access: FILE_SHARE_ALL,
    };
    let dir = nt_create_relative(parent, name, spec).map_err(|status| {
        ConfinedFsError::CreateDir(io::Error::other(format!(
            "cannot open directory (NTSTATUS 0x{:08x})",
            status as u32
        )))
    })?;
    require_directory(&dir)?;
    Ok(dir)
}

fn require_directory(dir: &File) -> Result<(), ConfinedFsError> {
    let meta = dir.metadata().map_err(ConfinedFsError::CreateDir)?;
    reject_reparse_point(&meta)?;
    if !meta.is_dir() {
        return Err(ConfinedFsError::CreateDir(io::Error::new(
            ErrorKind::AlreadyExists,
            "path component is not a directory",
        )));
    }
    Ok(())
}

fn open_root_dir(root: &Path) -> Result<File, ConfinedFsError> {
    let mut current = open_volume_root(root)?;
    for component in root.components() {
        if let Component::Normal(part) = component {
            current = nt_step_dir(&current, part, false)?;
        }
    }
    Ok(current)
}

pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<File, ConfinedFsError> {
    let mut current = open_root_dir(root)?;
    // The facade admits only normal components.
    for part in rel.iter() {
        current = nt_step_dir(&current, part, true)?;
    }
    Ok(current)
}

fn file_identity_from_handle(file: &File) -> Result<RestoredFileId, ConfinedFsError> {
    let mut id_info = std::mem::MaybeUninit::<FILE_ID_INFO>::zeroed();
    // SAFETY: `file` is a valid open handle and `id_info` is writable `FILE_ID_INFO` storage.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle() as _,
            FileIdInfo,
            id_info.as_mut_ptr().cast::<c_void>(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if ok != 0 {
        // SAFETY: `GetFileInformationByHandleEx(FileIdInfo)` succeeded and initialized `id_info`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let info = unsafe { id_info.assume_init() };
        return Ok(RestoredFileId {
            volume: info.VolumeSerialNumber,
            file_id: u128::from_le_bytes(info.FileId.Identifier),
        });
    }
    file_index_from_handle(file)
}

/// Fallback for filesystems without `FileIdInfo`.
fn file_index_from_handle(file: &File) -> Result<RestoredFileId, ConfinedFsError> {
    let mut fallback = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: `file` is a valid open handle and `fallback` is writable storage.
    let ok = unsafe {
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        GetFileInformationByHandle(file.as_raw_handle() as _, fallback.as_mut_ptr())
    };
    if ok == 0 {
        return Err(ConfinedFsError::Extract(io::Error::last_os_error()));
    }
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `fallback`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let info = unsafe { fallback.assume_init() };
    Ok(RestoredFileId {
        volume: u64::from(info.dwVolumeSerialNumber),
        file_id: (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow),
    })
}

fn inspect_existing_leaf(
    parent: &File,
    leaf: &OsStr,
) -> Result<Option<ExistingLeaf>, ConfinedFsError> {
    let spec = NtOpenSpec {
        desired_access: FILE_READ_ATTRIBUTES | READ_CONTROL | SYNCHRONIZE,
        disposition: FILE_OPEN,
        options: FILE_OPEN_REPARSE_POINT_NT | FILE_SYNCHRONOUS_IO_NONALERT,
        share_access: FILE_SHARE_ALL,
    };
    let existing = match nt_create_relative(parent, leaf, spec) {
        Ok(file) => file,
        Err(STATUS_OBJECT_NAME_NOT_FOUND) => return Ok(None),
        Err(status) => {
            return Err(ConfinedFsError::Extract(io::Error::other(format!(
                "inspect existing leaf failed (NTSTATUS 0x{:08x})",
                status as u32
            ))));
        }
    };
    let meta = existing.metadata().map_err(ConfinedFsError::Extract)?;
    reject_reparse_point(&meta)?;
    if !meta.is_file() {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "backup target is not a regular file",
        )));
    }
    let id = file_identity_from_handle(&existing)?;
    let security = capture_existing_dacl(&existing)?;
    Ok(Some(ExistingLeaf { id, security }))
}

fn mark_delete_on_close(file: &File) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: `file` was opened with `DELETE` access and `info` is valid `FILE_DISPOSITION_INFO`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let _ = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle() as _,
            FileDispositionInfo,
            (&info as *const FILE_DISPOSITION_INFO).cast::<c_void>(),
            std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
}

/// Without `replace`, a leaf that appeared after inspection makes the rename fail.
fn rename_handle_in_same_dir(
    parent_dir: &File,
    file: &File,
    leaf: &OsStr,
    replace: bool,
) -> Result<(), ConfinedFsError> {
    let wide: Vec<u16> = leaf.encode_wide().collect();
    let name_bytes = u32::try_from(wide.len().saturating_mul(2))
        .map_err(|_| ConfinedFsError::Extract(io::Error::other("backup file name too long")))?;
    let header_bytes = std::mem::offset_of!(FILE_RENAME_INFO, FileName);
    let total_bytes = header_bytes + wide.len() * 2 + 2;
    let mut storage = vec![0u64; total_bytes.div_ceil(8)];
    let ptr = storage.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: `storage` is 8-byte aligned and sized for `FILE_RENAME_INFO` plus `wide` + NUL.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        (*ptr).Anonymous = FILE_RENAME_INFO_0 {
            ReplaceIfExists: replace,
        };
        (*ptr).RootDirectory = parent_dir.as_raw_handle() as _;
        (*ptr).FileNameLength = name_bytes;
        let dst = std::ptr::addr_of_mut!((*ptr).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
    }
    let mut iosb = IoStatusBlock {
        status: 0,
        information: 0,
    };
    // SAFETY: `file` has `DELETE`, `parent_dir` is a valid dir handle, and `storage` holds `FILE_RENAME_INFORMATION`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &mut iosb,
            storage.as_ptr().cast::<c_void>(),
            total_bytes as u32,
            FILE_RENAME_INFORMATION_CLASS,
        )
    };
    if status < 0 {
        return Err(ConfinedFsError::Extract(io::Error::other(format!(
            "rename temp file failed (NTSTATUS 0x{:08x})",
            status as u32
        ))));
    }
    Ok(())
}

/// Creates the temp file unshared, so no other handle can read or write its data before
/// publication, whatever its DACL.
fn create_sibling_temp_file(parent: &File) -> Result<File, ConfinedFsError> {
    let seq = TEMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!(".hermes-restore-{}-{seq}.tmp", std::process::id());
    let spec = NtOpenSpec {
        desired_access: FILE_WRITE_DATA
            | FILE_WRITE_ATTRIBUTES
            | FILE_READ_ATTRIBUTES
            | DELETE_ACCESS
            | READ_CONTROL
            | WRITE_DAC
            | SYNCHRONIZE,
        disposition: FILE_CREATE,
        options: FILE_NON_DIRECTORY_FILE
            | FILE_OPEN_REPARSE_POINT_NT
            | FILE_SYNCHRONOUS_IO_NONALERT,
        share_access: 0,
    };
    nt_create_relative(parent, OsStr::new(&name), spec).map_err(|status| {
        ConfinedFsError::Extract(io::Error::other(format!(
            "create temp file failed (NTSTATUS 0x{:08x})",
            status as u32
        )))
    })
}

/// Restricts the temp file to its owner before any restored byte is written, then gives it
/// the destination's DACL (or the one the directory gave it) just before publication.
fn stage_and_publish(
    parent_dir: &File,
    tmp: &mut File,
    leaf: &OsStr,
    existing: Option<&ExistingLeaf>,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<RestoredFileId, ConfinedFsError> {
    let inherited;
    let final_dacl = match existing {
        Some(entry) => &entry.security,
        None => {
            inherited = capture_existing_dacl(tmp)?;
            &inherited
        }
    };
    restrict_to_owner(tmp)?;
    io::copy(reader, tmp).map_err(ConfinedFsError::Extract)?;
    if let Some(secs) = meta.mtime {
        tmp.set_modified(checked_mtime(secs)?)
            .map_err(ConfinedFsError::Extract)?;
    }
    let current_id = file_identity_from_handle(tmp)?;
    apply_preserved_dacl(tmp, final_dacl)?;
    if let Some(expected) = existing {
        // Check again after staging. The rename itself cannot compare file IDs.
        if inspect_existing_leaf(parent_dir, leaf)?.is_none_or(|current| current.id != expected.id)
        {
            return Err(ConfinedFsError::Extract(io::Error::other(
                "backup target identity changed before publish",
            )));
        }
    }
    rename_handle_in_same_dir(parent_dir, tmp, leaf, existing.is_some())?;
    Ok(current_id)
}

pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    let parent_rel = rel.parent().unwrap_or(Path::new(""));
    let leaf = rel
        .file_name()
        .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
    let parent_dir = ensure_confined_dir(root, parent_rel)?;
    let existing = inspect_existing_leaf(&parent_dir, leaf)?;
    let mut tmp = create_sibling_temp_file(&parent_dir)?;
    match stage_and_publish(&parent_dir, &mut tmp, leaf, existing.as_ref(), reader, meta) {
        Ok(current_id) => Ok(WrittenFileOutcome {
            previous_id: existing.map(|entry| entry.id),
            current_id,
        }),
        Err(err) => {
            mark_delete_on_close(&tmp);
            Err(err)
        }
    }
}

// nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
type NtCreateFileFn = unsafe extern "system" fn(
    *mut *mut c_void,
    u32,
    *const ObjectAttributes,
    *mut IoStatusBlock,
    *const i64,
    u32,
    u32,
    u32,
    u32,
    *mut c_void,
    u32,
) -> i32;

fn nt_create_file_fn() -> Option<NtCreateFileFn> {
    static PROC: OnceLock<Option<NtCreateFileFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        // SAFETY: `ntdll.dll` is loaded in every Windows process and exports `NtCreateFile`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let module = unsafe { GetModuleHandleA(c"ntdll.dll".as_ptr().cast::<u8>()) };
        let module = std::ptr::NonNull::new(module)?;
        // SAFETY: `module` is a valid non-null handle to `ntdll.dll`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        let sym = unsafe { GetProcAddress(module.as_ptr(), c"NtCreateFile".as_ptr().cast::<u8>()) };
        // SAFETY: `NtCreateFile` matches the documented 11-parameter NT syscall signature.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        (!sym.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, NtCreateFileFn>(sym) })
    })
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleA(module_name: *const u8) -> *mut c_void;
    fn GetProcAddress(module: *mut c_void, proc_name: *const u8) -> *mut c_void;
}

#[link(name = "ntdll")]
extern "system" {
    fn NtSetInformationFile(
        file_handle: *mut c_void,
        io_status_block: *mut IoStatusBlock,
        file_information: *const c_void,
        length: u32,
        file_information_class: u32,
    ) -> i32;
}

#[cfg(test)]
#[path = "backup_confined_fs_win_tests.rs"]
mod tests;
