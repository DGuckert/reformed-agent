//! Lock-safe bound refresh for pooled OAuth credentials.
//!
//! Ensures a bound refresh rechecks the persisted row under the store refresh
//! lock and honours store removal or bench status (`dead` or active
//! `exhausted` cooldown) before exchanging a refresh token.

use std::sync::Mutex;

pub use crate::credential_pool::STATUS_DEAD;
use crate::credential_pool::{CredentialPool, PooledCredential, STATUS_OK};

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
    /// OAuth exchange failed before new tokens were issued.
    RefreshFailed(String),
    /// OAuth exchange succeeded, but persisting the merged entry failed.
    ///
    /// Carries the merged entry so callers can retry persistence without
    /// repeating the token exchange.
    PersistFailed {
        error: String,
        updated: Box<PooledCredential>,
    },
}

/// Backing store accessed under the cross-process / store refresh lock.
pub trait BoundRefreshStore {
    fn read_row(&mut self, provider: &str, credential_id: &str) -> Option<PooledCredential>;
    fn write_row(&mut self, provider: &str, entry: &PooledCredential) -> Result<(), String>;
}

/// Returns `true` when `entry` is permanently dead or inside an active
/// exhaustion cooldown at `now_secs`.
pub fn is_benched(entry: &PooledCredential, now_secs: f64) -> bool {
    if entry.is_dead() {
        return true;
    }
    entry.is_exhausted()
        && entry
            .exhausted_until()
            .is_some_and(|until| until > now_secs)
}

fn has_refresh_token(entry: &PooledCredential) -> bool {
    entry
        .refresh_token
        .as_deref()
        .map(str::trim)
        .is_some_and(|t| !t.is_empty())
}

/// Returns `true` when `entry` has a non-empty refresh token and its expiry is
/// at or before `now_secs + skew_secs`.
pub fn entry_needs_refresh(entry: &PooledCredential, now_secs: f64, skew_secs: f64) -> bool {
    has_refresh_token(entry)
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
    if !has_refresh_token(entry) {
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
        return classify_candidate(stored, now_secs, skew_secs);
    }
    if is_benched(&stored, now_secs) {
        guard.replace_entry(stored);
        return Err(BoundRefreshOutcome::Benched);
    }
    classify_candidate(live, now_secs, skew_secs)
}

fn classify_candidate(
    entry: PooledCredential,
    now_secs: f64,
    skew_secs: f64,
) -> Result<PooledCredential, BoundRefreshOutcome> {
    if is_benched(&entry, now_secs) {
        return Err(BoundRefreshOutcome::Benched);
    }
    if !has_refresh_token(&entry) {
        return Err(BoundRefreshOutcome::NoRefreshToken);
    }
    if !entry_needs_refresh(&entry, now_secs, skew_secs) {
        return Err(BoundRefreshOutcome::Fresh(Box::new(entry)));
    }
    Ok(entry)
}

type StatusSnapshot<'a> = (
    Option<&'a str>,
    Option<u64>,
    Option<u16>,
    Option<&'a str>,
    Option<&'a str>,
    Option<u64>,
);

fn status_snapshot(entry: &PooledCredential) -> StatusSnapshot<'_> {
    (
        entry.last_status.as_deref(),
        entry.last_status_at.map(f64::to_bits),
        entry.last_error_code,
        entry.last_error_reason.as_deref(),
        entry.last_error_message.as_deref(),
        entry.last_error_reset_at.map(f64::to_bits),
    )
}

fn apply_refreshed_tokens(
    mut entry: PooledCredential,
    tokens: RefreshedTokens,
    clear_status: bool,
) -> PooledCredential {
    entry.access_token = tokens.access_token;
    if let Some(refresh) = tokens.refresh_token {
        entry.refresh_token = Some(refresh);
    }
    entry.expires_at_ms = tokens.expires_at_ms;
    if clear_status {
        entry.last_status = Some(STATUS_OK.to_string());
        entry.last_status_at = None;
        entry.last_error_code = None;
        entry.last_error_reason = None;
        entry.last_error_message = None;
        entry.last_error_reset_at = None;
    }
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
    let mut guard = pool.lock().unwrap_or_else(|e| e.into_inner());
    let base = guard
        .entry(credential_id)
        .cloned()
        .unwrap_or_else(|| candidate.clone());
    let clear_status = status_snapshot(&base) == status_snapshot(&candidate);
    let updated = apply_refreshed_tokens(base, tokens, clear_status);
    if let Err(error) = store.write_row(&provider, &updated) {
        return BoundRefreshOutcome::PersistFailed {
            error,
            updated: Box::new(updated),
        };
    }
    guard.replace_entry(updated.clone());
    BoundRefreshOutcome::Refreshed(Box::new(updated))
}

#[cfg(test)]
mod tests;
