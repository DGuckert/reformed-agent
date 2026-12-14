fn agent_for_cross_provider_build_checks() -> AgentLoop {
    let mut cfg = AgentConfig {
        model: "anthropic:claude-sonnet-4-6".into(),
        provider: Some("anthropic".into()),
        ..AgentConfig::default()
    };
    cfg.runtime_providers.insert(
        "unmapped-generic".into(),
        RuntimeProviderConfig {
            api_key: Some("stub-generic-key".into()),
            base_url: None,
            ..RuntimeProviderConfig::default()
        },
    );
    AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    )
}

#[test]
fn uppercase_openrouter_fallback_dispatches_openrouter_and_generic_without_url_is_rejected() {
    let _lock = super::tests::env_test_lock();
    let _or_key = super::tests::EnvVarGuard::set("OPENROUTER_API_KEY", "stub-openrouter-key");
    let _no_or_url = super::tests::EnvVarGuard::remove("OPENROUTER_BASE_URL");
    let agent = agent_for_cross_provider_build_checks();
    let or_cand = FallbackCandidate::parse(
        "OPENROUTER:qwen/qwen3-coder",
        "anthropic",
        &[],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let built = agent
        .build_fallback_attempt_runtime(&or_cand, None)
        .expect("OPENROUTER should build OpenRouterProvider");
    assert_eq!(built.provider_name, "openrouter");
    assert_eq!(
        AgentLoop::runtime_provider_dispatch_target(&built.provider_name),
        "openrouter"
    );

    let gen_cand = FallbackCandidate::parse(
        "unmapped-generic:some-model",
        "anthropic",
        &["unmapped-generic"],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let err = agent
        .build_fallback_attempt_runtime(&gen_cand, None)
        .err()
        .expect("generic fallback without base_url must fail closed");
    assert!(err.to_string().contains("No base URL resolved"), "{err}");
}

async fn mount_minimax_regional_servers() -> (MockServer, MockServer) {
    let primary_srv = MockServer::start().await;
    let cn_srv = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_string("global minimax down"))
        .expect(1)
        .mount(&primary_srv)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("authorization", "Bearer stub-minimax-cn-key"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_ok_body("from-minimax-cn", "MiniMax-M2.7")),
        )
        .expect(1)
        .mount(&cn_srv)
        .await;
    (primary_srv, cn_srv)
}

#[test]
fn regional_minimax_cn_fallback_preserves_distinct_endpoint_and_key() {
    let _lock = super::tests::env_test_lock();
    let _g = [
        super::tests::EnvVarGuard::remove("MINIMAX_API_KEY"),
        super::tests::EnvVarGuard::remove("MINIMAX_BASE_URL"),
        super::tests::EnvVarGuard::remove("MINIMAX_CN_API_KEY"),
        super::tests::EnvVarGuard::remove("MINIMAX_CN_BASE_URL"),
    ];
    run_async(async {
        let (primary_srv, cn_srv) = mount_minimax_regional_servers().await;
        let mut cfg = AgentConfig {
            model: "minimax:MiniMax-M2.7".into(),
            provider: Some("minimax".into()),
            api_mode: ApiMode::ChatCompletions,
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 0;
        cfg.retry.fallback_models = vec!["minimax-cn:MiniMax-M2.7".into()];
        cfg.runtime_providers.insert(
            "minimax-cn".into(),
            RuntimeProviderConfig {
                api_key: Some("stub-minimax-cn-key".into()),
                base_url: Some(format!("{}/v1", cn_srv.uri())),
                api_mode: Some(ApiMode::ChatCompletions),
                request_timeout_seconds: Some(5.0),
                ..RuntimeProviderConfig::default()
            },
        );
        let primary = Arc::new(
            OpenAiProvider::new("stub-minimax-global-key")
                .with_base_url(format!("{}/v1", primary_srv.uri()))
                .with_optional_request_timeout_seconds(Some(5.0)),
        );
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), primary);
        let resp = agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .expect("minimax-cn fallback should recover on its own endpoint and key");
        assert_eq!(resp.message.content.as_deref(), Some("from-minimax-cn"));
        primary_srv.verify().await;
        cn_srv.verify().await;
    });
}

#[test]
fn degrade_resolvers_apply_ordered_list_requirements_and_skip_active() {
    let vision_reqs = FallbackRequestRequirements {
        requires_tools: false,
        requires_vision: true,
    };
    let mut cfg = AgentConfig {
        model: "openai:gpt-4o".into(),
        provider: Some("openai".into()),
        cost_guard_degrade_model: Some("openai:gpt-4o".into()),
        ..AgentConfig::default()
    };
    cfg.retry.fallback_models = vec![
        "openrouter:qwen3-235b-a22b".into(),
        "openai:gpt-4o-mini".into(),
    ];
    cfg.retry.fallback_model = Some("openai:unknown-singleton".into());
    let strict =
        FallbackPolicy::default().with_unknown_capabilities(UnknownCapabilityPolicy::AlwaysReject);
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    )
    .with_fallback_policy(strict);
    assert_eq!(
        agent
            .resolve_cost_degrade_model_for("openai:gpt-4o", None, &vision_reqs)
            .map(|c| c.qualified_spec())
            .as_deref(),
        Some("openai:gpt-4o-mini")
    );
    assert_eq!(
        agent
            .resolve_reliability_degrade_model_for("openai:gpt-4o", None, &vision_reqs)
            .map(|c| c.qualified_spec())
            .as_deref(),
        Some("openai:gpt-4o-mini")
    );
}

