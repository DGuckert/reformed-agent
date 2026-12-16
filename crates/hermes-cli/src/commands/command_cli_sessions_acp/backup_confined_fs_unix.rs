use super::{checked_mtime, ConfinedFsError, RestoredFileId, RestoredFileMeta, WrittenFileOutcome};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawMode, CWD};
use rustix::io::Errno;
use std::ffi::OsStr;
#[cfg(target_os = "linux")]
use std::io::Seek;
use std::io::{self, Read};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::{Component, Path};

fn create_dir_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::CreateDir(err.into())
}

fn extract_errno(err: Errno) -> ConfinedFsError {
    ConfinedFsError::Extract(err.into())
}

#[allow(clippy::unnecessary_cast)]
fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and always returns the process effective UID.
    // nosemgrep: rust.lang.security.unsafe-usage.unsafe-usage
    unsafe { libc::geteuid() as u32 }
}

fn dir_open_flags() -> OFlags {
    // Traversing an ancestor needs search permission, even when listing it is forbidden.
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
    let access = OFlags::PATH;
    #[cfg(any(target_vendor = "apple", target_os = "netbsd"))]
    let access = OFlags::from_bits_retain(libc::O_SEARCH as u32);
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "freebsd",
        target_vendor = "apple",
        target_os = "netbsd"
    )))]
    let access = OFlags::RDONLY;
    access | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC
}

fn is_symlink_dir_error(parent: &OwnedFd, name: &OsStr, err: Errno) -> bool {
    err == Errno::LOOP
        || (err == Errno::NOTDIR
            && rustix::fs::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW).is_ok_and(|st| {
                #[allow(clippy::unnecessary_cast)]
                let ft = FileType::from_raw_mode(st.st_mode as RawMode);
                ft == FileType::Symlink
            }))
}

fn classify_dir_errno(parent: &OwnedFd, name: &OsStr, err: Errno) -> ConfinedFsError {
    if is_symlink_dir_error(parent, name, err) {
        ConfinedFsError::SymlinkRefused
    } else {
        create_dir_errno(err)
    }
}

fn open_dir_nofollow(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Errno> {
    rustix::fs::openat(parent, name, dir_open_flags(), Mode::empty())
}

fn open_root_dir(root: &Path) -> Result<OwnedFd, ConfinedFsError> {
    let mut current =
        rustix::fs::openat(CWD, "/", dir_open_flags(), Mode::empty()).map_err(create_dir_errno)?;
    for component in root.components() {
        if let Component::Normal(part) = component {
            current = open_dir_nofollow(&current, part)
                .map_err(|err| classify_dir_errno(&current, part, err))?;
        }
    }
    Ok(current)
}

fn step_or_create_dir(parent: &OwnedFd, name: &OsStr) -> Result<OwnedFd, ConfinedFsError> {
    let mut res = open_dir_nofollow(parent, name);
    if res.as_ref().is_err_and(|err| *err == Errno::NOENT) {
        let _ = rustix::fs::mkdirat(parent, name, Mode::RWXU);
        res = open_dir_nofollow(parent, name);
    }
    res.map_err(|err| classify_dir_errno(parent, name, err))
}

pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<OwnedFd, ConfinedFsError> {
    let mut current = open_root_dir(root)?;
    // The facade admits only normal components.
    for part in rel.iter() {
        current = step_or_create_dir(&current, part)?;
    }
    Ok(current)
}

fn inspect_existing_leaf(
    parent: &OwnedFd,
    leaf: &OsStr,
) -> Result<Option<RestoredFileId>, ConfinedFsError> {
    match rustix::fs::statat(parent, leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(st) => {
            #[allow(clippy::unnecessary_cast)]
            let ft = FileType::from_raw_mode(st.st_mode as RawMode);
            match ft {
                FileType::Symlink => Err(ConfinedFsError::SymlinkRefused),
                FileType::RegularFile =>
                {
                    #[allow(clippy::unnecessary_cast)]
                    Ok(Some(RestoredFileId {
                        volume: st.st_dev as u64,
                        file_id: st.st_ino as u128,
                    }))
                }
                _ => Err(ConfinedFsError::Extract(io::Error::other(
                    "backup target is not a regular file",
                ))),
            }
        }
        Err(Errno::NOENT) => Ok(None),
        Err(err) => Err(extract_errno(err)),
    }
}

fn target_unix_mode(meta: RestoredFileMeta) -> Mode {
    if meta.restrict_secret {
        return Mode::RUSR | Mode::WUSR;
    }
    let allowed = (Mode::RWXU | Mode::RGRP | Mode::XGRP | Mode::ROTH | Mode::XOTH).bits();
    #[allow(clippy::unnecessary_cast)]
    meta.mode.map_or(Mode::RUSR | Mode::WUSR, |bits| {
        Mode::from_raw_mode((bits as RawMode) & allowed)
    })
}

fn verify_private_stage_dir(stage_fd: &OwnedFd) -> Result<(), ConfinedFsError> {
    let st = rustix::fs::fstat(stage_fd).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    let mode = st.st_mode as RawMode;
    #[allow(clippy::unnecessary_cast)]
    let uid = st.st_uid as u32;
    if FileType::from_raw_mode(mode) != FileType::Directory
        || uid != current_euid()
        // Linux copies a parent's setgid bit to new directories; it grants no access.
        || !matches!(mode & 0o7777, 0o700 | 0o2700)
    {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "staging directory is not an owner-only 0700 directory",
        )));
    }
    Ok(())
}

