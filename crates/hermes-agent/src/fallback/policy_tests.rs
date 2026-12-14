use std::sync::Arc;

use hermes_core::{JsonSchema, Message, ToolSchema};
use serde_json::json;

use super::policy::lookup_in_models_dev;
use super::*;
use crate::provider::ACP_MULTIMODAL_PREFIX;

fn sample_tool() -> ToolSchema {
    ToolSchema::new("search", "Search docs", JsonSchema::new("object"))
}

fn plain_reqs() -> FallbackRequestRequirements {
    FallbackRequestRequirements::from_request(&[Message::user("hello")], &[])
}

fn tools_reqs() -> FallbackRequestRequirements {
    FallbackRequestRequirements::from_request(&[Message::user("hello")], &[sample_tool()])
}

fn vision_reqs() -> FallbackRequestRequirements {
    let mut msg = Message::user("describe");
    msg.anthropic_content_blocks = Some(vec![json!({"type": "image", "source": {}})]);
    FallbackRequestRequirements::from_request(&[msg], &[])
}

fn sample_static_lookup() -> StaticCapabilityLookup {
    StaticCapabilityLookup::default()
        .with_model(
            "text-only-no-tools",
            ModelCapabilityProfile {
                supports_tools: false,
                supports_vision: false,
            },
        )
        .with_model(
            "tools-only",
            ModelCapabilityProfile {
                supports_tools: true,
                supports_vision: false,
            },
        )
}

#[test]
fn terminal_free_suffix_distinguishes_provider_prefixes_and_tags() {
    assert!(has_terminal_free_suffix("nvidia/nemotron:free"));
    assert!(has_terminal_free_suffix("deepseek-r1:FREE"));
    assert!(!has_terminal_free_suffix(":free"));
    assert!(!has_terminal_free_suffix("free"));
    assert!(!has_terminal_free_suffix("model:free-preview"));
    assert!(!has_terminal_free_suffix("model:free:extra"));
    assert_eq!(
        strip_terminal_free_suffix("nvidia/nemotron:free"),
        "nvidia/nemotron"
    );
    assert_eq!(strip_terminal_free_suffix(":free"), ":free");
    assert_eq!(strip_terminal_free_suffix("gpt-5.4"), "gpt-5.4");
}

fn assert_model_spec(
    default_p: &str,
    raw: &str,
    known: &[&str],
    exp_p: &str,
    exp_m: &str,
    exp_free: bool,
) {
    assert_eq!(
        parse_model_spec(default_p, raw, known),
        ParsedModelSpec {
            provider: exp_p.into(),
            model: exp_m.into(),
            is_free: exp_free,
        }
    );
}

#[test]
fn parse_model_spec_detects_terminal_free_suffixes() {
    for (def_p, raw, known, exp_p, exp_m) in [
        (
            "openrouter",
            "openrouter:nvidia/nemotron:free",
            &[][..],
            "openrouter",
            "nvidia/nemotron:free",
        ),
        (
            "openrouter",
            "nvidia/nemotron:free",
            &[][..],
            "openrouter",
            "nvidia/nemotron:free",
        ),
        (
            "openrouter",
            "deepseek-r1:free",
            &[][..],
            "openrouter",
            "deepseek-r1:free",
        ),
        (
            "openai",
            "free:nvidia/nemotron:free",
            &["free"][..],
            "free",
            "nvidia/nemotron:free",
        ),
    ] {
        assert_model_spec(def_p, raw, known, exp_p, exp_m, true);
    }
}

#[test]
fn parse_model_spec_preserves_provider_prefixes_and_edge_inputs() {
    for (def_p, raw, known, exp_p, exp_m) in [
        ("openai", "free:gpt-5.4", &["free"][..], "free", "gpt-5.4"),
        ("openai", "openrouter:free", &[][..], "openrouter", "free"),
        ("", "gpt-5.4", &[][..], "openai", "gpt-5.4"),
        ("openrouter", ":free", &[][..], "openrouter", ":free"),
        (
            "openrouter",
            "openrouter:",
            &[][..],
            "openrouter",
            "openrouter:",
        ),
        ("ollama", "llama3:8b", &[][..], "ollama", "llama3:8b"),
        (
            "openai",
            "qwen2.5:14b-instruct",
            &[][..],
            "openai",
            "qwen2.5:14b-instruct",
        ),
    ] {
        assert_model_spec(def_p, raw, known, exp_p, exp_m, false);
    }
    assert_model_spec(
        "custom-host",
        "custom-host:free",
        &["custom-host"],
        "custom-host",
        "free",
        false,
    );
}

