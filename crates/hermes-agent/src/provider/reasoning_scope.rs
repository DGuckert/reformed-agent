//! Provider- and model-scoped replay filtering for signed thinking blocks.

use serde_json::Value;

const ISSUER_HOST_KEY: &str = "_issuer_kind";
const ISSUER_MODEL_KEY: &str = "_issuer_model";

fn is_thinking_block(block: &Value) -> bool {
    matches!(
        block.get("type").and_then(Value::as_str),
        Some("thinking" | "redacted_thinking")
    )
}

/// Extracts the normalized lowercase host name from a provider base URL.
pub(crate) fn issuer_host_from_base_url(base_url: Option<&str>) -> Option<String> {
    let raw = base_url?.trim();
    if raw.is_empty() {
        return None;
    }
    reqwest::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
}

/// Tags thinking blocks with the issuer host and wire model that signed them.
pub(crate) fn tag_anthropic_blocks_with_issuer(
    blocks: Vec<Value>,
    base_url: Option<&str>,
    model: Option<&str>,
) -> Vec<Value> {
    let host = issuer_host_from_base_url(base_url);
    let model = model.map(str::trim).filter(|m| !m.is_empty());
    if host.is_none() && model.is_none() {
        return blocks;
    }
    blocks
        .into_iter()
        .map(|mut block| {
            if let Some(obj) = is_thinking_block(&block)
                .then(|| block.as_object_mut())
                .flatten()
            {
                if let Some(ref h) = host {
                    obj.insert(ISSUER_HOST_KEY.to_string(), Value::String(h.clone()));
                }
                if let Some(m) = model {
                    obj.insert(ISSUER_MODEL_KEY.to_string(), Value::String(m.to_string()));
                }
            }
            block
        })
        .collect()
}

fn block_issuer_matches(
    block: &Value,
    target_host: Option<&str>,
    target_model: Option<&str>,
) -> bool {
    if let Some(host) = block.get(ISSUER_HOST_KEY).and_then(Value::as_str) {
        if !target_host.is_some_and(|t| t.eq_ignore_ascii_case(host)) {
            return false;
        }
    }
    if let Some(model) = block.get(ISSUER_MODEL_KEY).and_then(Value::as_str) {
        if target_model != Some(model) {
            return false;
        }
    }
    true
}

/// Returns sanitized replay blocks when their issuer metadata matches the
/// target endpoint and model (or when legacy blocks carry no issuer tags).
/// Returns `None` on mismatch so callers rebuild clean text/tool_use blocks
/// without foreign thinking signatures.
pub(crate) fn filter_anthropic_blocks_for_issuer(
    blocks: &[Value],
    base_url: Option<&str>,
    model: Option<&str>,
) -> Option<Vec<Value>> {
    let target_host = issuer_host_from_base_url(base_url);
    let target_model = model.map(str::trim).filter(|m| !m.is_empty());
    let mut cleaned = Vec::with_capacity(blocks.len());
    for block in blocks {
        if !block.is_object() {
            continue;
        }
        if !block_issuer_matches(block, target_host.as_deref(), target_model) {
            return None;
        }
        let mut copy = block.clone();
        if let Some(obj) = copy.as_object_mut() {
            obj.remove(ISSUER_HOST_KEY);
            obj.remove(ISSUER_MODEL_KEY);
        }
        cleaned.push(copy);
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tagged_thinking_blocks_replay_only_to_matching_issuer_host_and_model() {
        let raw = vec![
            json!({"type": "thinking", "thinking": "plan", "signature": "sig-1"}),
            json!({"type": "tool_use", "id": "toolu_1", "name": "read_file", "input": {}}),
        ];
        let tagged = tag_anthropic_blocks_with_issuer(
            raw,
            Some("https://api.anthropic.com"),
            Some("claude-opus-4-6"),
        );
        assert_eq!(tagged[0]["_issuer_kind"], "api.anthropic.com");
        assert_eq!(tagged[0]["_issuer_model"], "claude-opus-4-6");
        assert!(tagged[1].get("_issuer_kind").is_none());

        // Matching host & model strips internal issuer tags before sending.
        let matched = filter_anthropic_blocks_for_issuer(
            &tagged,
            Some("https://API.ANTHROPIC.COM/v1"),
            Some("claude-opus-4-6"),
        )
        .expect("matching issuer replays");
        assert_eq!(matched.len(), 2);
        assert!(matched[0].get("_issuer_kind").is_none());
        assert!(matched[0].get("_issuer_model").is_none());
        assert_eq!(matched[0]["signature"], "sig-1");

        // Mismatched host, mismatched model, or unknown target drops blocks.
        assert!(filter_anthropic_blocks_for_issuer(
            &tagged,
            Some("https://api.kimi.com/coding"),
            Some("claude-opus-4-6"),
        )
        .is_none());
        assert!(filter_anthropic_blocks_for_issuer(
            &tagged,
            Some("https://api.anthropic.com"),
            Some("claude-sonnet-4-6"),
        )
        .is_none());
        assert!(filter_anthropic_blocks_for_issuer(&tagged, None, None).is_none());
    }

    #[test]
    fn legacy_untagged_blocks_still_replay_and_non_objects_are_skipped() {
        let legacy = vec![
            json!("ignore-me"),
            json!({"type": "thinking", "thinking": "old", "signature": "sig-old"}),
        ];
        let out = filter_anthropic_blocks_for_issuer(&legacy, Some(" "), None)
            .expect("legacy blocks replay");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["signature"], "sig-old");
        assert!(filter_anthropic_blocks_for_issuer(&[json!("only-str")], None, None).is_none());
        let untagged = tag_anthropic_blocks_with_issuer(legacy.clone(), None, None);
        assert_eq!(untagged, legacy);
        let host_only = tag_anthropic_blocks_with_issuer(
            vec![json!({"type": "thinking", "thinking": "h"})],
            Some("https://api.anthropic.com"),
            None,
        );
        assert_eq!(host_only[0][ISSUER_HOST_KEY], "api.anthropic.com");
    }
}
