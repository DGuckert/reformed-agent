//! Capability- and `:free`-tier-aware provider fallback policy.
//!
//! Policy evaluation applies exclusively to fallback candidates; requested
//! primary models, routes, and quorum voters are never filtered here.

use std::collections::{HashMap, HashSet};

use hermes_core::model_capabilities::{lookup_model_capability, Modality};
use hermes_core::{Message, ToolSchema};
use serde_json::Value;

use crate::local_backends::local_backend_spec;
use crate::provider::parse_acp_multimodal_parts;
use crate::provider_profiles::{
    canonical_provider_profile_id, canonical_store_provider_id, normalize_runtime_provider_name,
    provider_default_base_url,
};

/// Where a fallback candidate originated in the resolution hierarchy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackCandidateSource {
    /// Entry from `retry.fallback_models` (ordered list).
    ExplicitList,
    /// Entry from `retry.fallback_model` (legacy singleton).
    ExplicitSingleton,
    /// Dynamically derived degrade target (e.g. tool-payload or built-in degrade).
    Dynamic,
}

impl FallbackCandidateSource {
    /// Returns true when the candidate was explicitly configured by the operator.
    #[must_use]
    pub const fn is_explicit(self) -> bool {
        matches!(self, Self::ExplicitList | Self::ExplicitSingleton)
    }
}

/// Eligibility rule for fallback candidates carrying a terminal `:free` tier suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreeTierPolicy {
    /// Allow explicitly configured `:free` fallbacks, but forbid automatic/dynamic `:free`.
    #[default]
    ExplicitOnly,
    /// Reject all `:free` fallback candidates regardless of source.
    DenyAll,
    /// Allow both explicit and dynamic `:free` fallback candidates.
    AllowAll,
}

/// How to handle fallback candidates whose model capabilities cannot be resolved offline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UnknownCapabilityPolicy {
    /// Reject unknown models when the turn requires tools or vision; allow on plain text turns.
    #[default]
    FailClosedWhenRequired,
    /// Reject unknown fallback candidates on every turn.
    AlwaysReject,
    /// Allow unknown fallback candidates even when tools or vision are required.
    AllowUnknown,
}

/// Policy controlling fallback candidate eligibility and tool-stripping behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FallbackPolicy {
    pub free_tier: FreeTierPolicy,
    pub unknown_capabilities: UnknownCapabilityPolicy,
    /// When true, a fatal tool-payload rejection may retry once without tools if
    /// no tool-capable fallback succeeds. Defaults to `false` (fail closed).
    pub allow_tool_stripping: bool,
}

impl FallbackPolicy {
    #[must_use]
    pub const fn with_free_tier(mut self, free_tier: FreeTierPolicy) -> Self {
        self.free_tier = free_tier;
        self
    }

    #[must_use]
    pub const fn with_unknown_capabilities(
        mut self,
        unknown_capabilities: UnknownCapabilityPolicy,
    ) -> Self {
        self.unknown_capabilities = unknown_capabilities;
        self
    }

    #[must_use]
    pub const fn with_allow_tool_stripping(mut self, allow: bool) -> Self {
        self.allow_tool_stripping = allow;
        self
    }
}

/// Capability requirements derived from the actual outbound request payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FallbackRequestRequirements {
    pub requires_tools: bool,
    pub requires_vision: bool,
}

impl FallbackRequestRequirements {
    #[must_use]
    pub fn from_request(messages: &[Message], tool_schemas: &[ToolSchema]) -> Self {
        Self {
            requires_tools: !tool_schemas.is_empty(),
            requires_vision: messages_contain_image_parts(messages),
        }
    }
}

/// Known tool and vision capabilities for a candidate model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelCapabilityProfile {
    pub supports_tools: bool,
    pub supports_vision: bool,
}

/// Parsed `(provider, model)` specification with terminal `:free` detection.
#[derive(Debug, PartialEq, Eq)]
pub struct ParsedModelSpec {
    pub provider: String,
    pub model: String,
    pub is_free: bool,
}

/// One resolved fallback candidate ready for policy evaluation and dispatch.
#[derive(Debug, PartialEq, Eq)]
pub struct FallbackCandidate {
    /// Original trimmed candidate spelling preserved for logs and dedup reporting.
    pub raw: String,
    pub provider: String,
    pub model: String,
    pub is_free: bool,
    pub source: FallbackCandidateSource,
}

