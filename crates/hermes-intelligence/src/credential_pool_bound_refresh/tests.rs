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
    let mut inner = CredentialPool::new("anthropic", vec![entry, second], PoolStrategy::FillFirst);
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
fn remove_by_id_keeps_other_current_selection() {
    let mut pool = CredentialPool::new(
        "anthropic",
        vec![
            oauth_entry("acct-1", "a", Some("rt-1"), 900_000),
            oauth_entry("acct-2", "b", Some("rt-2"), 900_000),
        ],
        PoolStrategy::FillFirst,
    );
    pool.acquire_lease(Some("acct-2"));
    assert!(pool.remove_by_id("acct-1").is_some());
    assert_eq!(pool.current().unwrap().id, "acct-2");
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
fn dead_sibling_rotation_is_excluded_from_pool_selection() {
    let live = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
    let mut benched_rot = oauth_entry("acct-1", "rot-access", Some("rt-2"), 900_000);
    benched_rot.last_status = Some(STATUS_DEAD.into());
    let pool = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![live],
        PoolStrategy::FillFirst,
    ));
    let store = Mutex::new(MemStore::with_entry(benched_rot));
    let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
        unreachable!("dead sibling rotation must not POST")
    });
    assert!(matches!(out, BoundRefreshOutcome::Benched));
    let mut guard = pool.lock().unwrap();
    assert!(!guard.has_available());
    assert!(guard.select().is_none());
    assert!(guard.acquire_lease(None).is_none());
}

#[test]
fn recheck_refreshes_expired_sibling_rotation() {
    let live = oauth_entry("acct-1", "old-access", Some("rt-1"), 900_000);
    let expired_rot = oauth_entry("acct-1", "rot-access", Some("rt-2"), 950_000);
    let pool = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![live],
        PoolStrategy::FillFirst,
    ));
    let store = Mutex::new(MemStore::with_entry(expired_rot));
    let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |c| {
        assert_eq!(c.refresh_token.as_deref(), Some("rt-2"));
        Ok(RefreshedTokens {
            access_token: "fresh-access".into(),
            refresh_token: Some("rt-3".into()),
            expires_at_ms: Some(9_000_000),
        })
    });
    let BoundRefreshOutcome::Refreshed(updated) = out else {
        panic!("expected Refreshed, got {out:?}");
    };
    assert_eq!(updated.access_token, "fresh-access");
    assert_eq!(updated.refresh_token.as_deref(), Some("rt-3"));
    assert_eq!(updated.last_status.as_deref(), Some(STATUS_OK));
    assert_eq!(
        store
            .lock()
            .unwrap()
            .read_row("anthropic", "acct-1")
            .unwrap()
            .access_token,
        "fresh-access"
    );
}

#[test]
fn precheck_and_exchange_failure_paths_cover_all_guards() {
    let mut dead = oauth_entry("dead", "a", Some("rt"), 900_000);
    dead.last_status = Some(STATUS_DEAD.into());
    let no_rt = oauth_entry("no-rt", "a", None, 900_000);
    let fresh = oauth_entry("fresh", "a", Some("rt"), 2_000_000);
    let mut expired_cooldown = oauth_entry("exp-cd", "a", Some("rt"), 900_000);
    expired_cooldown.last_status = Some(STATUS_EXHAUSTED.into());
    expired_cooldown.last_error_reset_at = Some(1000.0);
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
}

#[test]
fn persist_failure_preserves_rotated_tokens_without_mutating_pool() {
    let mut expired_cooldown = oauth_entry("exp-cd", "a", Some("rt"), 900_000);
    expired_cooldown.last_status = Some(STATUS_EXHAUSTED.into());
    expired_cooldown.last_error_reset_at = Some(999.0);
    let pool = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![expired_cooldown.clone()],
        PoolStrategy::FillFirst,
    ));
    let mut mem = MemStore::with_entry(expired_cooldown);
    mem.fail_write = true;
    let store = Mutex::new(mem);
    let out = refresh_bound_entry(&pool, &store, "exp-cd", 1000.0, 60.0, |_| {
        Ok(RefreshedTokens {
            access_token: "ok".into(),
            refresh_token: Some("rt-rotated".into()),
            expires_at_ms: Some(9_000_000),
        })
    });
    let BoundRefreshOutcome::PersistFailed { error, updated } = out else {
        panic!("expected PersistFailed, got {out:?}");
    };
    assert_eq!(error, "disk full");
    assert_eq!(updated.access_token, "ok");
    assert_eq!(updated.refresh_token.as_deref(), Some("rt-rotated"));
    assert_eq!(updated.last_status.as_deref(), Some(STATUS_OK));
    assert_eq!(
        pool.lock().unwrap().entry("exp-cd").unwrap().access_token,
        "a"
    );
}

