use super::{validate_single_name, PinnedDirEntry, PinnedEntryKind};
use std::ffi::{CStr, CString, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::Path;
use std::ptr::NonNull;

pub struct PinnedDir {
    dir: File,
}

pub(super) struct RawDirGuard(NonNull<libc::DIR>);

impl RawDirGuard {
    pub(super) fn from_raw(dup_fd: RawFd, raw: *mut libc::DIR) -> io::Result<Self> {
        if let Some(ptr) = NonNull::new(raw) {
            return Ok(Self(ptr));
        }
        let err = io::Error::last_os_error();
        // SAFETY: `fdopendir` returned null, so `dup_fd` was not consumed.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::close(dup_fd);
        }
        Err(err)
    }
}

impl Drop for RawDirGuard {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid owned `DIR*` returned by `fdopendir`.
        // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
        unsafe {
            libc::closedir(self.0.as_ptr());
        }
    }
}

fn ensure_regular_file(file: &File) -> io::Result<()> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned target is not a regular file",
        ));
    }
    Ok(())
}

fn openat_file(parent: RawFd, name: &str, flags: libc::c_int) -> io::Result<Option<File>> {
    validate_single_name(name)?;
    let cname = CString::new(name.as_bytes()).expect("validated no interior NUL");
    // SAFETY: `parent` is a live directory fd and `cname` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let fd = unsafe { libc::openat(parent, cname.as_ptr(), flags) };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(err)
        };
    }
    // SAFETY: `fd >= 0` is a freshly opened owned descriptor.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    Ok(Some(unsafe { File::from_raw_fd(fd) }))
}

fn stat_entry_kind(parent: RawFd, name: &CStr) -> io::Result<PinnedEntryKind> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `parent` is a valid directory fd, `name` is NUL-terminated, `st` is writable.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let rc = unsafe {
        libc::fstatat(
            parent,
            name.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    let mode = (rc == 0)
        .then(|| {
            // SAFETY: `fstatat` succeeded and initialized `st`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            unsafe { st.assume_init().st_mode & libc::S_IFMT }
        })
        .ok_or_else(io::Error::last_os_error)?;
    Ok(match mode {
        libc::S_IFREG => PinnedEntryKind::RegularFile,
        libc::S_IFDIR => PinnedEntryKind::Directory,
        _ => PinnedEntryKind::Other,
    })
}

fn read_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn clear_errno() {
    #[cfg(target_os = "linux")]
    // SAFETY: `__errno_location` returns the thread-local errno pointer on Linux.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        *libc::__errno_location() = 0;
    }
    #[cfg(target_os = "macos")]
    // SAFETY: `__error` returns the thread-local errno pointer on macOS.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe {
        *libc::__error() = 0;
    }
}

pub(super) fn finish_readdir(
    entries: Vec<PinnedDirEntry>,
    err_code: i32,
) -> io::Result<Vec<PinnedDirEntry>> {
    if err_code == 0 {
        Ok(entries)
    } else {
        Err(io::Error::from_raw_os_error(err_code))
    }
}

fn open_raw_dir(parent: RawFd) -> io::Result<RawDirGuard> {
    // Open an independent open file description for `.` relative to `parent`
    // so concurrent `list_entries()` calls never share a `readdir` offset.
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is a valid directory fd and `c"."` is NUL-terminated.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let dup_fd = unsafe { libc::openat(parent, c".".as_ptr(), flags) };
    let dup_fd = (dup_fd >= 0)
        .then_some(dup_fd)
        .ok_or_else(io::Error::last_os_error)?;
    // SAFETY: `dup_fd` is an owned descriptor passed to `fdopendir`.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    let raw = unsafe { libc::fdopendir(dup_fd) };
    RawDirGuard::from_raw(dup_fd, raw)
}

impl PinnedDir {
    pub fn open_existing(path: &Path) -> io::Result<Option<Self>> {
        let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        match OpenOptions::new().read(true).custom_flags(flags).open(path) {
            Ok(dir) => Ok(Some(Self { dir })),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn open_child_dir(&self, name: &str) -> io::Result<Option<Self>> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let Some(dir) = openat_file(self.dir.as_raw_fd(), name, flags)? else {
            return Ok(None);
        };
        Ok(Some(Self { dir }))
    }

    pub fn lock_existing_regular_file(&self, name: &str) -> io::Result<Option<File>> {
        let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let Some(file) = openat_file(self.dir.as_raw_fd(), name, flags)? else {
            return Ok(None);
        };
        ensure_regular_file(&file)?;
        file.lock()?;
        Ok(Some(file))
    }

    pub fn list_entries(&self) -> io::Result<Vec<PinnedDirEntry>> {
        let guard = open_raw_dir(self.dir.as_raw_fd())?;
        let mut entries = Vec::new();
        loop {
            clear_errno();
            // SAFETY: `guard.0` is an exclusively owned `DIR*`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let ent = unsafe { libc::readdir(guard.0.as_ptr()) };
            if ent.is_null() {
                return finish_readdir(entries, read_errno());
            }
            // SAFETY: `d_name` is a NUL-terminated entry name inside the returned `dirent`.
            // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
            let cname = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let bytes = cname.to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let kind = stat_entry_kind(self.dir.as_raw_fd(), cname)?;
            entries.push(PinnedDirEntry {
                name: OsString::from_vec(bytes.to_vec()),
                kind,
            });
        }
    }

    pub fn read_regular_file(&self, name: &str) -> io::Result<Vec<u8>> {
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let mut file = openat_file(self.dir.as_raw_fd(), name, flags)?
            .ok_or_else(|| io::Error::new(ErrorKind::NotFound, "entry disappeared"))?;
        ensure_regular_file(&file)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}
