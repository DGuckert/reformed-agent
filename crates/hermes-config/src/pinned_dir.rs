//! Read-only, handle-pinned, no-follow directory inspection.
//!
//! Opens existing directories without creating them or changing permissions,
//! and opens child directories, `.lock` files, and candidate regular files
//! strictly relative to the pinned directory handle so pathname swaps cannot
//! redirect inspection.

use std::ffi::OsString;
use std::io::{self, ErrorKind};

/// Entry kind observed without following symlinks or reparse points.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinnedEntryKind {
    RegularFile,
    Directory,
    Other,
}

/// One entry listed from a [`PinnedDir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedDirEntry {
    pub name: OsString,
    pub kind: PinnedEntryKind,
}

fn validate_single_name(name: &str) -> io::Result<()> {
    let invalid =
        name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']);
    if invalid {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "pinned child name must be a single path component",
        ));
    }
    Ok(())
}

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

pub use imp::PinnedDir;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_dir_inspects_existing_entries_without_creating_or_following_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("does-not-exist");
        assert!(PinnedDir::open_existing(&missing).unwrap().is_none());
        assert!(!missing.exists());

        let file_path = tmp.path().join("not-a-dir");
        std::fs::write(&file_path, b"hi").unwrap();
        assert!(PinnedDir::open_existing(&file_path).is_err());

        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.open_child_dir("missing").unwrap().is_none());
        assert!(root.open_child_dir("../escape").is_err());
        assert!(root.open_child_dir("not-a-dir").is_err());
        assert!(root.lock_existing_regular_file(".lock").unwrap().is_none());
        assert!(!tmp.path().join(".lock").exists());

        std::fs::write(tmp.path().join(".lock"), b"").unwrap();
        let lock = root.lock_existing_regular_file(".lock").unwrap().unwrap();
        drop(lock);

        let child_dir = tmp.path().join("sub");
        std::fs::create_dir(&child_dir).unwrap();
        assert!(root.lock_existing_regular_file("sub").is_err());
        assert!(root.read_regular_file("sub").is_err());
        assert!(root.read_regular_file("missing").is_err());
        assert_eq!(root.read_regular_file("not-a-dir").unwrap(), b"hi");
        assert!(root.open_child_dir("sub").unwrap().is_some());

        let (e1, e2) = std::thread::scope(|s| {
            let t1 = s.spawn(|| root.list_entries().unwrap());
            let t2 = s.spawn(|| root.list_entries().unwrap());
            (t1.join().unwrap(), t2.join().unwrap())
        });
        for entries in [e1, e2] {
            assert!(entries
                .iter()
                .any(|e| e.name == "not-a-dir" && e.kind == PinnedEntryKind::RegularFile));
            assert!(entries
                .iter()
                .any(|e| e.name == "sub" && e.kind == PinnedEntryKind::Directory));
        }
    }

    #[cfg(unix)]
    #[test]
    fn pinned_dir_unix_rejects_symlinks_and_covers_fdopendir_and_readdir_errors() {
        use std::os::unix::io::IntoRawFd;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, b"secret").unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        let root = PinnedDir::open_existing(tmp.path()).unwrap().unwrap();
        assert!(root.read_regular_file("link").is_err());
        assert!(root.lock_existing_regular_file("link").is_err());
        let entries = root.list_entries().unwrap();
        assert!(entries
            .iter()
            .any(|e| e.name == "link" && e.kind == PinnedEntryKind::Other));

        assert!(imp::finish_readdir(Vec::new(), libc::EIO).is_err());
        let reg_fd = std::fs::File::open(&outside).unwrap().into_raw_fd();
        assert!(imp::RawDirGuard::from_raw(reg_fd, std::ptr::null_mut()).is_err());
    }
}
