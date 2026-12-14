use super::{validate_single_name, PinnedDirEntry, PinnedEntryKind};
use crate::{file_identity_from_file, FileIdentity};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::mem::offset_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    ERROR_NO_MORE_FILES, HANDLE, OBJ_CASE_INSENSITIVE, STATUS_FILE_IS_A_DIRECTORY,
    STATUS_NOT_A_DIRECTORY, STATUS_OBJECT_NAME_NOT_FOUND, STATUS_OBJECT_PATH_NOT_FOUND,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    FileIdBothDirectoryInfo, FileIdBothDirectoryRestartInfo, GetFileInformationByHandleEx,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
    FILE_WRITE_DATA, SYNCHRONIZE,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

const DIR_ACCESS: u32 = FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

fn is_reparse(meta: &Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

fn ensure_non_reparse_dir(handle: &File) -> io::Result<FileIdentity> {
    let meta = handle.metadata()?;
    if is_reparse(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "target is not a real directory",
        ));
    }
    file_identity_from_file(handle)
        .ok_or_else(|| io::Error::other("pinned directory identity unavailable"))
}

fn ensure_non_reparse_regular_file(file: &File) -> io::Result<()> {
    let meta = file.metadata()?;
    if is_reparse(&meta) || !meta.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned target is not a regular file",
        ));
    }
    Ok(())
}

fn nt_open_result(status: i32, out_handle: HANDLE) -> io::Result<Option<File>> {
    if status == STATUS_OBJECT_NAME_NOT_FOUND || status == STATUS_OBJECT_PATH_NOT_FOUND {
        return Ok(None);
    }
    if status == STATUS_NOT_A_DIRECTORY || status == STATUS_FILE_IS_A_DIRECTORY {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child has unexpected file type",
        ));
    }
    if status < 0 || out_handle.is_null() {
        return Err(io::Error::other(format!(
            "NtCreateFile failed (NTSTATUS=0x{:08x})",
            status as u32
        )));
    }
    // SAFETY: `NtCreateFile` returned success (`status >= 0`) with an owned handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let owned = unsafe { OwnedHandle::from_raw_handle(out_handle.cast()) };
    Ok(Some(File::from(owned)))
}

fn encode_relative_segment(segment: Option<&str>) -> io::Result<(Vec<u16>, u16)> {
    let wide: Vec<u16> = match segment {
        Some(name) => {
            validate_single_name(name)?;
            OsStr::new(name).encode_wide().collect()
        }
        None => Vec::new(),
    };
    let byte_len = u16::try_from(wide.len().saturating_mul(2))
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "name exceeds UNICODE_STRING"))?;
    Ok((wide, byte_len))
}

fn nt_open_relative(
    parent: &File,
    segment: Option<&str>,
    desired_access: u32,
    extra_options: u32,
) -> io::Result<Option<File>> {
    let (mut wide, byte_len) = encode_relative_segment(segment)?;
    let uname = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: if wide.is_empty() {
            null_mut()
        } else {
            wide.as_mut_ptr()
        },
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &uname,
        Attributes: OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut iosb = IO_STATUS_BLOCK::default();
    let options = extra_options | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT;
    let mut out_handle: HANDLE = null_mut();
    // SAFETY: `oa` references live `uname`/`wide` and an open `parent` directory handle.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let status = unsafe {
        NtCreateFile(
            &mut out_handle,
            desired_access,
            &oa,
            &mut iosb,
            null_mut(),
            0,
            SHARE_ALL,
            FILE_OPEN,
            options,
            null_mut(),
            0,
        )
    };
    nt_open_result(status, out_handle)
}

fn parse_dir_records(bytes: &[u8], entries: &mut Vec<PinnedDirEntry>) -> io::Result<()> {
    type Info = FILE_ID_BOTH_DIR_INFO;
    let read = |at: usize, len: usize| {
        at.checked_add(len)
            .and_then(|end| bytes.get(at..end))
            .ok_or_else(|| io::Error::other("directory listing ran past buffer"))
    };
    let word = |at: usize| -> io::Result<u32> {
        let mut raw = [0u8; 4];
        raw.copy_from_slice(read(at, 4)?);
        Ok(u32::from_ne_bytes(raw))
    };
    let mut at = 0usize;
    loop {
        let next = word(at + offset_of!(Info, NextEntryOffset))?;
        let attrs = word(at + offset_of!(Info, FileAttributes))?;
        let name_len = word(at + offset_of!(Info, FileNameLength))? as usize;
        let name: Vec<u16> = read(at + offset_of!(Info, FileName), name_len)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_ne_bytes(pair))
            .collect();
        if name != [0x2e] && name != [0x2e, 0x2e] {
            let kind = if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                PinnedEntryKind::Other
            } else if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
                PinnedEntryKind::Directory
            } else {
                PinnedEntryKind::RegularFile
            };
            entries.push(PinnedDirEntry {
                name: OsString::from_wide(&name),
                kind,
            });
        }
        if next == 0 {
            return Ok(());
        }
        at += next as usize;
    }
}