#[test]
fn degrade_resolvers_preserve_routed_provider_identity_for_unqualified_fallback() {
    let _lock = super::tests::env_test_lock();
    let _no_tp = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    let mut cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        cost_guard_degrade_model: Some("claude-3-5-haiku".into()),
        ..AgentConfig::default()
    };
    cfg.retry.fallback_models = vec!["claude-3-5-haiku".into()];
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    )
    .with_primary_credential_pool(Arc::new(CredentialPool::single("openai-primary-key")));
    let mut active_route = agent.turn_route_reliability_guard("claude-sonnet-4-6".into());
    active_route.provider = Some("anthropic".into());
    let plain = FallbackRequestRequirements {
        requires_tools: false,
        requires_vision: false,
    };
    let cost_c = agent
        .resolve_cost_degrade_model_for("claude-sonnet-4-6", Some(&active_route), &plain)
        .expect("cost degrade candidate");
    let rel_c = agent
        .resolve_reliability_degrade_model_for("claude-sonnet-4-6", Some(&active_route), &plain)
        .expect("reliability degrade candidate");
    let cost_r = agent.turn_route_cost_guard_candidate(&cost_c);
    let rel_r = agent.turn_route_reliability_guard_candidate(&rel_c);
    for (cand, route) in [(&cost_c, &cost_r), (&rel_c, &rel_r)] {
        assert_eq!(cand.qualified_spec(), "anthropic:claude-3-5-haiku");
        assert_eq!(route.provider.as_deref(), Some("anthropic"));
        assert_eq!(route.model, "anthropic:claude-3-5-haiku");
        assert_eq!(route.signature.provider.as_deref(), Some("anthropic"));
        assert_eq!(route.signature.model, "anthropic:claude-3-5-haiku");
        assert!(route.credential_pool.is_none());
    }
}

#[test]
fn guard_route_preserves_colon_bearing_model_through_attempt_runtime() {
    let mut cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        ..AgentConfig::default()
    };
    cfg.runtime_providers.insert(
        "custom".into(),
        RuntimeProviderConfig {
            api_key: Some("stub-custom-key".into()),
            base_url: Some("http://127.0.0.1:9999/v1".into()),
            ..RuntimeProviderConfig::default()
        },
    );
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    );
    let cand = FallbackCandidate::parse(
        "custom:llama3:8b",
        "openai",
        &["custom"],
        FallbackCandidateSource::ExplicitList,
    )
    .unwrap();
    let route = agent.turn_route_reliability_guard_candidate(&cand);
    assert_eq!(route.provider.as_deref(), Some("custom"));
    assert_eq!(route.model, "custom:llama3:8b");
    let attempt = agent.attempt_runtime(Some(&route), route.model.as_str());
    assert!(!attempt.primary_fallback);
    assert_eq!(attempt.provider_name, "custom");
    assert_eq!(attempt.wire_model, "llama3:8b");
}

#[test]
fn cost_degrade_dedup_uses_effective_routed_provider_for_unqualified_active_model() {
    let mut cfg = AgentConfig {
        model: "openai:gpt-5.4".into(),
        provider: Some("openai".into()),
        ..AgentConfig::default()
    };
    cfg.retry.fallback_models = vec!["openai:gpt-4o-mini".into()];
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    );
    let mut active_route = agent.turn_route_reliability_guard("gpt-4o".into());
    active_route.provider = Some("anthropic".into());
    let plain = FallbackRequestRequirements {
        requires_tools: false,
        requires_vision: false,
    };
    let cand = agent
        .resolve_cost_degrade_model_for("gpt-4o", Some(&active_route), &plain)
        .expect("explicit cheaper openai fallback must be selected for anthropic routed turn");
    assert_eq!(cand.provider, "openai");
    assert_eq!(cand.model, "gpt-4o-mini");

    // Equal or more-expensive fallback models must never be selected for cost degradation.
    assert_eq!(
        agent.resolve_cost_degrade_model_for("gpt-4o-mini", Some(&active_route), &plain),
        None
    );
    let mut unpriced_cfg = AgentConfig {
        model: "openai:gpt-4o".into(),
        provider: Some("openai".into()),
        ..AgentConfig::default()
    };
    unpriced_cfg.retry.fallback_models = vec![
        "anthropic:claude-opus-4-6".into(),
        "openai:unpriced-custom-model".into(),
    ];
    let unpriced_agent = AgentLoop::new(
        unpriced_cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    );
    assert_eq!(
        unpriced_agent
            .resolve_cost_degrade_model_for("gpt-4o", None, &plain)
            .map(|c| (c.provider, c.model)),
        Some(("openai".into(), "gpt-4o-mini".into()))
    );
}

