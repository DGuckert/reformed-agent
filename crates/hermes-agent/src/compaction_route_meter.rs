//! Route-pinned compaction checkpoint validation and opt-in prompt-cache refresh metering.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[cfg(test)]
#[path = "compaction_route_meter_tests.rs"]
mod tests;

/// Maximum character length allowed for a compaction route component.
pub const MAX_ROUTE_KEY_CHARS: usize = 128;
/// Default token ceiling for a persisted compaction summary.
pub const DEFAULT_MAX_SUMMARY_TOKENS: u64 = 4_096;
/// Default character ceiling for a persisted compaction summary.
pub const DEFAULT_MAX_SUMMARY_CHARS: usize = 16_384;

/// Errors returned by compaction checkpoint validation and cache metering.
#[derive(Debug, Error, PartialEq)]
pub enum CompactionPolicyError {
    #[error("invalid route component '{field}': {detail}")]
    InvalidRouteKey {
        field: &'static str,
        detail: &'static str,
    },
    #[error("compaction policy budget '{field}' must be >= 1")]
    InvalidBudget { field: &'static str },
    #[error(
        "compaction checkpoint route mismatch: pinned to '{}:{}', active is '{}:{}'",
        expected.provider,
        expected.route,
        actual.provider,
        actual.route
    )]
    RouteMismatch {
        expected: CompactionRouteKey,
        actual: CompactionRouteKey,
    },
    #[error("compaction summary token count {used} exceeds limit {limit}")]
    TokenBudgetExceeded { used: u64, limit: u64 },
    #[error("compaction summary char count {used} exceeds limit {limit}")]
    CharBudgetExceeded { used: usize, limit: usize },
    #[error("invalid cache refresh cost USD: {cost_usd}")]
    InvalidCost { cost_usd: f64 },
}

fn normalize_component(raw: &str, field: &'static str) -> Result<String, CompactionPolicyError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CompactionPolicyError::InvalidRouteKey {
            field,
            detail: "must not be empty",
        });
    }
    if trimmed.chars().count() > MAX_ROUTE_KEY_CHARS {
        return Err(CompactionPolicyError::InvalidRouteKey {
            field,
            detail: "exceeds maximum length",
        });
    }
    if trimmed.bytes().any(|b| b.is_ascii_control()) {
        return Err(CompactionPolicyError::InvalidRouteKey {
            field,
            detail: "contains control characters",
        });
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Originating provider and route identity pinning a compaction checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CompactionRouteKey {
    pub provider: String,
    pub route: String,
}

impl CompactionRouteKey {
    /// Builds a normalised, validated route key.
    pub fn try_new(provider: &str, route: &str) -> Result<Self, CompactionPolicyError> {
        Ok(Self {
            provider: normalize_component(provider, "provider")?,
            route: normalize_component(route, "route")?,
        })
    }
}

/// A persisted compaction checkpoint bound to its originating provider and route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionCheckpoint {
    pub route_key: CompactionRouteKey,
    pub summary_tokens: u64,
    pub summary_chars: usize,
    pub summary: String,
}

/// Policy pinning compaction checkpoints to their originating route and enforcing
/// bounded summary token and character budgets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionCheckpointPolicy {
    pub max_summary_tokens: u64,
    pub max_summary_chars: usize,
}

impl Default for CompactionCheckpointPolicy {
    fn default() -> Self {
        Self {
            max_summary_tokens: DEFAULT_MAX_SUMMARY_TOKENS,
            max_summary_chars: DEFAULT_MAX_SUMMARY_CHARS,
        }
    }
}

impl CompactionCheckpointPolicy {
    /// Creates a policy with explicit positive summary token and char limits.
    pub fn try_new(
        max_summary_tokens: u64,
        max_summary_chars: usize,
    ) -> Result<Self, CompactionPolicyError> {
        if max_summary_tokens == 0 {
            return Err(CompactionPolicyError::InvalidBudget {
                field: "max_summary_tokens",
            });
        }
        if max_summary_chars == 0 {
            return Err(CompactionPolicyError::InvalidBudget {
                field: "max_summary_chars",
            });
        }
        Ok(Self {
            max_summary_tokens,
            max_summary_chars,
        })
    }

    /// Without the route's tokenizer, budget one token per UTF-8 byte.
    /// This can reject text that a specific tokenizer would fit.
    pub fn create_checkpoint(
        &self,
        route_key: CompactionRouteKey,
        summary: &str,
        summary_tokens: u64,
    ) -> Result<CompactionCheckpoint, CompactionPolicyError> {
        let summary_chars = summary.chars().count();
        let summary_tokens = summary_tokens.max(summary.len() as u64);
        self.check_budgets(summary_tokens, summary_chars)?;
        Ok(CompactionCheckpoint {
            route_key,
            summary_tokens,
            summary_chars,
            summary: summary.to_string(),
        })
    }

