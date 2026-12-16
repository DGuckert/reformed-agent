use super::*;

#[test]
fn checkpoint_budget_does_not_trust_saved_token_counts() {
    let route = CompactionRouteKey::try_new("a", "b").unwrap();
    let policy = CompactionCheckpointPolicy::try_new(4, 10).unwrap();
    let mut checkpoint = policy.create_checkpoint(route.clone(), "🦀", 0).unwrap();
    assert_eq!(checkpoint.summary_tokens, 4);
    checkpoint.summary_tokens = 1;
    checkpoint.summary.push('x');
    let over = CompactionPolicyError::TokenBudgetExceeded { used: 5, limit: 4 };
    assert_eq!(policy.validate_reuse(&checkpoint, &route), Err(over));
    assert!(policy.create_checkpoint(route, "🦀x", 1).is_err());
}

#[test]
fn poisoned_meter_recovers_without_partial_updates_on_overflow() {
    let meter = PromptCacheRefreshMeter::new(true);
    let sample = CacheRefreshSample {
        cache_read_tokens: 3,
        cache_write_tokens: 2,
        cost_usd: f64::MAX,
    };
    assert!(matches!(
        meter.record("a", " ", sample),
        Err(CompactionPolicyError::InvalidRouteKey { field: "model", .. })
    ));
    assert!(std::panic::catch_unwind(|| {
        let _guard = meter.entries.lock().unwrap();
        panic!("poison test");
    })
    .is_err());
    assert_eq!(meter.record("a", "b", sample), Ok(true));
    let before = meter.snapshot();
    assert_eq!(before[0].stats.cost_usd, f64::MAX);
    assert!(matches!(
        meter.record("a", "b", sample),
        Err(CompactionPolicyError::InvalidCost { .. })
    ));
    assert_eq!(meter.snapshot(), before);
    assert_eq!(meter.reset(), 1);
    assert!(meter.snapshot().is_empty());
}

#[test]
fn route_key_normalizes_and_enforces_exact_length_and_control_bounds() {
    let key = CompactionRouteKey::try_new(" Anthropic ", " Managed/Pro ").expect("valid key");
    assert_eq!(key.provider, "anthropic");
    assert_eq!(key.route, "managed/pro");

    let max_len = "a".repeat(MAX_ROUTE_KEY_CHARS);
    assert!(CompactionRouteKey::try_new(&max_len, "r").is_ok());

    let too_long = "a".repeat(MAX_ROUTE_KEY_CHARS + 1);
    assert_eq!(
        CompactionRouteKey::try_new(&too_long, "r"),
        Err(CompactionPolicyError::InvalidRouteKey {
            field: "provider",
            detail: "exceeds maximum length",
        })
    );
    assert_eq!(
        CompactionRouteKey::try_new("   ", "r"),
        Err(CompactionPolicyError::InvalidRouteKey {
            field: "provider",
            detail: "must not be empty",
        })
    );
    assert_eq!(
        CompactionRouteKey::try_new("openai", "bad\nroute"),
        Err(CompactionPolicyError::InvalidRouteKey {
            field: "route",
            detail: "contains control characters",
        })
    );
}

#[test]
fn checkpoint_policy_enforces_budgets_and_refuses_cross_route_reuse_after_reload() {
    let defaults = CompactionCheckpointPolicy::default();
    assert_eq!(defaults.max_summary_tokens, DEFAULT_MAX_SUMMARY_TOKENS);
    assert_eq!(defaults.max_summary_chars, DEFAULT_MAX_SUMMARY_CHARS);

    assert_eq!(
        CompactionCheckpointPolicy::try_new(0, 100),
        Err(CompactionPolicyError::InvalidBudget {
            field: "max_summary_tokens",
        })
    );
    assert_eq!(
        CompactionCheckpointPolicy::try_new(100, 0),
        Err(CompactionPolicyError::InvalidBudget {
            field: "max_summary_chars",
        })
    );

    let policy = CompactionCheckpointPolicy::try_new(50, 10).expect("policy");
    let route_a = CompactionRouteKey::try_new("anthropic", "subscription-a").expect("route a");
    let route_b = CompactionRouteKey::try_new("openai", "api-b").expect("route b");

    // Exact boundary values succeed.
    let exact = policy
        .create_checkpoint(route_a.clone(), "0123456789", 50)
        .expect("exact boundary");
    assert_eq!(exact.summary_tokens, 50);
    assert_eq!(exact.summary_chars, 10);

    // One over either boundary fails.
    assert_eq!(
        policy.create_checkpoint(route_a.clone(), "0123456789", 51),
        Err(CompactionPolicyError::TokenBudgetExceeded {
            used: 51,
            limit: 50,
        })
    );
    assert_eq!(
        policy.create_checkpoint(route_a.clone(), "0123456789X", 10),
        Err(CompactionPolicyError::CharBudgetExceeded {
            used: 11,
            limit: 10,
        })
    );

    // Round-trip through JSON (simulating restart reload) and validate route pinning.
    let wire = serde_json::to_string(&exact).expect("serialize");
    let reloaded: CompactionCheckpoint = serde_json::from_str(&wire).expect("deserialize");
    assert_eq!(policy.validate_reuse(&reloaded, &route_a), Ok(()));
    assert_eq!(
        policy.validate_reuse(&reloaded, &route_b),
        Err(CompactionPolicyError::RouteMismatch {
            expected: route_a.clone(),
            actual: route_b,
        })
    );

    // Reloaded checkpoint exceeding tighter policy budgets is refused.
    let tighter = CompactionCheckpointPolicy::try_new(40, 10).expect("tighter");
    assert_eq!(
        tighter.validate_reuse(&reloaded, &route_a),
        Err(CompactionPolicyError::TokenBudgetExceeded {
            used: 50,
            limit: 40,
        })
    );
    let mut tampered = reloaded;
    tampered.summary_chars = 12;
    assert_eq!(
        policy.validate_reuse(&tampered, &route_a),
        Err(CompactionPolicyError::CharBudgetExceeded {
            used: 12,
            limit: 10,
        })
    );
}