impl FallbackCandidate {
    /// Build a candidate by parsing `raw` against `default_provider` and known runtime providers.
    #[must_use]
    pub fn parse(
        raw: &str,
        default_provider: &str,
        known_runtime_providers: &[&str],
        source: FallbackCandidateSource,
    ) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        let parsed = parse_model_spec(default_provider, trimmed, known_runtime_providers);
        Some(Self {
            raw: trimmed.to_string(),
            provider: parsed.provider,
            model: parsed.model,
            is_free: parsed.is_free,
            source,
        })
    }

    /// Canonical case-insensitive deduplication key `(canonical_provider, lower_model)`.
    #[must_use]
    pub fn dedup_key(&self) -> (String, String) {
        model_dedup_key(&self.provider, &self.model)
    }

    /// Explicitly provider-qualified model specification (`<provider>:<model>`).
    #[must_use]
    pub fn qualified_spec(&self) -> String {
        format!("{}:{}", self.provider, self.model)
    }
}

/// Why a fallback candidate was excluded by [`FallbackPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackRejection {
    FreeTierDisallowed,
    AutomaticFreeTierDisallowed,
    MissingToolSupport,
    MissingVisionSupport,
    UnknownCapabilities,
    UnknownCapabilitiesForRequirements,
}

/// Offline capability lookup abstraction used by policy evaluation and tests.
pub trait ModelCapabilityLookup: Send + Sync {
    fn lookup(&self, provider: &str, model: &str) -> Option<ModelCapabilityProfile>;
}

/// Default offline lookup combining `hermes_core::model_capabilities`, built-in
/// degrade targets, and the in-memory `models.dev` snapshot (never fetches network).
pub struct DefaultCapabilityLookup;

impl ModelCapabilityLookup for DefaultCapabilityLookup {
    fn lookup(&self, provider: &str, model: &str) -> Option<ModelCapabilityProfile> {
        let canonical_provider = normalize_runtime_provider_name(provider);
        let base_model = strip_terminal_free_suffix(model);
        if let Some(profile) = lookup_in_models_dev(
            hermes_intelligence::models_dev::default_client(),
            &canonical_provider,
            base_model,
        ) {
            return Some(profile);
        }
        if !canonical_provider.is_empty()
            && (canonical_provider == "custom" || !is_registry_provider(&canonical_provider))
        {
            return None;
        }
        lookup_core_capabilities(base_model)
            .or_else(|| lookup_builtin_degrade_capabilities(base_model))
    }
}

pub(crate) fn lookup_in_models_dev(
    client: &hermes_intelligence::models_dev::ModelsDevClient,
    canonical_provider: &str,
    base_model: &str,
) -> Option<ModelCapabilityProfile> {
    client
        .capabilities(canonical_provider, base_model)
        .map(|caps| ModelCapabilityProfile {
            supports_tools: caps.supports_tools,
            supports_vision: caps.supports_vision,
        })
}

/// Deterministic in-memory capability map for callers and tests.
#[derive(Default)]
pub struct StaticCapabilityLookup {
    entries: HashMap<String, ModelCapabilityProfile>,
}

impl StaticCapabilityLookup {
    #[must_use]
    pub fn with_model(mut self, model: &str, profile: ModelCapabilityProfile) -> Self {
        let key = strip_terminal_free_suffix(model).to_ascii_lowercase();
        self.entries.insert(key, profile);
        self
    }
}

impl ModelCapabilityLookup for StaticCapabilityLookup {
    fn lookup(&self, _provider: &str, model: &str) -> Option<ModelCapabilityProfile> {
        let base = strip_terminal_free_suffix(model).to_ascii_lowercase();
        if let Some(profile) = self.entries.get(&base).copied() {
            return Some(profile);
        }
        base.split_once('/')
            .and_then(|(_, rest)| self.entries.get(rest).copied())
    }
}

fn lookup_core_capabilities(base_model: &str) -> Option<ModelCapabilityProfile> {
    let entry = lookup_model_capability(base_model).or_else(|| {
        base_model
            .split_once('/')
            .and_then(|(_, rest)| lookup_model_capability(rest))
    })?;
    Some(ModelCapabilityProfile {
        supports_tools: entry.supports_tools,
        supports_vision: entry.modalities.contains(&Modality::Image),
    })
}

