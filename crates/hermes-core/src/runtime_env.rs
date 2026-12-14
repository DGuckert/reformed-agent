//! Poison-safe in-process environment override store.
//!
//! Calling `std::env::set_var` or `std::env::remove_var` in a multi-threaded
//! process is undefined behaviour on POSIX and `unsafe` in Rust 2024. Production
//! code stores runtime overrides here instead, falling back to `std::env::var_os`
//! when a key has no in-process override.

use std::collections::HashMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

#[derive(Clone, Debug, PartialEq, Eq)]
struct OverrideEntry {
    value: Option<OsString>,
    version: u64,
}

type OverrideMap = HashMap<OsString, OverrideEntry>;

static OVERRIDES: OnceLock<RwLock<OverrideMap>> = OnceLock::new();
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

fn store() -> &'static RwLock<OverrideMap> {
    OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn next_version() -> u64 {
    NEXT_VERSION.fetch_add(1, Ordering::Relaxed)
}

fn normalize_key(key: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let wide: Vec<u16> = key
            .encode_wide()
            .map(|u| {
                if (u16::from(b'a')..=u16::from(b'z')).contains(&u) {
                    u - 32
                } else {
                    u
                }
            })
            .collect();
        OsString::from_wide(&wide)
    }
    #[cfg(not(windows))]
    {
        key.to_os_string()
    }
}

/// Reads `key` from the in-process override store first, falling back to `std::env::var_os`.
/// A tombstone (`None`) returns `None` even if the process environment has `key`.
#[must_use]
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    let raw = key.as_ref();
    let norm = normalize_key(raw);
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.get(&norm) {
        return entry.value.clone();
    }
    drop(guard);
    std::env::var_os(raw)
}

/// Reads `key` as UTF-8 from the in-process override store first, falling back to `std::env::var`.
pub fn var(key: impl AsRef<OsStr>) -> Result<String, VarError> {
    match var_os(key) {
        Some(val) => val.into_string().map_err(VarError::NotUnicode),
        None => Err(VarError::NotPresent),
    }
}

/// Sets an in-process override for `key` without mutating the OS process environment.
pub fn set(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let entry = OverrideEntry {
        value: Some(value.as_ref().to_os_string()),
        version: next_version(),
    };
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(norm, entry);
}

/// Records a removal tombstone for `key` so subsequent [`var`] / [`var_os`] calls see it as absent.
pub fn remove(key: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let entry = OverrideEntry {
        value: None,
        version: next_version(),
    };
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(norm, entry);
}

/// Clears any in-process override or tombstone for `key`, restoring pass-through to `std::env`.
pub fn clear_override(key: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.remove(&norm);
}

