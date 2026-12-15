//! Lock-safe bound refresh for pooled OAuth credentials.
//!
//! Ensures a bound refresh rechecks the persisted row under the store refresh
//! lock and honours store removal or bench status (`dead` or active
//! `exhausted` cooldown) before exchanging a refresh token.

use std::sync::Mutex;

use crate::credential_pool::{CredentialPool, PooledCredential, STATUS_OK};

/// Terminal credential status for revoked or permanently failed rows.
pub const STATUS_DEAD: &str = "dead";

/// Tokens returned by an OAuth refresh exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshedTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_ms: Option<u64>,
}

/// Outcome of a bound credential refresh attempt.
#[derive(Debug, Clone)]
pub enum BoundRefreshOutcome {
    /// Entry was already fresh or a sibling process already refreshed it.
    Fresh(Box<PooledCredential>),
    /// Entry was refreshed and persisted under the store lock.
    Refreshed(Box<PooledCredential>),
    /// Entry was absent from the pool or removed from the backing store.
    Removed,
    /// Entry is benched (`dead` or inside an active `exhausted` cooldown).
    Benched,
    /// Entry has no refresh token configured.
    NoRefreshToken,
    /// Exchange or persistence failed.
    RefreshFailed(String),
}

/// Backing store accessed under the cross-process / store refresh lock.
pub trait BoundRefreshStore {
    fn read_row(&mut self, provider: &str, credential_id: &str) -> Option<PooledCredential>;
    fn write_row(&mut self, provider: &str, entry: &PooledCredential) -> Result<(), String>;
}

/// Returns `true` when `entry` is permanently dead or inside an active
/// exhaustion cooldown at `now_secs`.
pub fn is_benched(entry: &PooledCredential, now_secs: f64) -> bool {
    if entry.last_status.as_deref() == Some(STATUS_DEAD) {
        return true;
    }
    entry.is_exhausted()
        && entry
            .exhausted_until()
            .is_some_and(|until| until > now_secs)
}

/// Returns `true` when `entry` has a non-empty refresh token and its expiry is
/// at or before `now_secs + skew_secs`.
pub fn entry_needs_refresh(entry: &PooledCredential, now_secs: f64, skew_secs: f64) -> bool {
    let has_refresh = entry
        .refresh_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|t| !t.is_empty());
    has_refresh
        && entry
            .expires_at_ms
            .is_some_and(|exp_ms| (exp_ms as f64 / 1000.0) <= now_secs + skew_secs)
}

fn token_pair(entry: &PooledCredential) -> (&str, Option<&str>) {
    (entry.access_token.as_str(), entry.refresh_token.as_deref())
}

enum Precheck {
    Done(BoundRefreshOutcome),
    Proceed(String),
}

fn precheck_under_pool_lock(
    pool: &Mutex<CredentialPool>,
    credential_id: &str,
    now_secs: f64,
    skew_secs: f64,
) -> Precheck {
    let guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = guard.entry(credential_id) else {
        return Precheck::Done(BoundRefreshOutcome::Removed);
    };
    if is_benched(entry, now_secs) {
        return Precheck::Done(BoundRefreshOutcome::Benched);
    }
    if entry
        .refresh_token
        .as_deref()
        .map(str::trim)
        .is_none_or(str::is_empty)
    {
        return Precheck::Done(BoundRefreshOutcome::NoRefreshToken);
    }
    if !entry_needs_refresh(entry, now_secs, skew_secs) {
        return Precheck::Done(BoundRefreshOutcome::Fresh(Box::new(entry.clone())));
    }
    Precheck::Proceed(guard.provider.clone())
}

