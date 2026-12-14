use std::collections::{BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use hermes_agent::memory_manager::MemoryProviderPlugin;
use hermes_agent::memory_plugins::{
    byterover::ByteRoverPlugin, contextlattice::ContextLatticeMemoryPlugin,
    hindsight::HindsightPlugin, holographic::HolographicMemoryPlugin, honcho::HonchoMemoryPlugin,
    mem0::Mem0MemoryPlugin, openviking::OpenVikingMemoryPlugin, retaindb::RetainDbMemoryPlugin,
    supermemory::SupermemoryMemoryPlugin,
};

#[path = "backup_archive_paths.rs"]
mod archive_paths;
#[path = "backup_confined_fs.rs"]
mod confined_fs;

use archive_paths::{
    declared_backup_prefix, format_archive_path_for_display, parse_archive_member,
    resolve_declared_external_backup_entry, ArchiveScope, ParsedArchiveMember,
    CLI_BACKUP_HERMES_PREFIX,
};
#[cfg(test)]
pub(super) use archive_paths::{safe_relative_archive_path, CLI_BACKUP_EXTERNAL_PREFIX};
use confined_fs::{
    confined_fs_error_to_agent, ensure_confined_dir, write_confined_file, RestoredFileId,
    RestoredFileMeta,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RestoreReport {
    pub(super) restored: usize,
    pub(super) restored_external: usize,
    pub(super) skipped_external: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolvedRestorePlan {
    pub(super) root: PathBuf,
    pub(super) confined_rel: PathBuf,
    pub(super) target: PathBuf,
    pub(super) is_external: bool,
}

/// Resolved home-directory subtrees and single files that `external/` archive members may write to.
/// Built from installed memory providers' `backup_paths()` before any member is unpacked,
/// so archive contents cannot widen the allowed roots.
#[derive(Debug, Clone)]
pub(super) struct ExternalRestoreRoots {
    home: Option<PathBuf>,
    hermes: Option<PathBuf>,
    dir_roots: BTreeSet<PathBuf>,
    file_roots: BTreeSet<PathBuf>,
}

fn is_declared_single_file(resolved: &Path) -> bool {
    match std::fs::symlink_metadata(resolved) {
        Ok(meta) => meta.is_file(),
        Err(_) => resolved.extension().is_some(),
    }
}

impl ExternalRestoreRoots {
    pub(super) fn from_declared_paths(
        home_dir: &Path,
        hermes_dir: &Path,
        declared_paths: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let Ok(Some(home_resolved)) = resolve_existing_prefix_io(home_dir) else {
            return Self::empty();
        };
        let Ok(Some(hermes_resolved)) = resolve_existing_prefix_io(hermes_dir) else {
            return Self::empty();
        };
        let mut dir_roots = BTreeSet::new();
        let mut file_roots = BTreeSet::new();
        for declared in declared_paths {
            if !declared.is_absolute() {
                continue;
            }
            let Ok(Some(resolved)) = resolve_existing_prefix_io(&declared) else {
                continue;
            };
            // Strictly under home (never home itself) and never inside HERMES_HOME.
            if !resolved.starts_with(&home_resolved)
                || resolved == home_resolved
                || resolved.starts_with(&hermes_resolved)
            {
                continue;
            }
            if is_declared_single_file(&resolved) {
                file_roots.insert(resolved);
            } else {
                dir_roots.insert(resolved);
            }
        }
        Self {
            home: Some(home_resolved),
            hermes: Some(hermes_resolved),
            dir_roots,
            file_roots,
        }
    }

    fn empty() -> Self {
        Self {
            home: None,
            hermes: None,
            dir_roots: BTreeSet::new(),
            file_roots: BTreeSet::new(),
        }
    }

    fn resolve_plan(
        &self,
        rel: &Path,
        is_dir: bool,
    ) -> std::io::Result<Option<ResolvedRestorePlan>> {
        let (Some(home), Some(hermes)) = (self.home.as_deref(), self.hermes.as_deref()) else {
            return Ok(None);
        };
        let Some(target) = resolve_confined_target_io(home, rel)? else {
            return Ok(None);
        };
        let allowed = self.dir_roots.iter().any(|root| target.starts_with(root))
            || (!is_dir && self.file_roots.contains(&target));
        if target.starts_with(hermes) || !allowed {
            return Ok(None);
        }
        let confined_rel = target
            .strip_prefix(home)
            .expect("resolved external target stays under home")
            .to_path_buf();
        Ok(Some(ResolvedRestorePlan {
            root: home.to_path_buf(),
            confined_rel,
            target,
            is_external: true,
        }))
    }

    /// Resolve `external/<rel>` at its actual destination folder and verify it stays strictly
    /// under both `home` and an installed memory provider's declared `backup_paths()` root,
    /// never inside `HERMES_HOME`, and never landing on an existing symlink leaf.
    #[cfg(test)]
    pub(super) fn resolve(&self, rel: &Path, is_dir: bool) -> Option<PathBuf> {
        self.resolve_plan(rel, is_dir)
            .ok()
            .flatten()
            .map(|plan| plan.target)
    }
}

pub(super) fn backup_secret_like_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    matches!(name, ".env" | "auth.json" | "state.db")
        || path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| matches!(ext, "env" | "json" | "conf"))
}

/// Resolve symlinks along the deepest existing ancestor of `path` and re-attach the
/// non-existent tail. Returns `Ok(None)` on dangling symlinks or unrooted paths,
/// and propagates genuine filesystem errors such as `NotADirectory` or `PermissionDenied`.
pub(super) fn resolve_existing_prefix_io(path: &Path) -> std::io::Result<Option<PathBuf>> {
    let mut suffix = Vec::new();
    let mut cursor = path;
    loop {
        match std::fs::canonicalize(cursor) {
            Ok(mut resolved) => {
                for part in suffix.into_iter().rev() {
                    resolved.push(part);
                }
                return Ok(Some(resolved));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                if std::fs::symlink_metadata(cursor).is_ok() {
                    return Ok(None);
                }
                let (Some(name), Some(parent)) = (cursor.file_name(), cursor.parent()) else {
                    return Ok(None);
                };
                suffix.push(name.to_os_string());
                cursor = parent;
            }
            Err(err) => return Err(err),
        }
    }
}

fn resolve_confined_target_io(
    root_resolved: &Path,
    rel: &Path,
) -> std::io::Result<Option<PathBuf>> {
    let candidate = root_resolved.join(rel);
    let Some(leaf) = candidate.file_name() else {
        return Ok(None);
    };
    let parent_raw = candidate.parent().unwrap_or(root_resolved);
    let Some(parent) = resolve_existing_prefix_io(parent_raw)? else {
        return Ok(None);
    };
    let resolved = parent.join(leaf);
    match std::fs::symlink_metadata(&resolved) {
        Ok(meta) if meta.file_type().is_symlink() => return Ok(None),
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    Ok((resolved.starts_with(root_resolved) && resolved != root_resolved).then_some(resolved))
}

pub(super) fn backup_collect_regular_files(base: &Path) -> Vec<PathBuf> {
    let Ok(meta) = std::fs::symlink_metadata(base) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() {
        return Vec::new();
    }
    if meta.is_file() {
        return vec![base.to_path_buf()];
    }
    if !meta.is_dir() {
        return Vec::new();
    }

    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return files;
    };
    for (path, meta) in entries.flatten().filter_map(|entry| {
        let path = entry.path();
        std::fs::symlink_metadata(&path)
            .ok()
            .map(|meta| (path, meta))
    }) {
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            files.extend(backup_collect_regular_files(&path));
        } else if meta.is_file() {
            files.push(path);
        }
    }
    files
}