/// Owner-only (`0o700`) staging directory inside `parent_fd` holding one
/// random-named entry for confined publication.
///
/// Threat model:
/// - Component-wise `O_NOFOLLOW` traversal confines restores to declared roots
///   and refuses symlinks/hardlink-target overwrites.
/// - `verify_private_stage_dir` verifies via `fstat` on the opened descriptor
///   that the staging directory is an owner-only `0o700` directory owned by
///   the current effective UID before any payload bytes are written, isolating
///   staged payloads from other unprivileged UIDs.
/// - Initially absent destinations publish via a no-replace rename, or
///   `linkat` where that rename is unsupported (`EEXIST` fails closed without
///   touching a competing leaf). Existing regular files
///   replace atomically via `renameat` after pre-rename `(st_dev, st_ino)`
///   verification; hostile same-UID concurrency during `renameat` is outside
///   POSIX's atomic boundary because Unix has no handle-pinned `renamefd`.
struct PrivateStageDir<'a> {
    parent_fd: &'a OwnedFd,
    dir_name: String,
    stage_fd: Option<OwnedFd>,
    entry_name: String,
}

impl<'a> PrivateStageDir<'a> {
    fn create(parent_fd: &'a OwnedFd) -> Result<Self, ConfinedFsError> {
        let dir_name = format!(".hermes-stage-{}", uuid::Uuid::new_v4().simple());
        let entry_name = format!("p-{}", uuid::Uuid::new_v4().simple());
        rustix::fs::mkdirat(parent_fd, &dir_name, Mode::RWXU).map_err(extract_errno)?;
        let mut guard = Self {
            parent_fd,
            dir_name,
            stage_fd: None,
            entry_name,
        };
        let stage_fd =
            open_dir_nofollow(parent_fd, OsStr::new(&guard.dir_name)).map_err(extract_errno)?;
        verify_private_stage_dir(&stage_fd)?;
        guard.stage_fd = Some(stage_fd);
        Ok(guard)
    }

    fn stage_fd(&self) -> &OwnedFd {
        self.stage_fd.as_ref().expect("stage dir opened")
    }

    fn entry_name(&self) -> &OsStr {
        OsStr::new(&self.entry_name)
    }
}