#[test]
fn degrade_resolvers_reject_unknown_singleton_under_always_reject() {
    let _lock = super::tests::env_test_lock();
    let _no_tp = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    let mut cfg = AgentConfig {
        model: "nous:primary-model".into(),
        provider: Some("nous".into()),
        ..AgentConfig::default()
    };
    cfg.retry.fallback_model = Some("nous:unknown-singleton".into());
    let strict =
        FallbackPolicy::default().with_unknown_capabilities(UnknownCapabilityPolicy::AlwaysReject);
    let agent = AgentLoop::new(
        cfg,
        Arc::new(ToolRegistry::new()),
        Arc::new(ScriptedProvider::new(Vec::new())),
    )
    .with_fallback_policy(strict);
    let plain = FallbackRequestRequirements {
        requires_tools: false,
        requires_vision: false,
    };
    assert_eq!(
        agent.resolve_cost_degrade_model_for("nous:primary-model", None, &plain),
        None
    );
    assert_eq!(
        agent.resolve_reliability_degrade_model_for("nous:primary-model", None, &plain),
        None
    );
}

#[test]
fn eager_failover_resumes_primary_retries_when_no_fallback_candidate_builds() {
    let _lock = super::tests::env_test_lock();
    let _no_tp = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    run_async(async {
        let home = tempfile::tempdir().unwrap();
        let mut cfg = AgentConfig {
            model: "nous:primary-model".into(),
            provider: Some("nous".into()),
            hermes_home: Some(home.path().to_string_lossy().into_owned()),
            isolated: true,
            code_index_enabled: false,
            ..AgentConfig::default()
        };
        cfg.retry.max_retries = 1;
        cfg.retry.base_delay_ms = 1;
        cfg.retry.max_delay_ms = 5;
        cfg.retry.fallback_models = vec!["custom:model".into()];
        let primary = Arc::new(ScriptedProvider::new(vec![
            Err(AgentError::LlmApi("429 rate limit".into())),
            ok_reply("primary-recovered-on-retry", "primary-model"),
        ]));
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), primary.clone());
        let resp = agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .expect("primary retry should run when eager failover builds zero candidates");
        assert_eq!(
            resp.message.content.as_deref(),
            Some("primary-recovered-on-retry")
        );
        assert_eq!(primary.models(), vec!["primary-model", "primary-model"]);
    });
}

fn anthropic_oauth_test_config(
    home: &std::path::Path,
    anth_uri: String,
    oauth_uri: String,
    fallbacks: Vec<String>,
) -> AgentConfig {
    let mut cfg = AgentConfig {
        model: "nous:primary-model".into(),
        provider: Some("nous".into()),
        hermes_home: Some(home.to_string_lossy().into_owned()),
        isolated: true,
        code_index_enabled: false,
        ..AgentConfig::default()
    };
    cfg.retry.max_retries = 0;
    cfg.retry.fallback_models = fallbacks;
    cfg.runtime_providers.insert(
        "anthropic".into(),
        RuntimeProviderConfig {
            base_url: Some(anth_uri),
            oauth_token_url: Some(format!("{oauth_uri}/v1/oauth/token")),
            oauth_client_id: Some("test-client".into()),
            request_timeout_seconds: Some(5.0),
            ..RuntimeProviderConfig::default()
        },
    );
    cfg
}

#[test]
fn shared_oauth_replay_tracker_limits_refreshes_per_credential_identity() {
    let _lock = super::tests::env_test_lock();
    let _no_tp = super::tests::EnvVarGuard::remove("HERMES_TOOL_PAYLOAD_FALLBACK_MODEL");
    let _anth_env = clear_anthropic_env();
    run_async(async {
        let home = seed_anthropic_oauth_home();
        let oauth_srv = mount_oauth_refresh_server().await;
        let anth_srv = MockServer::builder().start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(json!({"error": {"message": "401 unauthorized"}})),
            )
            .expect(3)
            .mount(&anth_srv)
            .await;
        let cfg = anthropic_oauth_test_config(
            home.path(),
            anth_srv.uri(),
            oauth_srv.uri(),
            vec![
                "anthropic:claude-sonnet-4-6".into(),
                "anthropic:claude-haiku-4-5".into(),
            ],
        );
        let primary = Arc::new(ScriptedProvider::new(vec![Err(AgentError::LlmApi(
            "503 primary down".into(),
        ))]));
        let agent = AgentLoop::new(cfg, Arc::new(ToolRegistry::new()), primary);
        assert!(agent
            .call_llm_with_retry_inner(&text_ctx(), &[], None, None)
            .await
            .is_err());
        oauth_srv.verify().await;
        anth_srv.verify().await;
    });
}