/// Archives `hermes_dir` as `hermes/`, leaving out `state-snapshots`: up to 20 local copies of
/// the home's state that `/backup snapshot` keeps, which would make each archive about 20 times
/// larger, and the archive is itself a copy of that state.
pub(super) fn append_home<W: std::io::Write>(
    tar: &mut tar::Builder<W>,
    hermes_dir: &Path,
) -> std::io::Result<()> {
    tar.append_dir(CLI_BACKUP_HERMES_PREFIX, hermes_dir)?;
    for entry in std::fs::read_dir(hermes_dir)? {
        let entry = entry?;
        if entry.file_name() == "state-snapshots" {
            continue;
        }
        let name = Path::new(CLI_BACKUP_HERMES_PREFIX).join(entry.file_name());
        match entry.path().is_dir() {
            true => tar.append_dir_all(&name, entry.path())?,
            false => tar.append_path_with_name(entry.path(), &name)?,
        }
    }
    Ok(())
}

/// Collect `backup_paths()` from every bundled memory provider installed in this binary,
/// not only currently active ones, so a fresh-machine import can still restore declared paths.
pub(super) fn installed_memory_provider_backup_paths() -> Vec<PathBuf> {
    let providers: [&dyn MemoryProviderPlugin; 9] = [
        &HonchoMemoryPlugin::new(),
        &ContextLatticeMemoryPlugin::new(),
        &HindsightPlugin::new(),
        &RetainDbMemoryPlugin::new(),
        &OpenVikingMemoryPlugin::new(),
        &ByteRoverPlugin::new(),
        &Mem0MemoryPlugin::new(),
        &SupermemoryMemoryPlugin::new(),
        &HolographicMemoryPlugin::new(),
    ];
    providers
        .into_iter()
        .flat_map(|provider| provider.backup_paths())
        .collect()
}

