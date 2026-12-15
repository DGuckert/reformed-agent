//! Durable preservation of corrupt `auth.json` files before credential-save rebuilds.
//!
//! An unreadable file fails untouched. A valid JSON object with a malformed
//! section or duplicate key is refused because its sibling sections may remain
//! usable. An unparseable or non-object file is copied verbatim into a private
//! bounded slot (`<name>.corrupt`, then `.1`..`.7`) created exclusively and
//! synced before the store is rebuilt; if all 8 slots hold distinct data or the
//! copy fails, nothing is changed.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hermes_config::FileIdentity;
use hermes_core::secret_values::{json_error_at, register_credential_json};
use hermes_core::AgentError;
use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::AuthStore;

const MAX_CORRUPT_COPIES: usize = 8;
const CORRUPT_SUFFIX: &str = ".corrupt";
const CORRUPT_TEMP_MARKER: &str = ".corrupt.tmp-";

pub(super) static PRESERVE_ATTEMPT: AtomicU64 = AtomicU64::new(0);

/// Returns whether `name` is a preserved corrupt auth store or its staging file.
pub fn is_corrupt_auth_store_name(name: &str) -> bool {
    name == "auth.json.corrupt" || name.strip_prefix("auth.json.corrupt.").is_some_and(|tail| {
        tail.starts_with("tmp-")
            || matches!(tail.parse::<usize>(), Ok(slot) if (1..MAX_CORRUPT_COPIES).contains(&slot))
    })
}

fn slot_paths(target: &Path) -> (PathBuf, String, Vec<PathBuf>) {
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let base = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("auth.json")
        .to_string();
    let mut slots = Vec::with_capacity(MAX_CORRUPT_COPIES);
    slots.push(parent.join(format!("{base}{CORRUPT_SUFFIX}")));
    for idx in 1..MAX_CORRUPT_COPIES {
        slots.push(parent.join(format!("{base}{CORRUPT_SUFFIX}.{idx}")));
    }
    (parent, base, slots)
}

#[cfg(unix)]
fn open_slot_no_follow(slot: &Path) -> io::Result<Option<File>> {
    use std::os::unix::fs::OpenOptionsExt as _;
    match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(slot)
    {
        Ok(file) => Ok(Some(file)),
        Err(err) if matches!(err.raw_os_error(), Some(libc::ELOOP) | Some(libc::EMLINK)) => {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[cfg(windows)]
fn open_slot_no_follow(slot: &Path) -> io::Result<Option<File>> {
    use std::os::windows::fs::OpenOptionsExt as _;
    const GENERIC_READ: u32 = 0x8000_0000;
    const READ_CONTROL: u32 = 0x0002_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    let meta = fs::symlink_metadata(slot)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }
    fs::OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ | READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(slot)
        .map(Some)
}

#[cfg(unix)]
fn is_private_regular_file(_file: &File, meta: &fs::Metadata) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(meta.is_file() && meta.permissions().mode() & 0o7777 == 0o600)
}

#[cfg(windows)]
fn is_private_regular_file(file: &File, meta: &fs::Metadata) -> io::Result<bool> {
    use std::os::windows::fs::MetadataExt as _;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    Ok(meta.is_file()
        && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && hermes_config::owner_only::is_file_owner_only(file)?)
}

fn existing_slot_matches(
    slot: &Path,
    target_id: Option<FileIdentity>,
    bytes: &[u8],
) -> io::Result<bool> {
    let Some(mut file) = open_slot_no_follow(slot)? else {
        return Ok(false);
    };
    let meta = file.metadata()?;
    let opened_id = hermes_config::file_identity_from_file(&file);
    let identity_ok = opened_id.is_some_and(|id| {
        id.links == 1
            && target_id.is_none_or(|tid| !id.same_file(&tid))
            && hermes_config::file_identity_no_follow(slot).is_some_and(|cur| cur.same_file(&id))
    });
    if !meta.is_file()
        || meta.len() != bytes.len() as u64
        || !identity_ok
        || !is_private_regular_file(&file, &meta)?
    {
        return Ok(false);
    }
    let mut existing = Vec::with_capacity(bytes.len());
    (&mut file)
        .take((bytes.len() as u64).saturating_add(1))
        .read_to_end(&mut existing)?;
    let still_same_entry = opened_id.is_some_and(|id| {
        hermes_config::file_identity_no_follow(slot).is_some_and(|cur| cur.same_file(&id))
    });
    if existing == bytes && still_same_entry {
        #[cfg(unix)]
        file.sync_all()?;
        return Ok(true);
    }
    Ok(false)
}

fn create_private_staging_file(staged: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        hermes_config::owner_only::create_new(staged)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(staged)
    }
}

