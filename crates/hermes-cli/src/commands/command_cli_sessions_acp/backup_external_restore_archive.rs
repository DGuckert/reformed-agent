#[derive(Debug, Clone, Copy)]
pub(super) struct RestoreLimits {
    pub(super) max_entries: usize,
    pub(super) max_entry_bytes: u64,
    pub(super) max_total_bytes: u64,
}

const DEFAULT_RESTORE_LIMITS: RestoreLimits = RestoreLimits {
    max_entries: 10_000,
    max_entry_bytes: 64 * 1024 * 1024,
    max_total_bytes: 512 * 1024 * 1024,
};

type BackupReader = flate2::read::GzDecoder<std::fs::File>;

fn visit_backup_entries<R: std::io::Read>(
    archive: &mut tar::Archive<R>,
    limits: RestoreLimits,
    mut visit: impl FnMut(tar::Entry<'_, R>) -> Result<(), hermes_core::AgentError>,
) -> Result<(), hermes_core::AgentError> {
    let mut remaining = limits.max_total_bytes;
    for (index, entry) in archive.entries().map_err(archive_io_err)?.enumerate() {
        if index >= limits.max_entries {
            return Err(hermes_core::AgentError::Io(
                "Archive entry error: backup archive exceeds maximum entry count".into(),
            ));
        }
        let entry = entry.map_err(archive_io_err)?;
        // Use the effective size, including PAX metadata, even for skipped files.
        if entry.size() > limits.max_entry_bytes {
            return Err(hermes_core::AgentError::Io(
                "backup archive entry exceeds uncompressed size limit".into(),
            ));
        }
        remaining = remaining.checked_sub(entry.size()).ok_or_else(|| {
            hermes_core::AgentError::Io(
                "backup archive exceeds cumulative uncompressed size limit".into(),
            )
        })?;
        visit(entry)?;
    }
    Ok(())
}

/// Copy only the compressed bytes read during preflight. A concurrent edit
/// to the input cannot change the second pass or invalidate its budget.
fn checked_backup(
    archive: tar::Archive<BackupReader>,
    limits: RestoreLimits,
) -> Result<tar::Archive<BackupReader>, hermes_core::AgentError> {
    use std::io::{Read, Seek, Write};

    fn with_context<T>(step: &str, result: std::io::Result<T>) -> std::io::Result<T> {
        result.map_err(|e| std::io::Error::new(e.kind(), format!("{step}: {e}")))
    }

    struct Snapshot<'a> {
        source: std::fs::File,
        copy: &'a mut std::fs::File,
    }

    impl Read for Snapshot<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.source.read(buf)?;
            with_context("Write backup snapshot", self.copy.write_all(&buf[..n]))?;
            Ok(n)
        }
    }

    let mut source = archive.into_inner().into_inner();
    with_context("Rewind backup", source.rewind())?;
    let mut copy = with_context("Create backup snapshot", tempfile::tempfile())?;
    let reader = Snapshot {
        source,
        copy: &mut copy,
    };
    let mut check = tar::Archive::new(flate2::read::GzDecoder::new(reader));
    // Decode every name before the first write, including names Windows cannot represent.
    visit_backup_entries(&mut check, limits, |entry| {
        entry.path().map(drop).map_err(archive_io_err)
    })?;
    drop(check);
    with_context("Rewind backup snapshot", copy.rewind())?;
    Ok(tar::Archive::new(BackupReader::new(copy)))
}

struct LimitedRestoreReader<'a, R> {
    inner: &'a mut R,
    entry_bytes: u64,
    total_bytes: &'a mut u64,
    limits: RestoreLimits,
}

impl<R: std::io::Read> std::io::Read for LimitedRestoreReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.entry_bytes = self.entry_bytes.saturating_add(n as u64);
        *self.total_bytes = self.total_bytes.saturating_add(n as u64);
        if self.entry_bytes > self.limits.max_entry_bytes {
            return Err(std::io::Error::other(
                "backup archive entry exceeds uncompressed size limit",
            ));
        }
        if *self.total_bytes > self.limits.max_total_bytes {
            return Err(std::io::Error::other(
                "backup archive exceeds cumulative uncompressed size limit",
            ));
        }
        Ok(n)
    }
}

pub(super) fn restore_backup_archive_with_roots(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
) -> Result<RestoreReport, hermes_core::AgentError> {
    restore_backup_archive_with_limits(archive, hermes_dir, external_roots, DEFAULT_RESTORE_LIMITS)
}

pub(super) fn restore_backup_archive_with_limits(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
) -> Result<RestoreReport, hermes_core::AgentError> {
    let archive = checked_backup(archive, limits)?;
    restore_checked_backup(archive, hermes_dir, external_roots, limits)
}

fn restore_checked_backup(
    mut archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
) -> Result<RestoreReport, hermes_core::AgentError> {
    std::fs::create_dir_all(hermes_dir).map_err(create_dir_err)?;
    let hermes_resolved = hermes_dir.canonicalize().map_err(create_dir_err)?;
    let mut report = RestoreReport::default();
    let mut restored_targets: HashSet<RestoredFileId> = HashSet::new();
    let mut skipped_seen: HashSet<PathBuf> = HashSet::new();
    let mut total_bytes: u64 = 0;

    visit_backup_entries(&mut archive, limits, |mut entry| {
        let entry_path = entry.path().map_err(archive_io_err)?.into_owned();
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        if !is_dir && !entry_type.is_file() {
            return Ok(());
        }
        let Some(parsed) = parse_archive_member(&entry_path) else {
            return Ok(());
        };
        let Some(plan) =
            resolve_parsed_member_plan(&parsed, &hermes_resolved, external_roots, is_dir)
                .map_err(create_dir_err)?
        else {
            record_skipped_external(&parsed, is_dir, &mut skipped_seen, &mut report);
            return Ok(());
        };
        if is_dir {
            ensure_confined_dir(&plan.root, &plan.confined_rel)
                .map_err(confined_fs_error_to_agent)?;
            return Ok(());
        }
        let meta = RestoredFileMeta {
            restrict_secret: backup_secret_like_file(&plan.target),
            mode: entry.header().mode().ok(),
            mtime: entry.header().mtime().ok().filter(|secs| *secs > 0),
        };
        let mut bounded = LimitedRestoreReader {
            inner: &mut entry,
            entry_bytes: 0,
            total_bytes: &mut total_bytes,
            limits,
        };
        let outcome = write_confined_file(&plan.root, &plan.confined_rel, &mut bounded, meta)
            .map_err(confined_fs_error_to_agent)?;
        record_restored_file(
            outcome,
            plan.is_external,
            &mut restored_targets,
            &mut report,
        );
        Ok(())
    })?;

    Ok(report)
}

pub(super) fn restore_backup_archive(
    archive: tar::Archive<BackupReader>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Result<RestoreReport, hermes_core::AgentError> {
    let declared_paths = installed_memory_provider_backup_paths();
    #[cfg(all(test, windows))]
    let declared_paths = rebase_on_account_home(declared_paths, home_dir);
    let external_roots =
        ExternalRestoreRoots::from_declared_paths(home_dir, hermes_dir, declared_paths);
    restore_backup_archive_with_roots(archive, hermes_dir, &external_roots)
}