pub(super) fn collect_memory_provider_external_backup_files(
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let declared_paths: Vec<PathBuf> = hermes_agent::memory_plugins::discover_available_providers()
        .into_iter()
        .flat_map(|provider| provider.backup_paths())
        .collect();
    #[cfg(all(test, windows))]
    let declared_paths = rebase_on_account_home(declared_paths, home_dir);
    collect_external_backup_files_from_paths(declared_paths, hermes_dir, home_dir)
}

// Windows resolves the account's known folder independently of the
// test's HOME. Rebase provider declarations before any file lookup.
#[cfg(all(test, windows))]
fn rebase_on_account_home(paths: Vec<PathBuf>, home_dir: &Path) -> Vec<PathBuf> {
    paths
        .into_iter()
        .filter_map(|path| Some(home_dir.join(path.strip_prefix(dirs::home_dir()?).ok()?)))
        .collect()
}

#[cfg(test)]
pub(super) fn resolve_external_backup_entry(
    file: &Path,
    home_resolved: &Path,
    seen: &mut HashSet<PathBuf>,
) -> Option<(PathBuf, PathBuf)> {
    let file_resolved = file.canonicalize().ok()?;
    if !seen.insert(file_resolved.clone()) {
        return None;
    }
    let rel_to_home = file_resolved.strip_prefix(home_resolved).ok()?;
    let mut archive_path = PathBuf::from(CLI_BACKUP_EXTERNAL_PREFIX);
    archive_path.push(rel_to_home);
    Some((file_resolved, archive_path))
}