fn sync_under_locks(
    pool: &Mutex<CredentialPool>,
    persisted: Option<PooledCredential>,
    credential_id: &str,
    now_secs: f64,
    skew_secs: f64,
) -> Result<PooledCredential, BoundRefreshOutcome> {
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    let Some(live) = guard.entry(credential_id).cloned() else {
        return Err(BoundRefreshOutcome::Removed);
    };
    let Some(stored) = persisted else {
        guard.remove_by_id(credential_id);
        return Err(BoundRefreshOutcome::Removed);
    };
    if token_pair(&stored) != token_pair(&live) {
        guard.replace_entry(stored.clone());
        if is_benched(&stored, now_secs) {
            return Err(BoundRefreshOutcome::Benched);
        }
        if !entry_needs_refresh(&stored, now_secs, skew_secs) {
            return Err(BoundRefreshOutcome::Fresh(Box::new(stored)));
        }
        return Ok(stored);
    }
    if is_benched(&stored, now_secs) {
        guard.replace_entry(stored);
        return Err(BoundRefreshOutcome::Benched);
    }
    if is_benched(&live, now_secs) {
        return Err(BoundRefreshOutcome::Benched);
    }
    Ok(live)
}

fn apply_refreshed_tokens(
    mut entry: PooledCredential,
    tokens: RefreshedTokens,
) -> PooledCredential {
    entry.access_token = tokens.access_token;
    if let Some(refresh) = tokens.refresh_token {
        entry.refresh_token = Some(refresh);
    }
    entry.expires_at_ms = tokens.expires_at_ms;
    entry.last_status = Some(STATUS_OK.to_string());
    entry.last_status_at = None;
    entry.last_error_code = None;
    entry.last_error_reason = None;
    entry.last_error_message = None;
    entry.last_error_reset_at = None;
    entry
}