#[test]
fn messages_contain_image_parts_inspects_structured_and_acp_payloads() {
    assert!(!messages_contain_image_parts(&[Message::user(
        "describe this image_url in plain text"
    )]));

    let mut non_obj = Message::user("text");
    non_obj.anthropic_content_blocks = Some(vec![
        json!("not-an-object"),
        json!({"type": "text", "text": "hello"}),
        json!({"type": "tool_result", "content": [{"type": "text", "text": "ok"}]}),
    ]);
    assert!(!messages_contain_image_parts(&[non_obj]));

    let mut nested = Message::user("tool");
    nested.anthropic_content_blocks = Some(vec![json!({
        "type": "tool_result",
        "content": [{"type": "input_image", "url": "data:image/png;base64,AA=="}]
    })]);
    assert!(messages_contain_image_parts(&[nested]));

    let acp_text = Message::user(format!(
        "{ACP_MULTIMODAL_PREFIX}[{{\"type\":\"text\",\"text\":\"only text\"}}]"
    ));
    assert!(!messages_contain_image_parts(&[acp_text]));

    let acp_img = Message::user(format!(
        "{ACP_MULTIMODAL_PREFIX}[{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"data:image/png;base64,AA==\"}}}}]"
    ));
    assert!(messages_contain_image_parts(&[acp_img]));
}