pub(super) fn collect_external_backup_files_from_paths(
    declared_paths: impl IntoIterator<Item = PathBuf>,
    hermes_dir: &Path,
    home_dir: &Path,
) -> Vec<(PathBuf, PathBuf)> {
    let Ok(home_resolved) = home_dir.canonicalize() else {
        return Vec::new();
    };
    let Ok(Some(hermes_resolved)) = resolve_existing_prefix_io(hermes_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for declared in declared_paths {
        let Some(declared_rel) =
            declared_backup_prefix(&declared, home_dir, &home_resolved, &hermes_resolved)
        else {
            continue;
        };
        let Ok(resolved) = declared.canonicalize() else {
            continue;
        };
        if !resolved.starts_with(&home_resolved)
            || resolved == home_resolved
            || resolved.starts_with(&hermes_resolved)
        {
            continue;
        }
        for file in backup_collect_regular_files(&resolved) {
            if let Some(entry) = resolve_declared_external_backup_entry(
                &file,
                &resolved,
                &declared_rel,
                &home_resolved,
                &hermes_resolved,
                &mut seen,
            ) {
                out.push(entry);
            }
        }
    }

    out
}

fn is_admissions_member(path: &Path) -> bool {
    path.to_str()
        .is_some_and(hermes_desktop_gateway::chat::is_admissions_file)
}

fn resolve_parsed_member_plan(
    parsed: &ParsedArchiveMember,
    hermes_resolved: &Path,
    external_roots: &ExternalRestoreRoots,
    is_dir: bool,
) -> std::io::Result<Option<ResolvedRestorePlan>> {
    match parsed.scope {
        ArchiveScope::External => external_roots.resolve_plan(&parsed.rel, is_dir),
        ArchiveScope::Hermes => {
            if is_admissions_member(&parsed.rel) {
                return Ok(None);
            }
            let Some(target) = resolve_confined_target_io(hermes_resolved, &parsed.rel)? else {
                return Ok(None);
            };
            let confined_rel = target
                .strip_prefix(hermes_resolved)
                .expect("resolved hermes target stays under hermes_dir")
                .to_path_buf();
            Ok(Some(ResolvedRestorePlan {
                root: hermes_resolved.to_path_buf(),
                confined_rel,
                target,
                is_external: false,
            }))
        }
    }
}

#[cfg(test)]
pub(super) fn restore_archive_entry_target(
    member: &Path,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    is_dir: bool,
) -> Option<(PathBuf, bool)> {
    let parsed = parse_archive_member(member)?;
    let hermes_resolved = resolve_existing_prefix_io(hermes_dir).ok().flatten()?;
    let plan = resolve_parsed_member_plan(&parsed, &hermes_resolved, external_roots, is_dir)
        .ok()
        .flatten()?;
    Some((plan.target, plan.is_external))
}

fn create_dir_err(err: std::io::Error) -> hermes_core::AgentError {
    hermes_core::AgentError::Io(format!("Create dir error: {err}"))
}

fn archive_io_err(err: std::io::Error) -> hermes_core::AgentError {
    hermes_core::AgentError::Io(format!("Archive entry error: {err}"))
}

fn record_skipped_external(
    parsed: &ParsedArchiveMember,
    is_dir: bool,
    skipped_seen: &mut HashSet<PathBuf>,
    report: &mut RestoreReport,
) {
    if !is_dir
        && parsed.scope == ArchiveScope::External
        && skipped_seen.insert(parsed.normalized.clone())
    {
        report
            .skipped_external
            .push(format_archive_path_for_display(&parsed.normalized));
    }
}

fn record_restored_file(
    outcome: confined_fs::WrittenFileOutcome,
    is_external: bool,
    restored_targets: &mut HashSet<RestoredFileId>,
    report: &mut RestoreReport,
) {
    let already_counted = outcome
        .previous_id
        .as_ref()
        .is_some_and(|prev| restored_targets.remove(prev));
    let inserted = restored_targets.insert(outcome.current_id);
    if !already_counted && inserted {
        report.restored += 1;
        if is_external {
            report.restored_external += 1;
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct RestoreLimits {
    pub(super) max_entries: usize,
    pub(super) max_entry_bytes: u64,
    pub(super) max_total_bytes: u64,
}

const DEFAULT_RESTORE_LIMITS: RestoreLimits = RestoreLimits {
    max_entries: 100_000,
    max_entry_bytes: 256 * 1024 * 1024,
    max_total_bytes: 1024 * 1024 * 1024,
};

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
    archive: &mut tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
) -> Result<RestoreReport, hermes_core::AgentError> {
    restore_backup_archive_with_limits(archive, hermes_dir, external_roots, DEFAULT_RESTORE_LIMITS)
}

pub(super) fn restore_backup_archive_with_limits(
    archive: &mut tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
    hermes_dir: &Path,
    external_roots: &ExternalRestoreRoots,
    limits: RestoreLimits,
) -> Result<RestoreReport, hermes_core::AgentError> {
    std::fs::create_dir_all(hermes_dir).map_err(create_dir_err)?;
    let hermes_resolved = hermes_dir.canonicalize().map_err(create_dir_err)?;
    let mut report = RestoreReport::default();
    let mut restored_targets: HashSet<RestoredFileId> = HashSet::new();
    let mut skipped_seen: HashSet<PathBuf> = HashSet::new();
    let mut entry_count: usize = 0;
    let mut total_bytes: u64 = 0;

    for entry in archive.entries().map_err(archive_io_err)? {
        entry_count += 1;
        if entry_count > limits.max_entries {
            return Err(hermes_core::AgentError::Io(
                "Archive entry error: backup archive exceeds maximum entry count".into(),
            ));
        }
        let mut entry = entry.map_err(archive_io_err)?;
        let entry_path = entry.path().map_err(archive_io_err)?.into_owned();
        let entry_type = entry.header().entry_type();
        let is_dir = entry_type.is_dir();
        if !is_dir && !entry_type.is_file() {
            continue;
        }
        let Some(parsed) = parse_archive_member(&entry_path) else {
            continue;
        };
        let Some(plan) =
            resolve_parsed_member_plan(&parsed, &hermes_resolved, external_roots, is_dir)
                .map_err(create_dir_err)?
        else {
            record_skipped_external(&parsed, is_dir, &mut skipped_seen, &mut report);
            continue;
        };
        if is_dir {
            ensure_confined_dir(&plan.root, &plan.confined_rel)
                .map_err(confined_fs_error_to_agent)?;
            continue;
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
    }

    Ok(report)
}

pub(super) fn restore_backup_archive(
    archive: &mut tar::Archive<flate2::read::GzDecoder<std::fs::File>>,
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

#[cfg(test)]
#[path = "backup_external_restore_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "backup_external_restore_hardening_tests.rs"]
mod hardening_tests;

#[cfg(test)]
#[path = "backup_external_restore_staging_tests.rs"]
mod staging_tests;
#[cfg(all(test, unix))]
#[path = "backup_external_restore_unix_staging_tests.rs"]
mod unix_staging_tests;