fn finish_dir_enum(
    entries: Vec<PinnedDirEntry>,
    err: io::Error,
) -> io::Result<Vec<PinnedDirEntry>> {
    if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
        Ok(entries)
    } else {
        Err(err)
    }
}

pub struct PinnedDir {
    handle: File,
    _identity: FileIdentity,
}

impl PinnedDir {
    pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if is_reparse(&meta) || !meta.is_dir() {
            return Err(io::Error::new(
                ErrorKind::InvalidInput,
                "target is not a real directory",
            ));
        }
        let handle = OpenOptions::new()
            .access_mode(DIR_ACCESS)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let identity = ensure_non_reparse_dir(&handle)?;
        Ok(Some(Self {
            handle,
            _identity: identity,
        }))
    }

    pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
        let Some(handle) =
            nt_open_relative(&self.handle, Some(name), DIR_ACCESS, FILE_DIRECTORY_FILE)?
        else {
            return Ok(None);
        };
        let identity = ensure_non_reparse_dir(&handle)?;
        Ok(Some(Self {
            handle,
            _identity: identity,
        }))
    }

    pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
        let access = FILE_READ_DATA | FILE_WRITE_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let Some(file) =
            nt_open_relative(&self.handle, Some(name), access, FILE_NON_DIRECTORY_FILE)?
        else {
            return Ok(None);
        };
        ensure_non_reparse_regular_file(&file)?;
        file.lock()?;
        Ok(Some(file))
    }

    pub fn list_entries(&self) -> io::Result<Vec<PinnedDirEntry>> {
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let enum_handle = nt_open_relative(&self.handle, None, access, FILE_DIRECTORY_FILE)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "pinned directory disappeared"))?;
        let mut buf = vec![0u64; 4096];
        let size = size_of_val(buf.as_slice()) as u32;
        let mut class = FileIdBothDirectoryRestartInfo;
        let mut entries = Vec::new();
        loop {
            // SAFETY: `enum_handle` is an open directory handle and `buf` is writable for `size`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    enum_handle.as_raw_handle(),
                    class,
                    buf.as_mut_ptr().cast(),
                    size,
                )
            } != 0;
            if !ok {
                return finish_dir_enum(entries, io::Error::last_os_error());
            }
            class = FileIdBothDirectoryInfo;
            let bytes: Vec<u8> = buf.iter().flat_map(|w| w.to_ne_bytes()).collect();
            parse_dir_records(&bytes, &mut entries)?;
        }
    }

    pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
        let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let mut file = nt_open_relative(&self.handle, Some(name), access, FILE_NON_DIRECTORY_FILE)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "entry disappeared"))?;
        ensure_non_reparse_regular_file(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_junction(dir: &Path, link_rel: &str, target_rel: &str) {
        let made = std::process::Command::new("cmd")
            .current_dir(dir)
            .args(["/D", "/C", "mklink", "/J", link_rel, target_rel])
            .output()
            .unwrap();
        assert!(made.status.success());
    }

    fn open_dir_handle(path: &Path, flags: u32) -> File {
        OpenOptions::new()
            .access_mode(DIR_ACCESS)
            .share_mode(SHARE_ALL)
            .custom_flags(flags)
            .open(path)
            .unwrap()
    }

    #[test]
    fn windows_pinned_dir_rejects_reparse_points_and_os_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let (base, outside) = (tmp.path().join("base"), tmp.path().join("outside"));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(base.join("plain"), b"ok").unwrap();
        let junction = base.join("junc");
        make_junction(tmp.path(), r"base\junc", "outside");

        assert!(PinnedDir::open_existing(Path::new("bad\0path")).is_err());
        assert!(PinnedDir::open_existing(&junction).is_err());

        let root = PinnedDir::open_existing(&base).unwrap().unwrap();
        assert!(root.open_child_dir("junc").is_err());
        assert!(root.read_regular_file("junc").is_err());
        assert!(root.lock_existing_regular_file("junc").is_err());
        let bad_name = root.open_child_dir("bad*name").err().unwrap();
        assert!(bad_name.to_string().contains("NtCreateFile failed"));

        let entries = root.list_entries().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "junc" && e.kind == PinnedEntryKind::Other));
        drop(root);

        let junc_handle = open_dir_handle(
            &junction,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
        );
        assert!(ensure_non_reparse_regular_file(&junc_handle).is_err());
        drop(junc_handle);

        let dir_handle = open_dir_handle(&outside, FILE_FLAG_BACKUP_SEMANTICS);
        assert!(ensure_non_reparse_regular_file(&dir_handle).is_err());
        drop(dir_handle);

        assert!(nt_open_result(0, null_mut()).is_err());
        assert!(finish_dir_enum(Vec::new(), io::Error::from_raw_os_error(5)).is_err());
        std::fs::remove_dir(&junction).unwrap();
    }
}