    /// Validates that a reloaded checkpoint matches `active_route` and still fits
    /// within this policy's summary budgets.
    pub fn validate_reuse(
        &self,
        checkpoint: &CompactionCheckpoint,
        active_route: &CompactionRouteKey,
    ) -> Result<(), CompactionPolicyError> {
        if &checkpoint.route_key != active_route {
            return Err(CompactionPolicyError::RouteMismatch {
                expected: checkpoint.route_key.clone(),
                actual: active_route.clone(),
            });
        }
        let actual_chars = checkpoint.summary.chars().count();
        self.check_budgets(
            checkpoint
                .summary_tokens
                .max(checkpoint.summary.len() as u64),
            actual_chars.max(checkpoint.summary_chars),
        )
    }

    fn check_budgets(
        &self,
        summary_tokens: u64,
        summary_chars: usize,
    ) -> Result<(), CompactionPolicyError> {
        if summary_tokens > self.max_summary_tokens {
            return Err(CompactionPolicyError::TokenBudgetExceeded {
                used: summary_tokens,
                limit: self.max_summary_tokens,
            });
        }
        if summary_chars > self.max_summary_chars {
            return Err(CompactionPolicyError::CharBudgetExceeded {
                used: summary_chars,
                limit: self.max_summary_chars,
            });
        }
        Ok(())
    }
}

/// Deterministic `(provider, model)` key for prompt-cache refresh metering.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CacheMeterKey {
    pub provider: String,
    pub model: String,
}

/// Accumulated prompt-cache refresh counts, tokens and USD cost for one key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheRefreshStats {
    pub refreshes: u64,
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
}

/// One sorted row in a [`PromptCacheRefreshMeter::snapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CacheRefreshEntry {
    pub key: CacheMeterKey,
    pub stats: CacheRefreshStats,
}

/// Single observed prompt-cache refresh event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CacheRefreshSample {
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
}

/// Poison-safe, opt-in per-`(provider, model)` prompt-cache refresh accumulator.
#[derive(Debug, Default)]
pub struct PromptCacheRefreshMeter {
    enabled: AtomicBool,
    entries: Mutex<BTreeMap<CacheMeterKey, CacheRefreshStats>>,
}

impl PromptCacheRefreshMeter {
    /// Creates a meter that records events only when `enabled` is `true`.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            entries: Mutex::new(BTreeMap::new()),
        }
    }

    /// Returns whether cache-refresh metering is currently enabled.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    /// Enables or disables cache-refresh metering.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
    }

    /// Records a cache refresh sample if enabled; returns `Ok(false)` when disabled.
    pub fn record(
        &self,
        provider: &str,
        model: &str,
        sample: CacheRefreshSample,
    ) -> Result<bool, CompactionPolicyError> {
        if !self.is_enabled() {
            return Ok(false);
        }
        if !sample.cost_usd.is_finite() || sample.cost_usd < 0.0 {
            return Err(CompactionPolicyError::InvalidCost {
                cost_usd: sample.cost_usd,
            });
        }
        let key = CacheMeterKey {
            provider: normalize_component(provider, "provider")?,
            model: normalize_component(model, "model")?,
        };
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let stats = guard.entry(key).or_default();
        let cost_usd = stats.cost_usd + sample.cost_usd;
        if !cost_usd.is_finite() {
            return Err(CompactionPolicyError::InvalidCost { cost_usd });
        }
        stats.refreshes = stats.refreshes.saturating_add(1);
        stats.cache_write_tokens = stats
            .cache_write_tokens
            .saturating_add(sample.cache_write_tokens);
        stats.cache_read_tokens = stats
            .cache_read_tokens
            .saturating_add(sample.cache_read_tokens);
        stats.cost_usd = cost_usd;
        Ok(true)
    }

    /// Returns a deterministically sorted snapshot of all recorded keys.
    #[must_use]
    pub fn snapshot(&self) -> Vec<CacheRefreshEntry> {
        let guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .iter()
            .map(|(key, stats)| CacheRefreshEntry {
                key: key.clone(),
                stats: stats.clone(),
            })
            .collect()
    }

    /// Clears all recorded entries and returns how many keys were removed.
    pub fn reset(&self) -> usize {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let removed = guard.len();
        guard.clear();
        removed
    }
}
