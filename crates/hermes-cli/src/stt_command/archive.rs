//! Taking the pinned members out of a verified engine archive.

use std::io::Read;
use std::path::{Component, Path};

use hermes_core::AgentError;
use hermes_tools::tools::transcription_local::pins::{Archive, Runtime};
use sha2::{Digest, Sha256};

use super::failed;

fn refuse(rt: &Runtime, why: impl std::fmt::Display) -> AgentError {
    failed(format!("Refusing {}: {why}", rt.archive.file))
}

fn damaged(rt: &Runtime, e: impl std::fmt::Display) -> AgentError {
    refuse(rt, format!("it is damaged ({e})"))
}

/// One archive entry as its header describes it.
struct Entry<'a> {
    path: &'a str,
    is_file: bool,
    size: u64,
}

/// Writes `entry` into `into` when it is a pinned member that matches its pin; skips it
/// when it is not pinned. `found` marks the members already taken.
fn take_member(
    rt: &Runtime,
    into: &Path,
    found: &mut [bool],
    entry: Entry<'_>,
    reader: &mut dyn Read,
) -> Result<(), AgentError> {
    let path = entry.path;
    if Path::new(path)
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err(refuse(
            rt,
            format!("it holds an entry with an unsafe path {path:?}"),
        ));
    }
    let Some(index) = rt.members.iter().position(|m| m.path == path) else {
        return Ok(());
    };
    let member = &rt.members[index];
    if !entry.is_file || found[index] || entry.size != member.size {
        return Err(refuse(
            rt,
            format!(
                "its entry {path:?} is not the one regular file of {} bytes pinned there",
                member.size
            ),
        ));
    }
    found[index] = true;
    // The archive matched its pinned SHA-256 and each entry's reader stops at its
    // recorded size, so this reads at most the pinned size.
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|e| damaged(rt, e))?;
    let actual = hex::encode(Sha256::digest(&bytes));
    if actual != member.sha256 {
        return Err(refuse(
            rt,
            format!(
                "{path} has SHA-256 {actual}, not the pinned {}",
                member.sha256
            ),
        ));
    }
    let dest = into.join(member.name);
    std::fs::write(&dest, &bytes)
        .map_err(|e| failed(format!("cannot write {} ({e})", dest.display())))
}

/// Copies each pinned member of `archive` into `into` under its installed name once its
/// size and SHA-256 match, and makes them executable only when all have. Unpinned
/// entries are skipped; an entry with an absolute or `..` path, or a pinned path that
/// is a link, a folder, the wrong size or a duplicate, refuses the whole archive.
pub(super) fn extract(rt: &Runtime, archive: &Path, into: &Path) -> Result<(), AgentError> {
    let file = std::fs::File::open(archive).map_err(|e| damaged(rt, e))?;
    let mut found = vec![false; rt.members.len()];
    let mut take = |path: &str, is_file: bool, size: u64, reader: &mut dyn Read| {
        let entry = Entry {
            path,
            is_file,
            size,
        };
        take_member(rt, into, &mut found, entry, reader)
    };
    match rt.kind {
        Archive::Zip => {
            let mut zip = zip::ZipArchive::new(file).map_err(|e| damaged(rt, e))?;
            if zip.has_duplicate_names() {
                return Err(refuse(rt, "it names an entry twice"));
            }
            for index in 0..zip.len() {
                let mut entry = zip.by_index(index).map_err(|e| damaged(rt, e))?;
                let path = entry.name().map_err(|e| damaged(rt, e))?.to_string();
                let (is_file, size) = (entry.is_file(), entry.size());
                take(&path, is_file, size, &mut entry)?;
            }
        }
        Archive::TarGz => {
            let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
            for entry in tar.entries().map_err(|e| damaged(rt, e))? {
                let mut entry = entry.map_err(|e| damaged(rt, e))?;
                let path = String::from_utf8_lossy(&entry.path_bytes()).into_owned();
                let is_file = entry.header().entry_type().is_file();
                let size = entry.size();
                take(&path, is_file, size, &mut entry)?;
            }
        }
    }
    if let Some((member, _)) = rt.members.iter().zip(&found).find(|(_, found)| !**found) {
        return Err(refuse(rt, format!("it has no {}", member.path)));
    }
    #[cfg(unix)]
    for member in rt.members {
        use std::os::unix::fs::PermissionsExt;
        let path = into.join(member.name);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| failed(format!("cannot make {} executable ({e})", path.display())))?;
    }
    Ok(())
}
