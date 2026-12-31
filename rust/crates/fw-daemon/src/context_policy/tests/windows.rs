use crate::context_policy::*;

#[test]
fn recommended_context_window_k_tokens_scales_by_task_model_and_effort() {
    // Unknown or sub-minimum model capacity -> None.
    assert_eq!(
        recommended_context_window_k_tokens(ContextTaskKind::Standard, 0, ContextEffort::Medium),
        None
    );
    assert_eq!(
        recommended_context_window_k_tokens(ContextTaskKind::Standard, 4_000, ContextEffort::High),
        None
    );

    // 200K model scales monotonically across tasks and effort.
    let quick_low =
        recommended_context_window_k_tokens(ContextTaskKind::Quick, 200_000, ContextEffort::Low)
            .unwrap();
    let quick_med =
        recommended_context_window_k_tokens(ContextTaskKind::Quick, 200_000, ContextEffort::Medium)
            .unwrap();
    let std_med = recommended_context_window_k_tokens(
        ContextTaskKind::Standard,
        200_000,
        ContextEffort::Medium,
    )
    .unwrap();
    let std_high = recommended_context_window_k_tokens(
        ContextTaskKind::Standard,
        200_000,
        ContextEffort::High,
    )
    .unwrap();
    let deep_max = recommended_context_window_k_tokens(
        ContextTaskKind::DeepResearch,
        200_000,
        ContextEffort::Max,
    )
    .unwrap();
    let long_max = recommended_context_window_k_tokens(
        ContextTaskKind::LongSession,
        200_000,
        ContextEffort::Max,
    )
    .unwrap();

    assert_eq!(quick_low, 30);
    assert_eq!(quick_med, 50);
    assert_eq!(std_med, 100);
    assert_eq!(std_high, 130);
    assert_eq!(deep_max, 200);
    assert_eq!(long_max, 200);

    // Huge model capacity clamps to policy 2000 K ceiling and stays valid.
    let huge = recommended_context_window_k_tokens(
        ContextTaskKind::LongSession,
        10_000_000,
        ContextEffort::Max,
    )
    .unwrap();
    assert_eq!(huge, 2000);
    let p = ContextPolicy {
        context_window_k_tokens: Some(huge),
        ..ContextPolicy::default()
    };
    assert_eq!(p.validate(), Ok(()));

    // Small 16K model never exceeds model capacity and stays >= 8K.
    let small =
        recommended_context_window_k_tokens(ContextTaskKind::Quick, 16_000, ContextEffort::Low)
            .unwrap();
    assert_eq!(small, 8);
}

#[test]
fn warm_cache_compact_defaults_bounds_and_decision_helper() {
    let default = ContextPolicy::default();
    assert_eq!(default.warm_cache_compact_ttl_secs, None);
    assert_eq!(default.warm_cache_min_tokens, None);
    assert_eq!(
        default.effective_warm_cache_compact_ttl_secs(),
        DEFAULT_WARM_CACHE_TTL_SECS
    );
    assert_eq!(
        default.effective_warm_cache_min_tokens(),
        DEFAULT_WARM_CACHE_MIN_TOKENS
    );
    assert_eq!(DEFAULT_WARM_CACHE_TTL_SECS, 3600);
    assert_eq!(MIN_WARM_CACHE_TTL_SECS, 60);
    assert_eq!(MAX_WARM_CACHE_TTL_SECS, 3600);
    assert_eq!(DEFAULT_WARM_CACHE_MIN_TOKENS, 20_000);

    // Non-continue schedules never warm-compact even with huge gap and token count.
    assert!(!should_warm_cache_compact(
        false,
        MAX_WARM_CACHE_TTL_SECS,
        DEFAULT_WARM_CACHE_MIN_TOKENS * 5,
        &default
    ));

    // Gap equal to TTL (cache still warm at next run) -> false; strictly greater -> true.
    assert!(!should_warm_cache_compact(
        true,
        DEFAULT_WARM_CACHE_TTL_SECS,
        DEFAULT_WARM_CACHE_MIN_TOKENS,
        &default
    ));
    assert!(should_warm_cache_compact(
        true,
        DEFAULT_WARM_CACHE_TTL_SECS + 1,
        DEFAULT_WARM_CACHE_MIN_TOKENS,
        &default
    ));

    // Below token floor -> false; at or above floor -> true.
    assert!(!should_warm_cache_compact(
        true,
        DEFAULT_WARM_CACHE_TTL_SECS + 1,
        DEFAULT_WARM_CACHE_MIN_TOKENS - 1,
        &default
    ));

    // Custom valid TTL and token floor boundaries (60..=3600).
    for ttl in [MIN_WARM_CACHE_TTL_SECS, MAX_WARM_CACHE_TTL_SECS] {
        let custom = ContextPolicy {
            warm_cache_compact_ttl_secs: Some(ttl),
            warm_cache_min_tokens: Some(50_000),
            ..default.clone()
        };
        assert_eq!(custom.validate(), Ok(()));
        assert!(!should_warm_cache_compact(true, ttl, 50_000, &custom));
        assert!(!should_warm_cache_compact(true, ttl + 1, 49_999, &custom));
        assert!(should_warm_cache_compact(true, ttl + 1, 50_000, &custom));
    }

    // Out-of-range TTL and min_tokens fail validation, fail closed in decision helper,
    // and recover cleanly via clamped().
    for bad_ttl in [
        0,
        MIN_WARM_CACHE_TTL_SECS - 1,
        MAX_WARM_CACHE_TTL_SECS + 1,
        u64::MAX,
    ] {
        let p = ContextPolicy {
            warm_cache_compact_ttl_secs: Some(bad_ttl),
            ..default.clone()
        };
        assert!(p.validate().is_err(), "ttl={bad_ttl}");
        assert!(!should_warm_cache_compact(true, 10_000, 100_000, &p));
        let clamped = p.clamped();
        assert_eq!(clamped.validate(), Ok(()));
        let clamped_ttl = clamped.warm_cache_compact_ttl_secs.unwrap();
        assert!((MIN_WARM_CACHE_TTL_SECS..=MAX_WARM_CACHE_TTL_SECS).contains(&clamped_ttl));
    }
    for bad_min in [0, MAX_THRESHOLD_TOKENS + 1] {
        let p = ContextPolicy {
            warm_cache_min_tokens: Some(bad_min),
            ..default.clone()
        };
        assert!(p.validate().is_err(), "min_tokens={bad_min}");
        assert!(!should_warm_cache_compact(true, 10_000, 100_000, &p));
        assert_eq!(p.clamped().validate(), Ok(()));
    }

    // Legacy JSON without warm-cache fields deserializes with None defaults.
    let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
    let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.warm_cache_compact_ttl_secs, None);
    assert_eq!(parsed.warm_cache_min_tokens, None);
    assert!(parsed.threshold_overrides.is_empty());
}