impl Drop for PrivateStageDir<'_> {
    fn drop(&mut self) {
        if let Some(ref stage_fd) = self.stage_fd {
            let _ = rustix::fs::unlinkat(stage_fd, &self.entry_name, AtFlags::empty());
        }
        let _ = rustix::fs::unlinkat(self.parent_fd, &self.dir_name, AtFlags::REMOVEDIR);
    }
}

struct UnixPublishTarget<'a> {
    parent_fd: &'a OwnedFd,
    leaf: &'a OsStr,
    previous_id: Option<&'a RestoredFileId>,
    meta: RestoredFileMeta,
}

fn verify_entry_identity(
    dir_fd: &OwnedFd,
    name: &OsStr,
    expected: &RestoredFileId,
) -> Result<(), ConfinedFsError> {
    let st = rustix::fs::statat(dir_fd, name, AtFlags::SYMLINK_NOFOLLOW).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    let actual = RestoredFileId {
        volume: st.st_dev as u64,
        file_id: st.st_ino as u128,
    };
    if actual != *expected {
        return Err(ConfinedFsError::Extract(io::Error::other(
            "staged backup file identity changed before publish",
        )));
    }
    Ok(())
}

/// Verifies the staged entry still matches `expected` strictly BEFORE
/// publishing. Publishes without replacement when `replace_existing` is
/// `false` so a competing leaf cannot be overwritten, and uses `renameat`
/// when replacing an existing regular file.
pub(super) fn publish_verified_stage_entry(
    stage_fd: &OwnedFd,
    entry_name: &OsStr,
    parent_fd: &OwnedFd,
    leaf: &OsStr,
    expected: &RestoredFileId,
    replace_existing: bool,
) -> Result<(), ConfinedFsError> {
    verify_entry_identity(stage_fd, entry_name, expected)?;
    if replace_existing {
        return rustix::fs::renameat(stage_fd, entry_name, parent_fd, leaf).map_err(extract_errno);
    }
    let renamed = rename_noreplace(stage_fd, entry_name, parent_fd, leaf);
    publish_new_leaf(renamed, stage_fd, entry_name, parent_fd, leaf)
}