fn open_private_staging(parent: &Path, base: &str) -> io::Result<(PathBuf, File)> {
    loop {
        let attempt = PRESERVE_ATTEMPT.fetch_add(1, Ordering::Relaxed);
        let staged = parent.join(format!(
            "{base}{CORRUPT_TEMP_MARKER}{}-{attempt}",
            std::process::id()
        ));
        match create_private_staging_file(&staged) {
            Ok(file) => return Ok((staged, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
}

fn write_and_publish_slot(
    parent: &Path,
    base: &str,
    slot: &Path,
    bytes: &[u8],
) -> io::Result<PathBuf> {
    let (staged, mut file) = open_private_staging(parent, base)?;
    let published = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        // Exclusive hard link publishes the complete file without overwriting
        // an existing backup or following a symlink at `slot`.
        fs::hard_link(&staged, slot)
    })();
    drop(file);
    let cleaned = fs::remove_file(&staged);
    published.and(cleaned)?;
    #[cfg(unix)]
    File::open(parent)?.sync_all()?;
    Ok(slot.to_path_buf())
}

pub(super) fn preserve_corrupt_bytes(target: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let (parent, base, slots) = slot_paths(target);
    let target_id = hermes_config::file_identity_no_follow(target);
    let mut vacant = None;
    for slot in &slots {
        match existing_slot_matches(slot, target_id, bytes) {
            Ok(true) => {
                #[cfg(unix)]
                File::open(&parent)?.sync_all()?;
                return Ok(slot.clone());
            }
            Ok(false) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                vacant.get_or_insert_with(|| slot.clone());
            }
            Err(err) => return Err(err),
        }
    }
    let slot = vacant.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("all {MAX_CORRUPT_COPIES} corrupt auth backup slots are occupied"),
        )
    })?;
    write_and_publish_slot(&parent, &base, &slot, bytes)
}

fn deserialize_unique_providers<'de, D>(
    deserializer: D,
) -> Result<BTreeMap<String, Value>, D::Error>
where
    D: Deserializer<'de>,
{
    struct UniqueProvidersVisitor;

    impl<'de> Visitor<'de> for UniqueProvidersVisitor {
        type Value = BTreeMap<String, Value>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a providers map or null")
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(BTreeMap::new())
        }

        fn visit_map<A: MapAccess<'de>>(self, mut access: A) -> Result<Self::Value, A::Error> {
            let mut map = BTreeMap::new();
            while let Some((key, value)) = access.next_entry::<String, Value>()? {
                if map.insert(key, value).is_some() {
                    return Err(de::Error::custom("duplicate provider key"));
                }
            }
            Ok(map)
        }
    }

    deserializer.deserialize_any(UniqueProvidersVisitor)
}

#[derive(Deserialize)]
struct AuthStoreForSave {
    #[serde(default = "super::default_auth_store_version")]
    version: u32,
    #[serde(default, deserialize_with = "deserialize_unique_providers")]
    providers: BTreeMap<String, Value>,
    #[serde(default)]
    active_provider: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

fn parse_auth_object_bytes(path: &Path, slice: &[u8]) -> Result<AuthStore, AgentError> {
    serde_json::from_slice::<AuthStoreForSave>(slice)
        .map(|parsed| AuthStore {
            version: parsed.version,
            providers: parsed.providers,
            active_provider: parsed.active_provider,
            updated_at: parsed.updated_at,
        })
        .map_err(|e| {
            let at = json_error_at(&e);
            AgentError::Config(format!("parse {}: {at}", path.display()))
        })
}

fn io_read_err(path: &Path, err: io::Error) -> AgentError {
    AgentError::Io(format!("read {}: {err}", path.display()))
}

/// Loads `auth.json` before a credential save under the store lock.
///
/// Unparseable or non-object content is preserved to an exclusive private
/// backup copy before returning an empty store for rebuild. Valid JSON objects
/// with malformed fields, duplicate keys, or unreadable files fail untouched.
pub(super) fn load_auth_store_for_save(path: &Path) -> Result<AuthStore, AgentError> {
    let target =
        hermes_config::resolve_credential_link_target(path).map_err(|e| io_read_err(path, e))?;
    let bytes = match fs::read(&target) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(AuthStore::default()),
        Err(err) => return Err(io_read_err(path, err)),
    };
    let slice = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
    if slice.iter().all(u8::is_ascii_whitespace) {
        return Ok(AuthStore::default());
    }
    match serde_json::from_slice::<Value>(slice) {
        Ok(val @ Value::Object(_)) => {
            register_credential_json("auth", &val);
            parse_auth_object_bytes(path, slice)
        }
        _ => {
            let preserved = preserve_corrupt_bytes(&target, &bytes).map_err(|err| {
                AgentError::Io(format!("cannot preserve corrupt {}: {err}", path.display()))
            })?;
            tracing::warn!(
                backup = %preserved.display(),
                "auth store is invalid; preserved original bytes before rebuilding"
            );
            Ok(AuthStore::default())
        }
    }
}
