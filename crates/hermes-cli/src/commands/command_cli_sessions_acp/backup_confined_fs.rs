use std::io::{self, ErrorKind, Read};
use std::path::{Component, Path};

#[cfg(unix)]
#[path = "backup_confined_fs_unix.rs"]
mod imp;

#[cfg(windows)]
#[path = "backup_confined_fs_win.rs"]
mod imp;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RestoredFileId {
    pub(super) volume: u64,
    pub(super) file_id: u128,
}

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct RestoredFileMeta {
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) restrict_secret: bool,
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) mode: Option<u32>,
    pub(super) mtime: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WrittenFileOutcome {
    pub(super) previous_id: Option<RestoredFileId>,
    pub(super) current_id: RestoredFileId,
}

#[derive(Debug)]
pub(super) enum ConfinedFsError {
    SymlinkRefused,
    CreateDir(io::Error),
    Extract(io::Error),
}

pub(super) fn confined_fs_error_to_agent(err: ConfinedFsError) -> hermes_core::AgentError {
    match err {
        ConfinedFsError::SymlinkRefused => hermes_core::AgentError::Io(
            "Extract error: refused symlink target during backup restore".to_string(),
        ),
        ConfinedFsError::CreateDir(io_err) => {
            hermes_core::AgentError::Io(format!("Create dir error: {io_err}"))
        }
        ConfinedFsError::Extract(io_err) => {
            hermes_core::AgentError::Io(format!("Extract error: {io_err}"))
        }
    }
}

fn validate_confined_rel(rel: &Path) -> Result<(), ConfinedFsError> {
    if rel
        .components()
        .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(ConfinedFsError::CreateDir(io::Error::new(
            ErrorKind::InvalidInput,
            "confined relative path contains non-normal component",
        )));
    }
    Ok(())
}

#[cfg(all(test, unix))]
pub(super) fn publish_verified_stage_entry(
    stage_fd: &std::os::fd::OwnedFd,
    entry_name: &std::ffi::OsStr,
    parent_fd: &std::os::fd::OwnedFd,
    leaf: &std::ffi::OsStr,
    expected: &RestoredFileId,
    replace_existing: bool,
) -> Result<(), ConfinedFsError> {
    imp::publish_verified_stage_entry(
        stage_fd,
        entry_name,
        parent_fd,
        leaf,
        expected,
        replace_existing,
    )
}

#[cfg(all(test, unix))]
pub(super) fn publish_new_leaf(
    renamed: Result<(), rustix::io::Errno>,
    stage_fd: &std::os::fd::OwnedFd,
    entry_name: &std::ffi::OsStr,
    parent_fd: &std::os::fd::OwnedFd,
    leaf: &std::ffi::OsStr,
) -> Result<(), ConfinedFsError> {
    imp::publish_new_leaf(renamed, stage_fd, entry_name, parent_fd, leaf)
}

#[cfg(all(test, unix))]
pub(super) fn publish_in_opened_stage_dir(
    stage_fd: &std::os::fd::OwnedFd,
    entry_name: &std::ffi::OsStr,
    parent_fd: &std::os::fd::OwnedFd,
    leaf: &std::ffi::OsStr,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<RestoredFileId, ConfinedFsError> {
    imp::publish_in_opened_stage_dir(stage_fd, entry_name, parent_fd, leaf, reader, meta)
}

#[cfg(all(test, target_os = "linux"))]
pub(super) fn write_confined_file_with_tmpfile_hooks(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
    open_tmpfile_err: Option<rustix::io::Errno>,
    link_err: Option<rustix::io::Errno>,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    validate_confined_rel(rel)?;
    imp::write_confined_file_with_tmpfile_hooks(
        root,
        rel,
        reader,
        meta,
        open_tmpfile_err,
        link_err,
    )
}

pub(super) fn checked_mtime(secs: u64) -> Result<std::time::SystemTime, ConfinedFsError> {
    std::time::UNIX_EPOCH
        .checked_add(std::time::Duration::from_secs(secs))
        .ok_or_else(|| {
            ConfinedFsError::Extract(io::Error::new(
                ErrorKind::InvalidInput,
                "backup archive mtime out of representable range",
            ))
        })
}

pub(super) fn ensure_confined_dir(root: &Path, rel: &Path) -> Result<(), ConfinedFsError> {
    validate_confined_rel(rel)?;
    imp::ensure_confined_dir(root, rel).map(|_| ())
}

pub(super) fn write_confined_file(
    root: &Path,
    rel: &Path,
    reader: &mut dyn Read,
    meta: RestoredFileMeta,
) -> Result<WrittenFileOutcome, ConfinedFsError> {
    validate_confined_rel(rel)?;
    imp::write_confined_file(root, rel, reader, meta)
}