/// Filesystems without hard links need the exclusive rename; `linkat` serves
/// kernels and filesystems without it. Neither replaces a competing leaf.
pub(super) fn publish_new_leaf(
    renamed: Result<(), Errno>,
    stage_fd: &OwnedFd,
    entry_name: &OsStr,
    parent_fd: &OwnedFd,
    leaf: &OsStr,
) -> Result<(), ConfinedFsError> {
    match renamed {
        Err(err)
            if [Errno::NOSYS, Errno::INVAL, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&err) =>
        {
            rustix::fs::linkat(stage_fd, entry_name, parent_fd, leaf, AtFlags::empty())
        }
        result => result,
    }
    .map_err(extract_errno)
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn rename_noreplace(
    from_fd: &OwnedFd,
    from: &OsStr,
    to_fd: &OwnedFd,
    to: &OsStr,
) -> Result<(), Errno> {
    rustix::fs::renameat_with(from_fd, from, to_fd, to, rustix::fs::RenameFlags::NOREPLACE)
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_noreplace(_: &OwnedFd, _: &OsStr, _: &OwnedFd, _: &OsStr) -> Result<(), Errno> {
    Err(Errno::NOSYS)
}

fn populate_staged_file(
    fd: OwnedFd,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<(std::fs::File, RestoredFileId), ConfinedFsError> {
    let stat = rustix::fs::fstat(&fd).map_err(extract_errno)?;
    let mut file = std::fs::File::from(fd);
    io::copy(reader, &mut file).map_err(ConfinedFsError::Extract)?;
    if let Some(secs) = meta.mtime {
        file.set_modified(checked_mtime(secs)?)
            .map_err(ConfinedFsError::Extract)?;
    }
    rustix::fs::fchmod(&file, target_unix_mode(meta)).map_err(extract_errno)?;
    #[allow(clippy::unnecessary_cast)]
    let id = RestoredFileId {
        volume: stat.st_dev as u64,
        file_id: stat.st_ino as u128,
    };
    Ok((file, id))
}

fn stage_and_publish_in_opened_stage(
    stage_fd: &OwnedFd,
    entry_name: &OsStr,
    target: UnixPublishTarget<'_>,
    reader: &mut dyn Read,
) -> Result<RestoredFileId, ConfinedFsError> {
    verify_private_stage_dir(stage_fd)?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(stage_fd, entry_name, flags, Mode::RUSR | Mode::WUSR)
        .map_err(extract_errno)?;
    let (_open_file, current_id) = populate_staged_file(fd, reader, target.meta)?;
    if let Some(prev_id) = target.previous_id {
        // Revalidate the existing destination right before renameat; POSIX has no
        // atomic identity-checked replace, so hostile same-UID races remain outside
        // POSIX's atomic boundary.
        verify_entry_identity(target.parent_fd, target.leaf, prev_id)?;
    }
    publish_verified_stage_entry(
        stage_fd,
        entry_name,
        target.parent_fd,
        target.leaf,
        &current_id,
        target.previous_id.is_some(),
    )?;
    Ok(current_id)
}

#[cfg(test)]
pub(super) fn publish_in_opened_stage_dir(
    stage_fd: &OwnedFd,
    entry_name: &OsStr,
    parent_fd: &OwnedFd,
    leaf: &OsStr,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<RestoredFileId, ConfinedFsError> {
    let target = UnixPublishTarget {
        parent_fd,
        leaf,
        previous_id: None,
        meta,
    };
    stage_and_publish_in_opened_stage(stage_fd, entry_name, target, reader)
}

fn stage_and_publish_in_private_dir(
    target: UnixPublishTarget<'_>,
    reader: &mut dyn Read,
) -> Result<RestoredFileId, ConfinedFsError> {
    let stage = PrivateStageDir::create(target.parent_fd)?;
    stage_and_publish_in_opened_stage(stage.stage_fd(), stage.entry_name(), target, reader)
}

#[cfg(target_os = "linux")]
fn is_tmpfile_fallback_errno(err: Errno) -> bool {
    matches!(
        err,
        Errno::OPNOTSUPP | Errno::ISDIR | Errno::INVAL | Errno::NOENT | Errno::ACCESS | Errno::XDEV
    )
}

#[cfg(target_os = "linux")]
fn default_open_tmpfile(parent_fd: &OwnedFd) -> Result<OwnedFd, Errno> {
    let flags = OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC;
    rustix::fs::openat(parent_fd, ".", flags, Mode::RUSR | Mode::WUSR)
}

#[cfg(target_os = "linux")]
fn link_tmpfile_into(file: &std::fs::File, dir_fd: &OwnedFd, name: &OsStr) -> Result<(), Errno> {
    let proc_fd = format!("/proc/self/fd/{}", file.as_raw_fd());
    rustix::fs::linkat(CWD, proc_fd, dir_fd, name, AtFlags::SYMLINK_FOLLOW)
}

#[cfg(target_os = "linux")]
fn rewind_and_publish_in_private_dir(
    open_file: &mut std::fs::File,
    target: UnixPublishTarget<'_>,
) -> Result<RestoredFileId, ConfinedFsError> {
    open_file
        .seek(io::SeekFrom::Start(0))
        .map_err(ConfinedFsError::Extract)?;
    stage_and_publish_in_private_dir(target, open_file)
}

#[cfg(target_os = "linux")]
fn publish_populated_tmpfile_with(
    mut open_file: std::fs::File,
    current_id: RestoredFileId,
    target: UnixPublishTarget<'_>,
    mut link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<RestoredFileId, ConfinedFsError> {
    let Some(prev_id) = target.previous_id else {
        return match link_fn(&open_file, target.parent_fd, target.leaf) {
            Ok(()) => Ok(current_id),
            Err(err) if is_tmpfile_fallback_errno(err) => {
                rewind_and_publish_in_private_dir(&mut open_file, target)
            }
            Err(err) => Err(extract_errno(err)),
        };
    };
    let stage = PrivateStageDir::create(target.parent_fd)?;
    match link_fn(&open_file, stage.stage_fd(), stage.entry_name()) {
        Ok(()) => {
            verify_entry_identity(target.parent_fd, target.leaf, prev_id)?;
            publish_verified_stage_entry(
                stage.stage_fd(),
                stage.entry_name(),
                target.parent_fd,
                target.leaf,
                &current_id,
                true,
            )?;
            Ok(current_id)
        }
        Err(err) if is_tmpfile_fallback_errno(err) => {
            drop(stage);
            rewind_and_publish_in_private_dir(&mut open_file, target)
        }
        Err(err) => Err(extract_errno(err)),
    }
}

#[cfg(target_os = "linux")]
fn stage_and_publish_linux_with(
    target: UnixPublishTarget<'_>,
    reader: &mut dyn Read,
    open_tmpfile: impl FnOnce(&OwnedFd) -> Result<OwnedFd, Errno>,
    link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<RestoredFileId, ConfinedFsError> {
    match open_tmpfile(target.parent_fd) {
        Ok(fd) => {
            let (open_file, current_id) = populate_staged_file(fd, reader, target.meta)?;
            publish_populated_tmpfile_with(open_file, current_id, target, link_fn)
        }
        Err(err) if is_tmpfile_fallback_errno(err) => {
            stage_and_publish_in_private_dir(target, reader)
        }
        Err(err) => Err(extract_errno(err)),
    }
}

#[cfg(target_os = "linux")]
fn write_confined_file_linux_with(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
    open_tmpfile: impl FnOnce(&OwnedFd) -> Result<OwnedFd, Errno>,
    link_fn: impl FnMut(&std::fs::File, &OwnedFd, &OsStr) -> Result<(), Errno>,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    let parent_rel = rel.parent().unwrap_or(Path::new(""));
    let leaf = rel
        .file_name()
        .ok_or_else(|| ConfinedFsError::Extract(io::Error::other("missing backup file name")))?;
    let parent_fd = ensure_confined_dir(root, parent_rel)?;
    let previous_id = inspect_existing_leaf(&parent_fd, leaf)?;
    let target = UnixPublishTarget {
        parent_fd: &parent_fd,
        leaf,
        previous_id: previous_id.as_ref(),
        meta,
    };
    let current_id = stage_and_publish_linux_with(target, reader, open_tmpfile, link_fn)?;
    Ok(WrittenFileOutcome {
        previous_id,
        current_id,
    })
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn write_confined_file_with_tmpfile_hooks(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
    open_tmpfile_err: Option<Errno>,
    link_err: Option<Errno>,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file_linux_with(
        root,
        rel,
        reader,
        meta,
        |_| match open_tmpfile_err {
            Some(err) => Err(err),
            None => Ok(OwnedFd::from(
                tempfile::tempfile_in(root).expect("deterministic staging tempfile"),
            )),
        },
        |_, dir, name| match link_err {
            Some(err) => Err(err),
            // Stage an impostor so publication must detect the identity change.
            None => {
                rustix::fs::openat(dir, name, OFlags::CREATE | OFlags::EXCL, Mode::RUSR).map(drop)
            }
        },
    )
}

#[cfg(target_os = "linux")]
pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file_linux_with(
        root,
        rel,
        reader,
        meta,
        default_open_tmpfile,
        link_tmpfile_into,
    )
}

#[cfg(not(target_os = "linux"))]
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
    let parent_fd = ensure_confined_dir(root, parent_rel)?;
    let previous_id = inspect_existing_leaf(&parent_fd, leaf)?;
    let target = UnixPublishTarget {
        parent_fd: &parent_fd,
        leaf,
        previous_id: previous_id.as_ref(),
        meta,
    };
    let current_id = stage_and_publish_in_private_dir(target, reader)?;
    Ok(WrittenFileOutcome {
        previous_id,
        current_id,
    })
}