#[test]
fn cache_refresh_meter_is_opt_in_sorted_poison_safe_and_resettable() {
    let meter = PromptCacheRefreshMeter::default();
    assert!(!meter.is_enabled());
    let sample = CacheRefreshSample {
        cache_write_tokens: 1_000,
        cache_read_tokens: 250,
        cost_usd: 0.015,
    };
    assert_eq!(meter.record("openai", "gpt-5.5", sample), Ok(false));
    assert!(meter.snapshot().is_empty());

    meter.set_enabled(true);
    assert!(meter.is_enabled());
    assert_eq!(meter.record("OpenAI", "GPT-5.5", sample), Ok(true));
    assert_eq!(
        meter.record(
            "anthropic",
            "sonnet",
            CacheRefreshSample {
                cache_write_tokens: 500,
                cache_read_tokens: 0,
                cost_usd: 0.0,
            }
        ),
        Ok(true)
    );
    assert_eq!(
        meter.record(
            "openai",
            "gpt-5.5",
            CacheRefreshSample {
                cache_write_tokens: 200,
                cache_read_tokens: 300,
                cost_usd: 0.005,
            }
        ),
        Ok(true)
    );

    // Rejects negative, NaN, infinite costs and invalid keys.
    assert!(matches!(
        meter.record(
            "openai",
            "gpt-5.5",
            CacheRefreshSample {
                cache_write_tokens: 1,
                cache_read_tokens: 1,
                cost_usd: -0.001,
            }
        ),
        Err(CompactionPolicyError::InvalidCost { .. })
    ));
    assert!(matches!(
        meter.record(
            "openai",
            "gpt-5.5",
            CacheRefreshSample {
                cache_write_tokens: 1,
                cache_read_tokens: 1,
                cost_usd: f64::NAN,
            }
        ),
        Err(CompactionPolicyError::InvalidCost { .. })
    ));
    assert!(matches!(
        meter.record("", "gpt-5.5", sample),
        Err(CompactionPolicyError::InvalidRouteKey {
            field: "provider",
            ..
        })
    ));

    // Snapshot is deterministically sorted by (provider, model).
    let snap = meter.snapshot();
    assert_eq!(snap.len(), 2);
    assert_eq!(snap[0].key.provider, "anthropic");
    assert_eq!(snap[0].key.model, "sonnet");
    assert_eq!(snap[0].stats.refreshes, 1);
    assert_eq!(snap[0].stats.cache_write_tokens, 500);
    assert_eq!(snap[0].stats.cache_read_tokens, 0);
    assert!((snap[0].stats.cost_usd - 0.0).abs() < 1e-12);

    assert_eq!(snap[1].key.provider, "openai");
    assert_eq!(snap[1].key.model, "gpt-5.5");
    assert_eq!(snap[1].stats.refreshes, 2);
    assert_eq!(snap[1].stats.cache_write_tokens, 1_200);
    assert_eq!(snap[1].stats.cache_read_tokens, 550);
    assert!((snap[1].stats.cost_usd - 0.020).abs() < 1e-12);

    // Explicit reset returns cleared key count and empties snapshot.
    assert_eq!(meter.reset(), 2);
    assert_eq!(meter.reset(), 0);
    assert!(meter.snapshot().is_empty());

    // Direct constructor starts enabled when requested.
    let enabled_meter = PromptCacheRefreshMeter::new(true);
    assert!(enabled_meter.is_enabled());
}
