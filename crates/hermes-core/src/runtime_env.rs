//! Poison-safe in-process environment override store.
//!
//! Calling `std::env::set_var` or `std::env::remove_var` in a multi-threaded
//! process is undefined behaviour on POSIX and `unsafe` in Rust 2024. Production
//! code stores runtime overrides here instead, falling back to `std::env::var_os`
//! when a key has no in-process override.

use std::collections::HashMap;
use std::env::VarError;
use std::ffi::{OsStr, OsString};
use std::sync::{OnceLock, RwLock};

type OverrideMap = HashMap<OsString, Option<OsString>>;

static OVERRIDES: OnceLock<RwLock<OverrideMap>> = OnceLock::new();

fn store() -> &'static RwLock<OverrideMap> {
    OVERRIDES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn normalize_key(key: &OsStr) -> OsString {
    #[cfg(windows)]
    {
        key.to_string_lossy().to_ascii_uppercase().into()
    }
    #[cfg(not(windows))]
    {
        key.to_os_string()
    }
}

/// Reads `key` from the in-process override store first, falling back to `std::env::var_os`.
/// A tombstone (`Some(None)`) returns `None` even if the process environment has `key`.
#[must_use]
pub fn var_os(key: impl AsRef<OsStr>) -> Option<OsString> {
    let raw = key.as_ref();
    let norm = normalize_key(raw);
    let guard = store().read().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = guard.get(&norm) {
        return entry.clone();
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
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(norm, Some(value.as_ref().to_os_string()));
}

/// Records a removal tombstone for `key` so subsequent [`var`] / [`var_os`] calls see it as absent.
pub fn remove(key: impl AsRef<OsStr>) {
    let norm = normalize_key(key.as_ref());
    let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
    guard.insert(norm, None);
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
        Some(entry) => entry.clone(),
        None => std::env::var_os(raw),
    };
    let is_blank = current
        .as_deref()
        .and_then(OsStr::to_str)
        .is_none_or(|s| s.trim().is_empty());
    if is_blank {
        guard.insert(norm, Some(value.as_ref().to_os_string()));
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
            out.push((OsString::from(key), entry.clone()));
        }
    }
    out
}

/// Applies allowlisted in-process overrides and tombstones to a child [`std::process::Command`].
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
        guard.insert(norm, value.map(|v| v.as_ref().to_os_string()));
    }
}

/// RAII guard that sets an in-process override and restores the exact prior override
/// state (value, tombstone, or pass-through) when dropped.
pub struct ScopedOverride {
    norm_key: OsString,
    previous: Option<Option<OsString>>,
}

impl ScopedOverride {
    /// Sets `key` to `value` until the returned guard is dropped.
    #[must_use]
    pub fn set(key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        let norm_key = normalize_key(key.as_ref());
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
        let previous = guard.insert(norm_key.clone(), Some(value.as_ref().to_os_string()));
        Self { norm_key, previous }
    }
}

impl Drop for ScopedOverride {
    fn drop(&mut self) {
        let mut guard = store().write().unwrap_or_else(|e| e.into_inner());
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

/// Applies allowlisted in-process overrides and tombstones to a child [`std::process::Command`].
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
    fn snapshot_for_child_enforces_explicit_allowlist_and_tombstones() {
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

        let mut cmd = std::process::Command::new("echo");
        apply_to_command(&mut cmd, &[allowed, tomb]);
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs.contains(&(OsStr::new(allowed), Some(OsStr::new("1")))));
        assert!(envs.contains(&(OsStr::new(tomb), None)));
        assert!(!envs.iter().any(|(k, _)| *k == OsStr::new(secret)));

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

        // Verify poison-safe recovery on a dedicated RwLock matching store()'s pattern.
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
    fn scoped_override_and_atomic_batch_restore_prior_state() {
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

        apply_batch([(k1, Some("profile-a")), (k2, Some("mode-a"))]);
        assert_eq!(var(k1).as_deref(), Ok("profile-a"));
        assert_eq!(var(k2).as_deref(), Ok("mode-a"));

        apply_batch([(k1, Some("profile-b")), (k2, None::<&str>)]);
        assert_eq!(var(k1).as_deref(), Ok("profile-b"));
        assert_eq!(var(k2), Err(VarError::NotPresent));

        clear_override(k1);
        clear_override(k2);
    }
}
