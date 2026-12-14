//! Emergency disk-space reserve and human-readable space formatting for full-disk recovery.

use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

/// File name of the emergency reserve kept inside the Hermes home directory.
pub const DISK_RESERVE_FILENAME: &str = ".disk-reserve";

/// Default emergency reserve size (4 MiB) freed when a write hits a full disk.
pub const DEFAULT_RESERVE_BYTES: u64 = 4 * 1024 * 1024;

/// Result of attempting to release the emergency disk reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    /// The reserve file existed and freeing it reclaimed `u64` bytes.
    Freed(u64),
    /// The reserve file existed and was deleted, but held zero bytes.
    FreedNothing,
    /// No reserve file existed at the expected path.
    Absent,
}

/// Path to the emergency reserve file under `home`.
pub fn disk_reserve_path(home: &Path) -> PathBuf {
    home.join(DISK_RESERVE_FILENAME)
}

/// True when `path` names the emergency disk-reserve file (excluded from backups/clones).
pub fn is_disk_reserve_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == DISK_RESERVE_FILENAME)
}

/// Ensure a regular (non-symlink) reserve file of `size_bytes` exists under `home`.
///
/// Returns `Ok(true)` if created or resized, `Ok(false)` if already at least `size_bytes`.
pub fn ensure_disk_reserve(home: &Path, size_bytes: u64) -> io::Result<bool> {
    fs::create_dir_all(home)?;
    let path = disk_reserve_path(home);
    if let Ok(meta) = fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to write disk reserve through a symlink",
            ));
        }
        if meta.is_file() && meta.len() >= size_bytes {
            return Ok(false);
        }
    }
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)?;
    file.set_len(size_bytes)?;
    Ok(true)
}

/// Delete the emergency disk reserve under `home`, reporting honestly when nothing was freed.
pub fn release_disk_reserve(home: &Path) -> io::Result<ReleaseOutcome> {
    let path = disk_reserve_path(home);
    let meta = match fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ReleaseOutcome::Absent),
        Err(err) => return Err(err),
    };
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to delete a symlinked disk reserve",
        ));
    }
    let bytes = meta.len();
    fs::remove_file(&path)?;
    if bytes == 0 {
        Ok(ReleaseOutcome::FreedNothing)
    } else {
        Ok(ReleaseOutcome::Freed(bytes))
    }
}

/// Format `bytes` in gigabytes, omitting a trailing `.0` for whole gigabytes.
pub fn format_gb_compact(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    let tenths = ((bytes as f64 / GIB) * 10.0).round() as u64;
    if tenths % 10 == 0 {
        format!("{} GB", tenths / 10)
    } else {
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_lifecycle_creates_reuses_and_reports_freed_bytes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Absent
        );
        assert!(ensure_disk_reserve(dir.path(), 4096).unwrap());
        assert!(!ensure_disk_reserve(dir.path(), 4096).unwrap());
        assert!(is_disk_reserve_path(&disk_reserve_path(dir.path())));
        assert!(!is_disk_reserve_path(&dir.path().join("config.yaml")));

        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Freed(4096)
        );
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Absent
        );
    }

    #[test]
    fn release_reports_freed_nothing_for_zero_byte_reserve() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_disk_reserve(dir.path(), 0).unwrap());
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::FreedNothing
        );
    }

    #[test]
    fn format_gb_compact_omits_trailing_point_zero() {
        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(format_gb_compact(2 * gib), "2 GB");
        assert_eq!(format_gb_compact(gib + gib / 2), "1.5 GB");
        assert_eq!(format_gb_compact(0), "0 GB");
    }

    #[cfg(unix)]
    #[test]
    fn reserve_refuses_symlinks_and_non_directory_home() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("other");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, disk_reserve_path(dir.path())).unwrap();

        assert_eq!(
            ensure_disk_reserve(dir.path(), 64).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        // Passing a regular file as `home` exercises the non-NotFound metadata error path.
        assert!(release_disk_reserve(&target).is_err());
    }
}