/// Atomically sets `key` to `value` if it is currently absent or blank (whitespace-only).
/// Returns `true` if the override was written.
pub fn set_if_blank(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> bool {
    let raw = key.as_ref();
    let norm = normalize_key(raw);
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    let current = match guard.get(&norm) {
        Some(entry) => entry.value.clone(),
        None => std::env::var_os(raw),
    };
    let is_blank = current
        .as_deref()
        .and_then(OsStr::to_str)
        .is_none_or(|s| s.trim().is_empty());
    if is_blank {
        guard.insert(
            norm,
            OverrideEntry {
                value: Some(value.as_ref().to_os_string()),
                version: next_version(),
            },
        );
        true
    } else {
        false
    }
}

/// Returns child-process environment deltas restricted strictly to `allowed_keys`.
///
/// Only keys explicitly named in `allowed_keys` that have an in-process override or tombstone
/// are returned; secrets and unlisted keys are never forwarded.
#[must_use]
pub fn snapshot_for_child(allowed_keys: &[&str]) -> Vec<(OsString, Option<OsString>)> {
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    let mut out = Vec::new();
    for &key in allowed_keys {
        let norm = normalize_key(OsStr::new(key));
        if let Some(entry) = guard.get(&norm) {
            out.push((OsString::from(key), entry.value.clone()));
        }
    }
    out
}

/// Atomically applies a batch of overrides and tombstones under a single write lock,
/// preventing concurrent readers from observing a half-switched profile.
pub fn apply_batch<I, K, V>(updates: I)
where
    I: IntoIterator<Item = (K, Option<V>)>,
    K: AsRef<OsStr>,
    V: AsRef<OsStr>,
{
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    for (key, value) in updates {
        let norm = normalize_key(key.as_ref());
        guard.insert(
            norm,
            OverrideEntry {
                value: value.map(|v| v.as_ref().to_os_string()),
                version: next_version(),
            },
        );
    }
}

/// RAII guard that sets an in-process override and restores the prior override
/// state when dropped, provided no newer concurrent write superseded it.
pub struct ScopedOverride {
    norm_key: OsString,
    version: u64,
    previous: Option<OverrideEntry>,
}

impl ScopedOverride {
    /// Sets `key` to `value` until the returned guard is dropped.
    #[must_use]
    pub fn set(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let norm_key = normalize_key(key.as_ref());
        let version = next_version();
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        let previous = guard.insert(
            norm_key.clone(),
            OverrideEntry {
                value: Some(value.as_ref().to_os_string()),
                version,
            },
        );
        Self {
            norm_key,
            version,
            previous,
        }
    }
}

impl Drop for ScopedOverride {
    fn drop(&mut self) {
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        if guard.get(&self.norm_key).map(|e| e.version) != Some(self.version) {
            return;
        }
        match self.previous.take() {
            Some(entry) => {
                guard.insert(self.norm_key.clone(), entry);
            }
            None => {
                guard.remove(&self.norm_key);
            }
        }
    }
}

/// Applies allowlisted in-process override deltas and tombstones onto a child
/// [`std::process::Command`] without clearing inherited OS environment variables.
pub fn apply_to_command(cmd: &mut std::process::Command, allowed_keys: &[&str]) {
    for (key, value) in snapshot_for_child(allowed_keys) {
        match value {
            Some(val) => {
                cmd.env(key, val);
            }
            None => {
                cmd.env_remove(key);
            }
        }
    }
}

/// Clears the child [`std::process::Command`]'s inherited OS environment and
/// populates strictly the keys listed in `allowed_keys` using [`var_os`]
/// (honouring in-process overrides and tombstones so unlisted OS or runtime
/// secrets are never inherited).
pub fn apply_allowlisted_to_command(cmd: &mut std::process::Command, allowed_keys: &[&str]) {
    cmd.env_clear();
    for &key in allowed_keys {
        if let Some(val) = var_os(key) {
            cmd.env(key, val);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_remove_tombstone_and_clear_override_precedence() {
        let key = "HERMES_RUNTIME_ENV_TEST_PRECEDENCE_KEY";
        clear_override(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
        assert!(var_os(key).is_none());

        set(key, "alpha");
        assert_eq!(var(key).as_deref(), Ok("alpha"));
        assert_eq!(var_os(key), Some(OsString::from("alpha")));

        assert!(!set_if_blank(key, "beta"));
        assert_eq!(var(key).as_deref(), Ok("alpha"));

        set(key, "   ");
        assert!(set_if_blank(key, "beta"));
        assert_eq!(var(key).as_deref(), Ok("beta"));

        remove(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
        assert!(var_os(key).is_none());
        assert!(set_if_blank(key, "gamma"));
        assert_eq!(var(key).as_deref(), Ok("gamma"));

        clear_override(key);
        assert_eq!(var(key), Err(VarError::NotPresent));
    }

    #[test]
    fn snapshot_and_strict_allowlist_command_block_unlisted_os_and_runtime_secrets() {
        let allowed = "HERMES_RUNTIME_ENV_TEST_ALLOWED";
        let tomb = "HERMES_RUNTIME_ENV_TEST_TOMBSTONE";
        let secret = "HERMES_RUNTIME_ENV_TEST_SECRET_KEY";
        set(allowed, "1");
        remove(tomb);
        set(secret, "sk-must-not-leak");

        let snap = snapshot_for_child(&[allowed, tomb, "HERMES_RUNTIME_ENV_TEST_UNSET"]);
        assert_eq!(
            snap,
            vec![
                (OsString::from(allowed), Some(OsString::from("1"))),
                (OsString::from(tomb), None),
            ]
        );

        let mut delta_cmd = std::process::Command::new("echo");
        apply_to_command(&mut delta_cmd, &[allowed, tomb]);
        let envs: Vec<_> = delta_cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(allowed), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new(tomb), None)));
        assert!(!envs.iter().any(|(k, _)| *k == OsStr::new(secret)));

        let mut strict_cmd = std::process::Command::new("echo");
        apply_allowlisted_to_command(&mut strict_cmd, &[allowed, tomb]);
        let strict_envs: Vec<_> = strict_cmd.get_envs().collect();
        assert_eq!(
            strict_envs,
            vec![(OsStr::new(allowed), Some(OsStr::new("1")))]
        );

        clear_override(allowed);
        clear_override(tomb);
        clear_override(secret);
    }

    #[test]
    fn concurrent_updates_and_poisoned_lock_recovery_work() {
        let key = "HERMES_RUNTIME_ENV_TEST_CONCURRENT";
        let handles: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    for j in 0..25 {
                        set(key, format!("{i}-{j}"));
                        let _ = var(key);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(var(key).is_ok());

        let lock = RwLock::new(HashMap::<OsString, Option<OsString>>::new());
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut g = lock.write().unwrap();
            g.insert(OsString::from("K"), Some(OsString::from("V")));
            panic!("intentional poison");
        }));
        assert!(lock.is_poisoned());
        let recovered = lock.read().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            recovered.get(OsStr::new("K")),
            Some(&Some(OsString::from("V")))
        );
        clear_override(key);
    }

    #[test]
    fn scoped_override_preserves_newer_concurrent_writes_and_batch_is_atomic() {
        let k1 = "HERMES_RUNTIME_ENV_TEST_SCOPED_1";
        let k2 = "HERMES_RUNTIME_ENV_TEST_SCOPED_2";
        clear_override(k1);
        clear_override(k2);

        {
            let _g1 = ScopedOverride::set(k1, "outer");
            assert_eq!(var(k1).as_deref(), Ok("outer"));
            {
                let _g2 = ScopedOverride::set(k1, "inner");
                assert_eq!(var(k1).as_deref(), Ok("inner"));
            }
            assert_eq!(var(k1).as_deref(), Ok("outer"));
        }
        assert_eq!(var(k1), Err(VarError::NotPresent));

        // Dropping an older ScopedOverride must NOT clobber a newer write.
        {
            let _older = ScopedOverride::set(k1, "older");
            set(k1, "newer-concurrent-write");
        }
        assert_eq!(var(k1).as_deref(), Ok("newer-concurrent-write"));

        apply_batch([(k1, Some("profile-a")), (k2, Some("mode-a"))]);
        assert_eq!(var(k1).as_deref(), Ok("profile-a"));
        assert_eq!(var(k2).as_deref(), Ok("mode-a"));

        apply_batch([(k1, Some("profile-b")), (k2, None::<&str>)]);
        assert_eq!(var(k1).as_deref(), Ok("profile-b"));
        assert_eq!(var(k2), Err(VarError::NotPresent));

        clear_override(k1);
        clear_override(k2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_normalize_key_preserves_unpaired_surrogates_without_lossy_collapse() {
        use std::os::windows::ffi::OsStringExt;
        let k_a = OsString::from_wide(&[0xD800, b'a' as u16]);
        let k_b = OsString::from_wide(&[0xD801, b'a' as u16]);
        assert_ne!(normalize_key(&k_a), normalize_key(&k_b));
        assert_eq!(
            normalize_key(&OsString::from_wide(&[0xD800, b'a' as u16])),
            normalize_key(&OsString::from_wide(&[0xD800, b'A' as u16]))
        );
    }
}