fn lookup_builtin_degrade_capabilities(base_model: &str) -> Option<ModelCapabilityProfile> {
    let lower = base_model.trim().to_ascii_lowercase();
    let bare = lower.split_once('/').map_or(lower.as_str(), |(_, r)| r);
    match bare {
        "gpt-4o" | "gpt-4o-mini" => Some(ModelCapabilityProfile {
            supports_tools: true,
            supports_vision: true,
        }),
        "hermes-4-70b" | "hermes-4-32b" => Some(ModelCapabilityProfile {
            supports_tools: true,
            supports_vision: false,
        }),
        _ => None,
    }
}

/// Distinct runtime provider identity preserving regional variants (`minimax-cn`,
/// `kimi-coding-cn`, `kimi-coding`) that have separate endpoints and credentials.
#[must_use]
pub fn runtime_provider_identity(provider: &str) -> String {
    let lower = provider.trim().to_ascii_lowercase();
    match lower.as_str() {
        "minimax-cn" | "minimax_cn" | "minimax-china" => "minimax-cn".to_string(),
        "kimi-coding-cn" | "kimi_coding_cn" => "kimi-coding-cn".to_string(),
        "kimi-coding" | "kimi_coding" => "kimi-coding".to_string(),
        _ => normalize_runtime_provider_name(&lower),
    }
}

/// Canonical case-insensitive key for `(provider, model)` deduplication.
#[must_use]
pub fn model_dedup_key(provider: &str, model: &str) -> (String, String) {
    (
        runtime_provider_identity(provider),
        model.trim().to_ascii_lowercase(),
    )
}

/// Returns true iff `model` ends with a terminal `:free` tier suffix on a non-empty stem.
///
/// Distinguishes `"nvidia/nemotron:free"` (`true`) from `":free"` (`false`),
/// `"free"` (`false`), and `"model:free-preview"` (`false`).
#[must_use]
pub fn has_terminal_free_suffix(model: &str) -> bool {
    let trimmed = model.trim();
    let Some((stem, suffix)) = trimmed.rsplit_once(':') else {
        return false;
    };
    !stem.trim().is_empty() && suffix.trim().eq_ignore_ascii_case("free")
}

/// Strips a terminal `:free` tier suffix when present on a non-empty model stem.
#[must_use]
pub fn strip_terminal_free_suffix(model: &str) -> &str {
    let trimmed = model.trim();
    if let Some((stem, suffix)) = trimmed.rsplit_once(':') {
        if !stem.trim().is_empty() && suffix.trim().eq_ignore_ascii_case("free") {
            return stem.trim();
        }
    }
    trimmed
}

fn is_registry_provider(lower: &str) -> bool {
    canonical_store_provider_id(lower).is_some()
        || canonical_provider_profile_id(lower).is_some()
        || provider_default_base_url(lower).is_some()
        || hermes_core::providers::provider_for_alias(lower).is_some()
        || hermes_core::providers::known_providers()
            .iter()
            .any(|p| p.eq_ignore_ascii_case(lower))
}

fn is_known_provider_prefix(
    candidate: &str,
    default_provider: &str,
    known_runtime_providers: &[&str],
) -> bool {
    let lower = candidate.trim().to_ascii_lowercase();
    lower == "custom"
        || lower.eq_ignore_ascii_case(default_provider.trim())
        || known_runtime_providers
            .iter()
            .any(|p| p.trim().eq_ignore_ascii_case(&lower))
        || is_registry_provider(&lower)
        || local_backend_spec(&lower).is_some()
        || normalize_runtime_provider_name(&lower) != lower
}

/// Parse `raw` into `(provider, model, is_free)` while distinguishing terminal `:free`
/// suffixes from provider prefixes (`free:gpt-5.4`, `openrouter:free`, `deepseek-r1:free`).
#[must_use]
pub fn parse_model_spec(
    default_provider: &str,
    raw: &str,
    known_runtime_providers: &[&str],
) -> ParsedModelSpec {
    let trimmed = raw.trim();
    let fallback_provider = match default_provider.trim() {
        "" => "openai",
        p => p,
    };
    let Some((left, right)) = trimmed.split_once(':') else {
        return ParsedModelSpec {
            provider: fallback_provider.to_string(),
            model: trimmed.to_string(),
            is_free: false,
        };
    };
    let (left_t, right_t) = (left.trim(), right.trim());
    if left_t.is_empty() || right_t.is_empty() || left_t.contains('/') {
        return ParsedModelSpec {
            provider: fallback_provider.to_string(),
            model: trimmed.to_string(),
            is_free: has_terminal_free_suffix(trimmed),
        };
    }
    if is_known_provider_prefix(left_t, fallback_provider, known_runtime_providers) {
        return ParsedModelSpec {
            provider: left_t.to_string(),
            model: right_t.to_string(),
            is_free: has_terminal_free_suffix(right_t),
        };
    }
    ParsedModelSpec {
        provider: fallback_provider.to_string(),
        model: trimmed.to_string(),
        is_free: has_terminal_free_suffix(trimmed),
    }
}