#[test]
fn sync_under_locks_handles_concurrent_pool_changes() {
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

    let renewed = oauth_entry("acct-1", "a", Some("rt"), 5_000_000);
    let pool3 = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![renewed.clone()],
        PoolStrategy::FillFirst,
    ));
    assert!(matches!(
        sync_under_locks(&pool3, Some(renewed), "acct-1", 1000.0, 60.0),
        Err(BoundRefreshOutcome::Fresh(ref e)) if e.expires_at_ms == Some(5_000_000)
    ));

    let stripped = oauth_entry("acct-1", "new-a", None, 900_000);
    let pool4 = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![oauth_entry("acct-1", "a", Some("rt"), 900_000)],
        PoolStrategy::FillFirst,
    ));
    assert!(matches!(
        sync_under_locks(&pool4, Some(stripped), "acct-1", 1000.0, 60.0),
        Err(BoundRefreshOutcome::NoRefreshToken)
    ));
}

#[test]
fn exchange_preserves_concurrent_pool_exhaustion_status_and_keeps_refresh_token() {
    let mut inner = CredentialPool::new(
        "anthropic",
        vec![oauth_entry("acct-1", "old", Some("rt-1"), 900_000)],
        PoolStrategy::FillFirst,
    );
    inner.select();
    let pool = Mutex::new(inner);
    let store = Mutex::new(MemStore::with_entry(oauth_entry(
        "acct-1",
        "old",
        Some("rt-1"),
        900_000,
    )));
    let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
        pool.lock().unwrap().mark_exhausted_and_rotate(
            Some(429),
            Some("rate_limit"),
            None,
            Some(2500.0),
        );
        Ok(RefreshedTokens {
            access_token: "fresh".into(),
            refresh_token: None,
            expires_at_ms: Some(9_000_000),
        })
    });
    let BoundRefreshOutcome::Refreshed(updated) = out else {
        panic!("expected Refreshed, got {out:?}");
    };
    assert_eq!(updated.access_token, "fresh");
    assert_eq!(updated.refresh_token.as_deref(), Some("rt-1"));
    assert!(is_benched(&updated, 1000.0));
    assert_eq!(updated.last_error_code, Some(429));
    let stored = store
        .lock()
        .unwrap()
        .read_row("anthropic", "acct-1")
        .unwrap();
    assert!(is_benched(&stored, 1000.0));
    assert_eq!(stored.refresh_token.as_deref(), Some("rt-1"));
}

#[test]
fn entry_needs_refresh_is_inclusive_of_skew_boundary() {
    let at_boundary = oauth_entry("acct-1", "a", Some("rt"), 1_060_000);
    let past_boundary = oauth_entry("acct-1", "a", Some("rt"), 1_061_000);
    assert!(entry_needs_refresh(&at_boundary, 1000.0, 60.0));
    assert!(!entry_needs_refresh(&past_boundary, 1000.0, 60.0));
}

#[test]
fn exchange_persists_tokens_when_entry_removed_from_pool_mid_flight() {
    let pool = Mutex::new(CredentialPool::new(
        "anthropic",
        vec![oauth_entry("acct-1", "old", Some("rt-1"), 900_000)],
        PoolStrategy::FillFirst,
    ));
    let store = Mutex::new(MemStore::with_entry(oauth_entry(
        "acct-1",
        "old",
        Some("rt-1"),
        900_000,
    )));
    let out = refresh_bound_entry(&pool, &store, "acct-1", 1000.0, 60.0, |_| {
        assert!(pool.lock().unwrap().remove_by_id("acct-1").is_some());
        Ok(RefreshedTokens {
            access_token: "fresh".into(),
            refresh_token: Some("rt-2".into()),
            expires_at_ms: Some(9_000_000),
        })
    });
    let BoundRefreshOutcome::Refreshed(updated) = out else {
        panic!("expected Refreshed, got {out:?}");
    };
    assert_eq!(updated.access_token, "fresh");
    assert_eq!(updated.refresh_token.as_deref(), Some("rt-2"));
    assert!(pool.lock().unwrap().entry("acct-1").is_none());
    let stored = store
        .lock()
        .unwrap()
        .read_row("anthropic", "acct-1")
        .unwrap();
    assert_eq!(stored.access_token, "fresh");
    assert_eq!(stored.refresh_token.as_deref(), Some("rt-2"));
}