#[test]
fn free_tier_policy_distinguishes_explicit_and_automatic_sources() {
    let explicit_free = FallbackCandidate::parse(
        "openrouter:qwen3-235b-a22b:free",
        "openrouter",
        &[],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let dynamic_free = FallbackCandidate::parse(
        "openrouter:qwen3-235b-a22b:free",
        "openrouter",
        &[],
        FallbackCandidateSource::Dynamic,
    )
    .unwrap();
    let reqs = plain_reqs();
    let lookup = DefaultCapabilityLookup;

    let explicit_only = FallbackPolicy::default();
    assert_eq!(
        evaluate_fallback_candidate(&explicit_free, &reqs, &explicit_only, &lookup),
        Ok(())
    );
    assert_eq!(
        evaluate_fallback_candidate(&dynamic_free, &reqs, &explicit_only, &lookup),
        Err(FallbackRejection::AutomaticFreeTierDisallowed)
    );

    let deny_all = FallbackPolicy::default().with_free_tier(FreeTierPolicy::DenyAll);
    assert_eq!(
        evaluate_fallback_candidate(&explicit_free, &reqs, &deny_all, &lookup),
        Err(FallbackRejection::FreeTierDisallowed)
    );
    assert_eq!(
        evaluate_fallback_candidate(&dynamic_free, &reqs, &deny_all, &lookup),
        Err(FallbackRejection::FreeTierDisallowed)
    );

    let allow_all = FallbackPolicy::default().with_free_tier(FreeTierPolicy::AllowAll);
    assert_eq!(
        evaluate_fallback_candidate(&dynamic_free, &reqs, &allow_all, &lookup),
        Ok(())
    );
}

#[test]
fn capability_policy_gates_tools_and_vision_requirements() {
    let lookup = sample_static_lookup();
    let no_tools = FallbackCandidate::parse(
        "openai:text-only-no-tools",
        "openai",
        &[],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let tools_only = FallbackCandidate::parse(
        "openai:vendor/tools-only",
        "openai",
        &[],
        FallbackCandidateSource::ExplicitSingleton,
    )
    .unwrap();
    let policy = FallbackPolicy::default();

    assert_eq!(
        evaluate_fallback_candidate(&no_tools, &plain_reqs(), &policy, &lookup),
        Ok(())
    );
    assert_eq!(
        evaluate_fallback_candidate(&no_tools, &tools_reqs(), &policy, &lookup),
        Err(FallbackRejection::MissingToolSupport)
    );
    assert_eq!(
        evaluate_fallback_candidate(&tools_only, &vision_reqs(), &policy, &lookup),
        Err(FallbackRejection::MissingVisionSupport)
    );
}

#[test]
fn unknown_capability_policy_covers_fail_closed_always_reject_and_allow() {
    let lookup = sample_static_lookup();
    let unknown = FallbackCandidate::parse(
        "openai:mystery-model",
        "openai",
        &[],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let fail_closed = FallbackPolicy::default();
    assert_eq!(
        evaluate_fallback_candidate(&unknown, &plain_reqs(), &fail_closed, &lookup),
        Ok(())
    );
    assert_eq!(
        evaluate_fallback_candidate(&unknown, &tools_reqs(), &fail_closed, &lookup),
        Err(FallbackRejection::UnknownCapabilitiesForRequirements)
    );
    assert_eq!(
        evaluate_fallback_candidate(&unknown, &vision_reqs(), &fail_closed, &lookup),
        Err(FallbackRejection::UnknownCapabilitiesForRequirements)
    );

    let always_reject =
        FallbackPolicy::default().with_unknown_capabilities(UnknownCapabilityPolicy::AlwaysReject);
    assert_eq!(
        evaluate_fallback_candidate(&unknown, &plain_reqs(), &always_reject, &lookup),
        Err(FallbackRejection::UnknownCapabilities)
    );
    let allow_unknown =
        FallbackPolicy::default().with_unknown_capabilities(UnknownCapabilityPolicy::AllowUnknown);
    assert_eq!(
        evaluate_fallback_candidate(&unknown, &tools_reqs(), &allow_unknown, &lookup),
        Ok(())
    );
}

fn parse_cand(raw: &str, src: FallbackCandidateSource) -> FallbackCandidate {
    FallbackCandidate::parse(raw, "openai", &[], src).unwrap()
}

fn cap(tools: bool, vision: bool) -> ModelCapabilityProfile {
    ModelCapabilityProfile {
        supports_tools: tools,
        supports_vision: vision,
    }
}

#[test]
fn default_capability_lookup_covers_core_builtin_and_models_dev_snapshots() {
    let lookup = DefaultCapabilityLookup;
    assert_eq!(
        lookup.lookup("openrouter", "openai/gpt-5.4:free"),
        Some(cap(true, true))
    );
    assert_eq!(
        lookup.lookup("openrouter", "qwen/qwen3-235b-a22b:free"),
        Some(cap(true, false))
    );
    assert_eq!(
        lookup.lookup("openai", "gpt-4o-mini"),
        Some(cap(true, true))
    );
    assert_eq!(
        lookup.lookup("nous", "nousresearch/hermes-4-70b"),
        Some(cap(true, false))
    );
    assert_eq!(lookup.lookup("custom", "unregistered-fixture-model"), None);

    let tmp = tempfile::tempdir().expect("tempdir");
    let client = hermes_intelligence::models_dev::ModelsDevClient::new(
        "https://127.0.0.1/unused",
        tmp.path().join("cache.json"),
    );
    client.seed_cache(json!({
        "deepseek": { "models": { "fixture-dev-model": {
            "tool_call": true, "attachment": false, "modalities": { "input": ["text"] }
        } } }
    }));
    assert_eq!(
        lookup_in_models_dev(&client, "deepseek", "fixture-dev-model"),
        Some(cap(true, false))
    );
}

#[test]
fn filter_candidates_preserves_order_dedups_case_insensitively_and_skips_active() {
    let active = model_dedup_key("openai", "gpt-5.4");
    assert!(
        FallbackCandidate::parse("   ", "openai", &[], FallbackCandidateSource::ExplicitList)
            .is_none()
    );
    let raw = vec![
        parse_cand("OPENAI:GPT-5.4", FallbackCandidateSource::ExplicitList),
        parse_cand(
            "openrouter:qwen3-235b-a22b",
            FallbackCandidateSource::ExplicitList,
        ),
        parse_cand(
            "OPENROUTER:QWEN3-235B-A22B",
            FallbackCandidateSource::ExplicitList,
        ),
        parse_cand(
            "openai:gpt-5.4-mini",
            FallbackCandidateSource::ExplicitSingleton,
        ),
        parse_cand("openai:gpt-4o-mini", FallbackCandidateSource::Dynamic),
    ];
    let (accepted, rejected) = filter_fallback_candidates(
        raw,
        &active,
        &vision_reqs(),
        &FallbackPolicy::default(),
        &DefaultCapabilityLookup,
    );
    let accepted_raw: Vec<&str> = accepted.iter().map(|c| c.raw.as_str()).collect();
    assert_eq!(
        accepted_raw,
        vec!["openai:gpt-5.4-mini", "openai:gpt-4o-mini"]
    );
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].0.raw, "openrouter:qwen3-235b-a22b");
    assert_eq!(rejected[0].1, FallbackRejection::MissingVisionSupport);
    assert_eq!(
        rejected[0].0,
        parse_cand(
            "openrouter:qwen3-235b-a22b",
            FallbackCandidateSource::ExplicitList
        )
    );
}

#[test]
fn fallback_policy_types_implement_expected_defaults_and_debug() {
    assert_eq!(
        plain_reqs(),
        FallbackRequestRequirements {
            requires_tools: false,
            requires_vision: false
        }
    );
    assert_eq!(FreeTierPolicy::default(), FreeTierPolicy::ExplicitOnly);
    assert_eq!(
        UnknownCapabilityPolicy::default(),
        UnknownCapabilityPolicy::FailClosedWhenRequired
    );
    assert_eq!(
        FallbackCandidateSource::ExplicitList,
        FallbackCandidateSource::ExplicitList
    );
    let cand = parse_cand(
        "openrouter:qwen3-235b-a22b",
        FallbackCandidateSource::Dynamic,
    );
    assert!(!format!(
        "{:?}{:?}{:?}{:?}{:?}",
        cand,
        plain_reqs(),
        FreeTierPolicy::DenyAll,
        UnknownCapabilityPolicy::AlwaysReject,
        FallbackCandidateSource::Dynamic
    )
    .is_empty());
}

#[test]
fn fallback_chain_activate_fallback_for_skips_ineligible_candidates() {
    let primary = Arc::new(crate::OpenAiProvider::new("primary"));
    let text_only_provider = Arc::new(crate::OpenAiProvider::new("text-only"));
    let vision_provider = Arc::new(crate::OpenAiProvider::new("vision"));
    let untagged_provider = Arc::new(crate::OpenAiProvider::new("untagged"));

    let text_only = FallbackCandidate::parse(
        "openrouter:qwen3-235b-a22b",
        "openrouter",
        &[],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let vision = FallbackCandidate::parse(
        "openai:gpt-5.4-mini",
        "openai",
        &[],
        FallbackCandidateSource::ExplicitSingleton,
    )
    .unwrap();

    let chain = FallbackChain::new(primary.clone())
        .with_fallback_candidate(text_only, text_only_provider)
        .with_fallback_candidate(vision, vision_provider.clone())
        .with_fallback(untagged_provider.clone());

    assert!(Arc::ptr_eq(
        &chain.active_provider(),
        &(primary as Arc<dyn LlmProvider>)
    ));
    let policy = FallbackPolicy::default().with_allow_tool_stripping(false);
    assert!(chain.activate_fallback_for(&vision_reqs(), &policy, &DefaultCapabilityLookup));
    assert!(Arc::ptr_eq(
        &chain.active_provider(),
        &(vision_provider as Arc<dyn LlmProvider>)
    ));
    assert!(chain.activate_fallback_for(&vision_reqs(), &policy, &DefaultCapabilityLookup));
    assert!(Arc::ptr_eq(
        &chain.active_provider(),
        &(untagged_provider as Arc<dyn LlmProvider>)
    ));
    assert!(!chain.activate_fallback_for(&vision_reqs(), &policy, &DefaultCapabilityLookup));
}

#[test]
fn regional_provider_identities_and_registry_prefixes_are_preserved() {
    assert_eq!(runtime_provider_identity("minimax"), "minimax");
    assert_eq!(runtime_provider_identity("minimax-cn"), "minimax-cn");
    assert_eq!(runtime_provider_identity("minimax_cn"), "minimax-cn");
    assert_eq!(
        runtime_provider_identity("kimi-coding-cn"),
        "kimi-coding-cn"
    );
    assert_eq!(runtime_provider_identity("kimi-coding"), "kimi-coding");
    assert_ne!(
        model_dedup_key("minimax", "MiniMax-M2.7"),
        model_dedup_key("minimax-cn", "MiniMax-M2.7")
    );

    let parsed = parse_model_spec("openai", "minimax-cn:free", &[]);
    assert_eq!(parsed.provider, "minimax-cn");
    assert_eq!(parsed.model, "free");
    assert!(!parsed.is_free);
    assert!(DefaultCapabilityLookup.lookup("custom", "gpt-4o").is_none());
    assert!(DefaultCapabilityLookup
        .lookup("my-gateway", "gpt-4o")
        .is_none());
}