fn is_image_part_type(kind: &str) -> bool {
    kind.eq_ignore_ascii_case("image")
        || kind.eq_ignore_ascii_case("image_url")
        || kind.eq_ignore_ascii_case("input_image")
}

fn value_contains_image_part(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    if let Some(kind) = obj.get("type").and_then(Value::as_str) {
        if is_image_part_type(kind) {
            return true;
        }
        if kind.eq_ignore_ascii_case("tool_result") {
            if let Some(nested) = obj.get("content").and_then(Value::as_array) {
                return nested.iter().any(value_contains_image_part);
            }
        }
    }
    false
}

/// Inspects structured `anthropic_content_blocks` and ACP multimodal `content` parts
/// for image payloads. Plain text mentioning image keywords returns `false`.
#[must_use]
pub fn messages_contain_image_parts(messages: &[Message]) -> bool {
    messages.iter().any(|msg| {
        let in_blocks = msg
            .anthropic_content_blocks
            .as_ref()
            .is_some_and(|blocks| blocks.iter().any(value_contains_image_part));
        let in_acp = msg
            .content
            .as_deref()
            .and_then(parse_acp_multimodal_parts)
            .is_some_and(|parts| parts.iter().any(value_contains_image_part));
        in_blocks || in_acp
    })
}

/// Evaluate whether a single fallback candidate satisfies `policy` for `reqs`.
pub fn evaluate_fallback_candidate(
    candidate: &FallbackCandidate,
    reqs: &FallbackRequestRequirements,
    policy: &FallbackPolicy,
    lookup: &dyn ModelCapabilityLookup,
) -> Result<(), FallbackRejection> {
    if candidate.is_free {
        match policy.free_tier {
            FreeTierPolicy::DenyAll => return Err(FallbackRejection::FreeTierDisallowed),
            FreeTierPolicy::ExplicitOnly if !candidate.source.is_explicit() => {
                return Err(FallbackRejection::AutomaticFreeTierDisallowed);
            }
            FreeTierPolicy::ExplicitOnly | FreeTierPolicy::AllowAll => {}
        }
    }
    match lookup.lookup(&candidate.provider, &candidate.model) {
        Some(profile) => {
            if reqs.requires_tools && !profile.supports_tools {
                return Err(FallbackRejection::MissingToolSupport);
            }
            if reqs.requires_vision && !profile.supports_vision {
                return Err(FallbackRejection::MissingVisionSupport);
            }
            Ok(())
        }
        None => match policy.unknown_capabilities {
            UnknownCapabilityPolicy::AlwaysReject => Err(FallbackRejection::UnknownCapabilities),
            UnknownCapabilityPolicy::FailClosedWhenRequired
                if reqs.requires_tools || reqs.requires_vision =>
            {
                Err(FallbackRejection::UnknownCapabilitiesForRequirements)
            }
            UnknownCapabilityPolicy::FailClosedWhenRequired
            | UnknownCapabilityPolicy::AllowUnknown => Ok(()),
        },
    }
}

/// Order (`list -> singleton -> dynamic`), deduplicate (case-insensitive, skipping
/// `active_key`), and filter fallback candidates against `reqs` and `policy`.
#[must_use]
pub fn filter_fallback_candidates(
    raw_candidates: Vec<FallbackCandidate>,
    active_key: &(String, String),
    reqs: &FallbackRequestRequirements,
    policy: &FallbackPolicy,
    lookup: &dyn ModelCapabilityLookup,
) -> (
    Vec<FallbackCandidate>,
    Vec<(FallbackCandidate, FallbackRejection)>,
) {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    let mut seen = HashSet::new();
    for candidate in raw_candidates {
        let key = candidate.dedup_key();
        if key == *active_key || !seen.insert(key) {
            continue;
        }
        match evaluate_fallback_candidate(&candidate, reqs, policy, lookup) {
            Ok(()) => accepted.push(candidate),
            Err(reason) => rejected.push((candidate, reason)),
        }
    }
    (accepted, rejected)
}