/// Refreshes `credential_id` bound to `pool`, rechecking the backing store
/// under `store_lock` so a row removed or benched by another caller is never
/// renewed.
pub fn refresh_bound_entry<S, F>(
    pool: &Mutex<CredentialPool>,
    store_lock: &Mutex<S>,
    credential_id: &str,
    now_secs: f64,
    skew_secs: f64,
    exchange: F,
) -> BoundRefreshOutcome
where
    S: BoundRefreshStore,
    F: FnOnce(&PooledCredential) -> Result<RefreshedTokens, String>,
{
    let provider = match precheck_under_pool_lock(pool, credential_id, now_secs, skew_secs) {
        Precheck::Done(outcome) => return outcome,
        Precheck::Proceed(provider) => provider,
    };

    let mut store = store_lock.lock().unwrap_or_else(|e| e.into_inner());
    let persisted = store.read_row(&provider, credential_id);
    let candidate = match sync_under_locks(pool, persisted, credential_id, now_secs, skew_secs) {
        Ok(entry) => entry,
        Err(outcome) => return outcome,
    };

    let tokens = match exchange(&candidate) {
        Ok(tokens) => tokens,
        Err(err) => return BoundRefreshOutcome::RefreshFailed(err),
    };
    let updated = apply_refreshed_tokens(candidate, tokens);
    if let Err(err) = store.write_row(&provider, &updated) {
        return BoundRefreshOutcome::RefreshFailed(err);
    }
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    guard.replace_entry(updated.clone());
    BoundRefreshOutcome::Refreshed(Box::new(updated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credential_pool::{PoolStrategy, STATUS_EXHAUSTED};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MemStore {
        rows: HashMap<(String, String), PooledCredential>,
        fail_write: bool,
    }

    impl MemStore {
        fn with_entry(entry: PooledCredential) -> Self {
            let mut rows = HashMap::new();
            rows.insert((entry.provider.clone(), entry.id.clone()), entry);
            Self {
                rows,
                fail_write: false,
            }
        }
    }

    impl BoundRefreshStore for MemStore {
        fn read_row(&mut self, provider: &str, credential_id: &str) -> Option<PooledCredential> {
            self.rows
                .get(&(provider.to_string(), credential_id.to_string()))
                .cloned()
        }

        fn write_row(&mut self, provider: &str, entry: &PooledCredential) -> Result<(), String> {
            if self.fail_write {
                return Err("disk full".into());
            }
            self.rows
                .insert((provider.to_string(), entry.id.clone()), entry.clone());
            Ok(())
        }
    }

    fn oauth_entry(id: &str, access: &str, refresh: Option<&str>, exp_ms: u64) -> PooledCredential {
        let mut entry = PooledCredential::new("anthropic", id, access);
        entry.refresh_token = refresh.map(ToOwned::to_owned);
        entry.expires_at_ms = Some(exp_ms);
        entry
    }

    #[test]
    fn recheck_under_store_lock_honours_removal_and_forgets_row() {
        let entry = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
        let second = oauth_entry("acct-2", "other-access", Some("rt-2"), 900_000);
        let mut inner =
            CredentialPool::new("anthropic", vec![entry, second], PoolStrategy::FillFirst);
        inner.acquire_lease(Some("acct-1"));
        let pool = Mutex::new(inner);
        let store = Mutex::new(MemStore {
            rows: HashMap::new(),
            fail_write: false,
        });
        let calls = AtomicUsize::new(0);
        let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            unreachable!("must not exchange removed row")
        });
        assert!(matches!(out, BoundRefreshOutcome::Removed));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let guard = pool.lock().unwrap();
        assert!(guard.entry("acct-1").is_none());
        assert!(guard.current().is_none());
        assert_eq!(guard.entry("acct-2").unwrap().priority, 0);
    }

    #[test]
    fn recheck_under_store_lock_honours_benched_row_and_syncs_status() {
        let live = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
        let mut stored = live.clone();
        stored.last_status = Some(STATUS_EXHAUSTED.into());
        stored.last_error_reset_at = Some(1500.0);
        let pool = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![live],
            PoolStrategy::FillFirst,
        ));
        let store = Mutex::new(MemStore::with_entry(stored));
        let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
            unreachable!("must not exchange benched row")
        });
        assert!(matches!(out, BoundRefreshOutcome::Benched));
        let synced = pool.lock().unwrap().entry("acct-1").unwrap().clone();
        assert!(is_benched(&synced, 1000.0));
    }

    #[test]
    fn recheck_adopts_sibling_refresh_without_double_spending() {
        let live = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
        let stored = oauth_entry("acct-1", "new-access", Some("rt-2"), 5_000_000);
        let pool = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![live],
            PoolStrategy::FillFirst,
        ));
        let store = Mutex::new(MemStore::with_entry(stored));
        let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
            unreachable!("must adopt sibling refresh")
        });
        let BoundRefreshOutcome::Fresh(adopted) = out else {
            panic!("expected Fresh, got {out:?}");
        };
        assert_eq!(adopted.access_token, "new-access");
        assert_eq!(
            pool.lock().unwrap().entry("acct-1").unwrap().access_token,
            "new-access"
        );
    }

    #[test]
    fn recheck_refuses_benched_sibling_rotation_and_refreshes_expired_rotation() {
        let live = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
        let mut benched_rot = oauth_entry("acct-1", "rot-access", Some("rt-2"), 900_000);
        benched_rot.last_status = Some(STATUS_DEAD.into());
        let pool = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![live.clone()],
            PoolStrategy::FillFirst,
        ));
        let store = Mutex::new(MemStore::with_entry(benched_rot));
        let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
            unreachable!("dead sibling rotation must not POST")
        });
        assert!(matches!(out, BoundRefreshOutcome::Benched));

        let expired_rot = oauth_entry("acct-1", "rot-access", Some("rt-2"), 950_000);
        let pool2 = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![live],
            PoolStrategy::FillFirst,
        ));
        let store2 = Mutex::new(MemStore::with_entry(expired_rot));
        let out2 = refresh_bound_entry(&pool2, &store2, "acct-1", 1000.0, 60.0, |c| {
            assert_eq!(c.refresh_token.as_deref(), Some("rt-2"));
            Ok(RefreshedTokens {
                access_token: "fresh-access".into(),
                refresh_token: Some("rt-3".into()),
                expires_at_ms: Some(9_000_000),
            })
        });
        let BoundRefreshOutcome::Refreshed(updated) = out2 else {
            panic!("expected Refreshed, got {out2:?}");
        };
        assert_eq!(updated.access_token, "fresh-access");
        assert_eq!(updated.refresh_token.as_deref(), Some("rt-3"));
        assert_eq!(
            store2
                .lock()
                .unwrap()
                .read_row("anthropic", "acct-1")
                .unwrap()
                .access_token,
            "fresh-access"
        );
    }

    #[test]
    fn precheck_and_failure_paths_cover_all_guards() {
        let mut dead = oauth_entry("dead", "a", Some("rt"), 900_000);
        dead.last_status = Some(STATUS_DEAD.into());
        let no_rt = oauth_entry("no-rt", "a", None, 900_000);
        let fresh = oauth_entry("fresh", "a", Some("rt"), 2_000_000);
        let mut expired_cooldown = oauth_entry("exp-cd", "a", Some("rt"), 900_000);
        expired_cooldown.last_status = Some(STATUS_EXHAUSTED.into());
        expired_cooldown.last_error_reset_at = Some(999.0);
        assert!(!is_benched(&expired_cooldown, 1000.0));
        assert!(entry_needs_refresh(&expired_cooldown, 1000.0, 60.0));

        let pool = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![dead, no_rt, fresh, expired_cooldown.clone()],
            PoolStrategy::FillFirst,
        ));
        let store = Mutex::new(MemStore::with_entry(expired_cooldown));
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "missing", 1000.0, 60.0, |_| unreachable!()),
            BoundRefreshOutcome::Removed
        ));
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "dead", 1000.0, 60.0, |_| unreachable!()),
            BoundRefreshOutcome::Benched
        ));
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "no-rt", 1000.0, 60.0, |_| unreachable!()),
            BoundRefreshOutcome::NoRefreshToken
        ));
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "fresh", 1000.0, 60.0, |_| unreachable!()),
            BoundRefreshOutcome::Fresh(_)
        ));
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "exp-cd", 1000.0, 60.0, |_| Err(
                "http 500".into()
            )),
            BoundRefreshOutcome::RefreshFailed(ref msg) if msg == "http 500"
        ));
        store.lock().unwrap().fail_write = true;
        assert!(matches!(
            refresh_bound_entry(&pool, &store, "exp-cd", 1000.0, 60.0, |_| Ok(
                RefreshedTokens {
                    access_token: "ok".into(),
                    refresh_token: None,
                    expires_at_ms: Some(9_000_000),
                }
            )),
            BoundRefreshOutcome::RefreshFailed(ref msg) if msg == "disk full"
        ));
    }

    #[test]
    fn sync_under_locks_handles_concurrent_pool_removal_and_bench() {
        let mut live = oauth_entry("acct-1", "a", Some("rt"), 900_000);
        let stored = live.clone();
        let pool = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![],
            PoolStrategy::FillFirst,
        ));
        assert!(matches!(
            sync_under_locks(&pool, Some(stored.clone()), "acct-1", 1000.0, 60.0),
            Err(BoundRefreshOutcome::Removed)
        ));
        live.last_status = Some(STATUS_DEAD.into());
        let pool2 = Mutex::new(CredentialPool::new(
            "anthropic",
            vec![live],
            PoolStrategy::FillFirst,
        ));
        assert!(matches!(
            sync_under_locks(&pool2, Some(stored), "acct-1", 1000.0, 60.0),
            Err(BoundRefreshOutcome::Benched)
        ));
        assert!(!pool2
            .lock()
            .unwrap()
            .replace_entry(oauth_entry("unknown", "x", None, 0)));
    }
}
