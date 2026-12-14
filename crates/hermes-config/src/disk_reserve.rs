//! Emergency disk-space reserve and human-readable space formatting for full-disk recovery.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// File name of the emergency reserve kept inside the Hermes home directory.
pub const DISK_RESERVE_FILENAME: &str = ".disk-reserve";

/// Default emergency reserve size (4 MiB) freed when a write hits a full disk.
pub const DEFAULT_RESERVE_BYTES: u64 = 4 * 1024 * 1024;

/// Magic header kept at the start of every Hermes-owned reserve file so
/// `ensure_disk_reserve` and `release_disk_reserve` never touch an unrelated file.
const RESERVE_MAGIC: &[u8; 16] = b"HERMES_RESERVE1\0";

/// Chunk size used to materialize real disk blocks (never sparse `set_len`).
const FILL_CHUNK_BYTES: usize = 4096;

/// Result of attempting to release the emergency disk reserve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseOutcome {
    /// The verified reserve file held payload bytes that were truncated on its open FD.
    Freed(u64),
    /// The verified reserve file was already truncated to its 16-byte header (0 payload bytes).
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

fn open_nofollow_rw(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "disk reserve is not a regular file",
        ));
    }
    Ok(file)
}

fn has_reserve_magic(file: &mut File) -> io::Result<bool> {
    let mut header = [0u8; RESERVE_MAGIC.len()];
    match file.read_exact(&mut header) {
        Ok(()) => Ok(&header == RESERVE_MAGIC),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

fn append_zero_blocks(file: &mut File, bytes_to_add: u64) -> io::Result<()> {
    let zeros = [0u8; FILL_CHUNK_BYTES];
    let mut remaining = bytes_to_add;
    while remaining > 0 {
        let step = (remaining as usize).min(FILL_CHUNK_BYTES);
        file.write_all(&zeros[..step])?;
        remaining -= step as u64;
    }
    file.sync_all()
}

fn create_allocated_reserve(path: &Path, total_bytes: u64) -> io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(path)?;
    let target = total_bytes.max(RESERVE_MAGIC.len() as u64);
    file.write_all(RESERVE_MAGIC)?;
    append_zero_blocks(&mut file, target - RESERVE_MAGIC.len() as u64)
}

/// Ensure a regular, block-allocated (non-sparse, non-symlink) reserve file of
/// at least `size_bytes` exists under `home`.
///
/// Returns `Ok(true)` if created or grown in-place on the verified FD, `Ok(false)`
/// if an owned reserve of at least `size_bytes` already exists.
pub fn ensure_disk_reserve(home: &Path, size_bytes: u64) -> io::Result<bool> {
    fs::create_dir_all(home)?;
    let path = disk_reserve_path(home);
    let target = size_bytes.max(RESERVE_MAGIC.len() as u64);
    match open_nofollow_rw(&path) {
        Ok(mut existing) => {
            if !has_reserve_magic(&mut existing)? {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "existing .disk-reserve lacks Hermes reserve header",
                ));
            }
            let current = existing.metadata()?.len();
            if current >= target {
                return Ok(false);
            }
            existing.seek(SeekFrom::End(0))?;
            append_zero_blocks(&mut existing, target - current)?;
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            create_allocated_reserve(&path, size_bytes)?;
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Reclaim space from a verified Hermes-owned emergency disk reserve by truncating
/// its open file descriptor down to its 16-byte header (zero pathname unlink TOCTOU).
pub fn release_disk_reserve(home: &Path) -> io::Result<ReleaseOutcome> {
    let path = disk_reserve_path(home);
    let mut file = match open_nofollow_rw(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ReleaseOutcome::Absent),
        Err(err) => return Err(err),
    };
    if !has_reserve_magic(&mut file)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "refusing to truncate .disk-reserve without Hermes reserve header",
        ));
    }
    let header_len = RESERVE_MAGIC.len() as u64;
    let bytes = file.metadata()?.len();
    if bytes <= header_len {
        return Ok(ReleaseOutcome::FreedNothing);
    }
    file.set_len(header_len)?;
    file.sync_all()?;
    Ok(ReleaseOutcome::Freed(bytes - header_len))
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
    fn reserve_lifecycle_allocates_real_bytes_reuses_grows_and_releases() {
        let dir = tempfile::tempdir().unwrap();
        let header_len = RESERVE_MAGIC.len() as u64;
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Absent
        );
        assert!(ensure_disk_reserve(dir.path(), 4096).unwrap());
        assert!(!ensure_disk_reserve(dir.path(), 4096).unwrap());
        assert!(is_disk_reserve_path(&disk_reserve_path(dir.path())));
        assert!(!is_disk_reserve_path(&dir.path().join("config.yaml")));
        // Growing an existing reserve appends blocks in-place on the verified FD.
        assert!(ensure_disk_reserve(dir.path(), 8192).unwrap());

        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Freed(8192 - header_len)
        );
        // Second release on the truncated header-only reserve reports FreedNothing.
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::FreedNothing
        );
        // Re-allocating after release refills the verified reserve cleanly.
        assert!(ensure_disk_reserve(dir.path(), 4096).unwrap());
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::Freed(4096 - header_len)
        );
    }

    #[test]
    fn release_reports_freed_nothing_for_header_only_reserve_and_refuses_foreign_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ensure_disk_reserve(dir.path(), 0).unwrap());
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap(),
            ReleaseOutcome::FreedNothing
        );

        // Foreign file without magic header must not be overwritten or truncated.
        let path = disk_reserve_path(dir.path());
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"user data").unwrap();
        assert_eq!(
            ensure_disk_reserve(dir.path(), 64).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(fs::read(&path).unwrap(), b"user data");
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
    fn reserve_refuses_symlinks_and_directories() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("other");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, disk_reserve_path(dir.path())).unwrap();

        assert!(ensure_disk_reserve(dir.path(), 64).is_err());
        assert!(release_disk_reserve(dir.path()).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");

        // Directory at reserve path is also refused.
        fs::remove_file(disk_reserve_path(dir.path())).unwrap();
        fs::create_dir(disk_reserve_path(dir.path())).unwrap();
        assert_eq!(
            release_disk_reserve(dir.path()).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
