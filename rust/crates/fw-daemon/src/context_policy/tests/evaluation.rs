use crate::context_policy::*;

#[test]
fn policy_defaults_and_range_boundaries() {
    let default = ContextPolicy::default();
    assert_eq!(default.auto_compact_threshold_pct, 85);
    assert_eq!(default.auto_clear_threshold_pct, Some(60));
    for (model, clear, compact) in [
        ("claude-opus-5-6", 120_000, 175_000),
        ("gpt-6.2-sol", 100_000, 160_000),
        ("gemini-4-neon", 150_000, 190_000),
    ] {
        let p = default.effective_for_context(Some(model), None, None, 400_000);
        assert_eq!(p.auto_clear_threshold_tokens, Some(clear), "{model}");
        assert_eq!(p.auto_compact_threshold_tokens, Some(compact), "{model}");
        assert!(clear + MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= compact);
        assert_eq!(
            serde_json::from_value::<ContextPolicy>(serde_json::to_value(&p).unwrap()).unwrap(),
            p
        );
    }
    assert_eq!(default.context_window_k_tokens, None);
    assert_eq!(default.compact_rearm_pct, Some(60));
    assert!(default.auto_compact_enabled && default.auto_clear_enabled);
    assert!(default.auto_bookmark_enabled && default.auto_restore_enabled);
    assert_eq!(default.compaction_model, None);
    assert_eq!(default.compaction_max_output_tokens, None);
    assert_eq!(default.validate(), Ok(()));
    for (threshold, window, expected_threshold, expected_window) in
        [(0, 0, 50, 8), (255, u32::MAX, 95, 2000)]
    {
        let policy = ContextPolicy {
            auto_compact_threshold_pct: threshold,
            auto_clear_threshold_pct: Some(40),
            context_window_k_tokens: Some(window),
            ..default.clone()
        };
        assert!(policy.validate().is_err());
        let clamped = policy.clamped();
        assert_eq!(clamped.validate(), Ok(()));
        assert_eq!(clamped.auto_compact_threshold_pct, expected_threshold);
        assert_eq!(clamped.context_window_k_tokens, Some(expected_window));
    }
    assert!(
        ContextPolicy {
            auto_clear_trigger: AutoClearTrigger::AfterIdleMinutes(0),
            ..default
        }
        .validate()
        .is_err()
    );
}

#[test]
fn usage_respects_configured_and_model_limits() {
    let default = ContextPolicy::default();
    let custom = ContextPolicy {
        context_window_k_tokens: Some(32),
        ..default.clone()
    };
    assert_eq!(default.usage_pct(30_400, 64_000), Some(47));
    assert_eq!(custom.usage_pct(30_400, 64_000), Some(95));
    assert_eq!(custom.usage_pct(30_400, 16_000), Some(100));
    assert_eq!(custom.usage_pct(1, 0), None);
    assert_eq!(default.usage_pct(u64::MAX, u64::MAX), Some(100));
}

#[test]
fn evaluates_clear_triggers_and_compact_precedence() {
    use AutoClearTrigger::*;
    use ContextAction::*;
    let enabled = ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        auto_clear_threshold_pct: Some(60),
        auto_compact_threshold_pct: 85,
        ..ContextPolicy::default()
    };
    for (trigger, usage, idle, handoff, expected) in [
        (AfterTaskHandoff, 60, 0, false, ClearWithHandoff),
        (AfterTaskHandoff, 10, 0, true, ClearWithHandoff),
        (At95PctFull, 59, 60, true, None),
        (At95PctFull, 60, 0, false, ClearWithHandoff),
        (AfterIdleMinutes(30), 59, 29, true, None),
        (AfterIdleMinutes(30), 10, 30, false, ClearWithHandoff),
        (ManualOnly, 59, 60, true, None),
        (ManualOnly, 60, 60, true, ClearWithHandoff),
    ] {
        let policy = ContextPolicy {
            auto_clear_trigger: trigger,
            ..enabled.clone()
        };
        assert_eq!(
            evaluate_context_action(&policy, Some(usage), idle, handoff),
            expected
        );
    }
    assert_eq!(
        evaluate_context_action(&ContextPolicy::default(), Some(100), 60, true),
        ClearWithHandoff
    );
    let disabled_clear = ContextPolicy {
        auto_clear_enabled: false,
        ..enabled
    };
    assert_eq!(
        evaluate_context_action(&disabled_clear, Some(85), 60, true),
        Compact
    );
}

#[test]
fn unknown_usage_pct_never_triggers_clear_or_compact() {
    use AutoClearTrigger::*;
    let enabled = ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        ..ContextPolicy::default()
    };
    for trigger in [
        AfterTaskHandoff,
        At95PctFull,
        AfterIdleMinutes(1),
        ManualOnly,
    ] {
        let policy = ContextPolicy {
            auto_clear_trigger: trigger,
            ..enabled.clone()
        };
        assert_eq!(
            evaluate_context_action(&policy, None, 60, true),
            ContextAction::None
        );
        assert_eq!(
            evaluate_context_action(&policy, policy.usage_pct(10_000, 0), 60, true),
            ContextAction::None
        );
    }
}

#[test]
fn hysteresis_deadband_prevents_repeated_compaction_until_rearmed() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 85,
        auto_clear_enabled: false,
        compact_rearm_pct: Some(65),
        ..ContextPolicy::default()
    };
    assert_eq!(policy.validate(), Ok(()));
    let mut hyst = CompactionHysteresis::armed();

    // Below threshold -> None, remains armed.
    assert_eq!(
        evaluate_context_action_with_hysteresis(&policy, Some(84), 0, false, &mut hyst),
        ContextAction::None
    );
    assert!(hyst.is_armed());

    // Crosses upper threshold -> Compact fires and disarms latch.
    assert_eq!(
        evaluate_context_action_with_hysteresis(&policy, Some(85), 0, false, &mut hyst),
        ContextAction::Compact
    );
    assert!(!hyst.is_armed());

    // Staying at/above threshold or hovering in deadband (66..=85) does NOT re-fire.
    for pct in [88, 85, 75, 66, 86] {
        assert_eq!(
            evaluate_context_action_with_hysteresis(&policy, Some(pct), 0, false, &mut hyst),
            ContextAction::None,
            "pct={pct}"
        );
        assert!(!hyst.is_armed());
    }

    // Dropping to/below compact_rearm_pct rearms the latch.
    assert_eq!(
        evaluate_context_action_with_hysteresis(&policy, Some(65), 0, false, &mut hyst),
        ContextAction::None
    );
    assert!(hyst.is_armed());

    // Next crossing of upper threshold fires Compact again.
    assert_eq!(
        evaluate_context_action_with_hysteresis(&policy, Some(86), 0, false, &mut hyst),
        ContextAction::Compact
    );
    assert!(!hyst.is_armed());
}

#[test]
fn validates_compaction_offload_model_tokens_and_rearm_bounds() {
    let base = ContextPolicy::default();

    // Valid cheap/local compaction offload settings.
    let valid = ContextPolicy {
        compact_rearm_pct: Some(65),
        compaction_model: Some("bonsai-2.5-27b".into()),
        compaction_max_output_tokens: Some(1024),
        ..base.clone()
    };
    assert_eq!(valid.validate(), Ok(()));

    // Forbidden model rejected fail-closed.
    let forbidden = ContextPolicy {
        compaction_model: Some("gemini-4-blocked".into()),
        ..base.clone()
    };
    assert!(forbidden.validate().is_err());

    // Blank / whitespace model rejected.
    for bad_model in ["", "   ", " bonsai-2.5-27b", "bad model"] {
        let p = ContextPolicy {
            compaction_model: Some(bad_model.into()),
            ..base.clone()
        };
        assert!(p.validate().is_err(), "model={bad_model:?}");
    }

    // Rearm watermark out of range (below 30 or >= threshold) rejected.
    for bad_rearm in [0, 29, 85, 95] {
        let p = ContextPolicy {
            compact_rearm_pct: Some(bad_rearm),
            ..base.clone()
        };
        assert!(p.validate().is_err(), "rearm={bad_rearm}");
        assert_eq!(p.clamped().validate(), Ok(()));
    }

    // Compaction max output tokens out of 256..=8192 rejected.
    for bad_tokens in [0, 255, 8193, 100_000] {
        let p = ContextPolicy {
            compaction_max_output_tokens: Some(bad_tokens),
            ..base.clone()
        };
        assert!(p.validate().is_err(), "tokens={bad_tokens}");
        assert_eq!(p.clamped().validate(), Ok(()));
    }

    // Legacy JSON without new optional fields still deserializes cleanly.
    let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
    let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.compact_rearm_pct, None);
    assert_eq!(parsed.compaction_model, None);
    assert_eq!(parsed.compaction_max_output_tokens, None);
    assert_eq!(parsed.validate(), Ok(()));
}

#[test]
fn clamp_max_output_tokens_respects_window_headroom_and_bounds() {
    let default = ContextPolicy::default();
    let custom = ContextPolicy {
        context_window_k_tokens: Some(32),
        ..default.clone()
    };

    // Plenty of headroom: requested value passes through unchanged.
    assert_eq!(
        clamp_max_output_tokens(&default, 4096, 10_000, 64_000, 512),
        Some(4096)
    );

    // High-fill thread: clamped to remaining headroom (32_000 - 30_000 - 500 = 1500).
    assert_eq!(
        clamp_max_output_tokens(&custom, 4096, 30_000, 128_000, 500),
        Some(1500)
    );

    // Model limit smaller than configured window: model limit wins (16_000 - 15_000 - 200 = 800).
    assert_eq!(
        clamp_max_output_tokens(&custom, 4096, 15_000, 16_000, 200),
        Some(800)
    );

    // Window exhausted (exact or overflow): returns None fail-closed.
    assert_eq!(
        clamp_max_output_tokens(&custom, 4096, 31_500, 128_000, 500),
        None
    );
    assert_eq!(
        clamp_max_output_tokens(&custom, 4096, 40_000, 128_000, 500),
        None
    );

    // Unknown model window (0): passes requested through unchanged.
    assert_eq!(
        clamp_max_output_tokens(&custom, 4096, 10_000, 0, 500),
        Some(4096)
    );

    // Zero requested max_tokens: returns None.
    assert_eq!(clamp_max_output_tokens(&default, 0, 1000, 64_000, 0), None);
}

#[test]
fn token_and_clear_pct_thresholds_validate_and_reject_invalid_explicit_configs() {
    let base = ContextPolicy::default();

    // Valid token thresholds with clear + 40_000 <= compact (Claude 120K/175K, Codex 100K/160K).
    for (clear, compact) in [(120_000, 175_000), (100_000, 160_000), (150_000, 190_000)] {
        let valid = ContextPolicy {
            auto_clear_threshold_tokens: Some(clear),
            auto_compact_threshold_tokens: Some(compact),
            auto_clear_threshold_pct: Some(60),
            auto_select_window: Some(true),
            ..base.clone()
        };
        assert_eq!(valid.validate(), Ok(()), "clear={clear} compact={compact}");
    }

    // Out-of-bounds token thresholds rejected (not silently rewritten).
    for bad in [0, 3_999, 2_000_001, u64::MAX] {
        let p1 = ContextPolicy {
            auto_compact_threshold_tokens: Some(bad),
            ..base.clone()
        };
        assert!(p1.validate().is_err(), "compact_tokens={bad}");
        assert!(p1.clamped().validate().is_err(), "explicit invalid compact must not be silently rewritten");

        let p2 = ContextPolicy {
            auto_clear_threshold_tokens: Some(bad),
            ..base.clone()
        };
        assert!(p2.validate().is_err(), "clear_tokens={bad}");
        assert!(p2.clamped().validate().is_err(), "explicit invalid clear must not be silently rewritten");
    }

    // clear + 40_000 > compact rejected with clear error; clamped() does NOT silently rewrite them.
    for (clear, compact) in [
        (150_000, 155_000), // legacy Claude (5K gap < 40K)
        (180_000, 150_000), // legacy Antigravity (clear > compact)
        (100_000, 139_999), // 1 token short of 40K headroom
        (100_000, 100_000),
    ] {
        let p = ContextPolicy {
            auto_clear_threshold_tokens: Some(clear),
            auto_compact_threshold_tokens: Some(compact),
            ..base.clone()
        };
        let err = p.validate().unwrap_err();
        assert!(err.contains("40000"), "{err}");
        assert!(p.clamped().validate().is_err());
    }

    // auto_clear_threshold_pct must be 25..=94 and < auto_compact_threshold_pct (85).
    for bad_pct in [0, 24, 85, 95, 100, 255] {
        let p = ContextPolicy {
            auto_clear_threshold_pct: Some(bad_pct),
            ..base.clone()
        };
        assert!(p.validate().is_err(), "clear_pct={bad_pct}");
        assert!(p.clamped().validate().is_err());
    }

    // Legacy JSON still defaults new fields to None.
    let legacy_json = r#"{"auto_compact_enabled":true,"auto_compact_threshold_pct":85,"auto_clear_enabled":false,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
    let parsed: ContextPolicy = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(parsed.auto_compact_threshold_tokens, None);
    assert_eq!(parsed.auto_clear_threshold_tokens, None);
    assert_eq!(parsed.auto_clear_threshold_pct, None);
    assert_eq!(parsed.auto_select_window, None);
}

#[test]
fn auto_clear_and_compact_survive_offline_bookmark_mirror() {
    let dir = crate::storage::tests::TempDir::new("policy-offline");
    let path = dir.path().join("mirror.md");
    let policy = ContextPolicy {
        custom_bookmark_md_path: Some(path.to_string_lossy().into_owned()),
        auto_compact_enabled: true,
        auto_clear_enabled: true,
        auto_clear_threshold_tokens: Some(100_000),
        auto_compact_threshold_tokens: Some(160_000),
        ..Default::default()
    };
    policy.validate().unwrap();
    std::fs::create_dir(path).unwrap();
    assert!(policy.validate().is_err());
    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 100_000, 200_000, 0, false, &mut hyst),
        ContextAction::ClearWithHandoff
    );
    let compact_only = ContextPolicy {
        auto_clear_enabled: false,
        ..policy
    };
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 160_000, 200_000, 0, false, &mut hyst),
        ContextAction::Compact
    );
}

#[test]
fn evaluate_context_action_for_tokens_enforces_clear_before_compact_precedence() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 85,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_tokens: Some(100_000),
        auto_compact_threshold_tokens: Some(160_000),
        auto_clear_threshold_pct: Some(50),
        compact_rearm_pct: Some(50),
        ..ContextPolicy::default()
    };
    let mut hyst = CompactionHysteresis::armed();

    // Below clear threshold -> None.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 99_999, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );

    // At clear threshold (before compact backstop) -> ClearWithHandoff.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 100_000, 200_000, 0, false, &mut hyst),
        ContextAction::ClearWithHandoff
    );
    assert!(hyst.is_armed());

    // Works even when model_max_tokens is unknown (0) using explicit token thresholds.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 105_000, 0, 0, false, &mut hyst),
        ContextAction::ClearWithHandoff
    );

    // When auto_clear is disabled, compact backstop fires at 160K and respects hysteresis.
    let compact_only = ContextPolicy {
        auto_clear_enabled: false,
        ..policy
    };
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 159_999, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 160_000, 200_000, 0, false, &mut hyst),
        ContextAction::Compact
    );
    assert!(!hyst.is_armed());
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 160_000, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );
    // Dropping to <= 50% of compact token threshold (80_000) rearms hysteresis.
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 80_000, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );
    assert!(hyst.is_armed());
    assert_eq!(
        evaluate_context_action_for_tokens(&compact_only, 165_000, 0, 0, false, &mut hyst),
        ContextAction::Compact
    );

    // Configurable auto_clear_threshold_pct fires before compact in both evaluators.
    let pct_policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 85,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_pct: Some(60),
        ..ContextPolicy::default()
    };
    let mut pct_hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_with_hysteresis(&pct_policy, Some(59), 0, false, &mut pct_hyst),
        ContextAction::None
    );
    assert_eq!(
        evaluate_context_action_with_hysteresis(&pct_policy, Some(60), 0, false, &mut pct_hyst),
        ContextAction::ClearWithHandoff
    );
    assert_eq!(
        evaluate_context_action_for_tokens(&pct_policy, 60_000, 100_000, 0, false, &mut pct_hyst),
        ContextAction::ClearWithHandoff
    );
}

#[test]
fn small_selected_window_clears_and_never_compacts_first() {
    // Quick + Low selects 30K of a 200K model, too small for 40K of clear/compact headroom.
    for clear_pct in [Some(60), None] {
        let policy = ContextPolicy {
            auto_select_window: Some(true),
            auto_clear_threshold_tokens: Some(120_000),
            auto_compact_threshold_tokens: Some(175_000),
            auto_clear_threshold_pct: clear_pct,
            ..ContextPolicy::default()
        };
        let act = |policy: &ContextPolicy, used| {
            evaluate_context_action_for_context(
                policy,
                Some("claude-opus-5-6"),
                Some(ContextTaskKind::Quick),
                Some(ContextEffort::Low),
                used,
                200_000,
                0,
                false,
                &mut CompactionHysteresis::armed(),
            )
        };
        let effective = policy.effective_for_context(
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            200_000,
        );
        assert_eq!(effective.context_window_k_tokens, Some(30));
        assert!(!effective.auto_compact_enabled);
        assert_eq!(effective.auto_compact_threshold_tokens, None);
        assert_eq!(effective.validate_persisted(), Ok(()));
        assert_eq!(act(&policy, 17_999), ContextAction::None);
        for used in [18_000, 26_000, 29_999, 40_000] {
            assert_eq!(act(&policy, used), ContextAction::ClearWithHandoff, "{used}");
        }

        // With clearing off, compaction is the only backstop and must survive.
        let compact_only = ContextPolicy {
            auto_clear_enabled: false,
            ..policy
        };
        assert_eq!(act(&compact_only, 25_499), ContextAction::None);
        assert_eq!(act(&compact_only, 25_500), ContextAction::Compact);
        let explicit = ContextPolicy {
            auto_clear_threshold_tokens: None,
            auto_compact_threshold_tokens: Some(20_000),
            ..compact_only
        };
        assert_eq!(act(&explicit, 20_000), ContextAction::Compact);
    }
}

#[test]
fn out_of_window_token_limits_never_let_percentage_compaction_run_first() {
    let policy = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..ContextPolicy::default()
    };
    // (window, first token count that clears). 85% compaction would run at 108.8K, 85K and 34K.
    for (window, first_clear) in [(128_000, 68_800), (100_000, 45_000), (40_000, 24_000)] {
        let act = |used| {
            let mut latch = CompactionHysteresis::armed();
            evaluate_context_action_for_tokens(&policy, used, window, 0, false, &mut latch)
        };
        assert_eq!(act(first_clear - 1), ContextAction::None, "window={window}");
        for used in [first_clear, window * 85 / 100, window] {
            assert_eq!(act(used), ContextAction::ClearWithHandoff, "{window}/{used}");
        }
    }
    // Limits that fit, or a window that is unknown, are used exactly as saved.
    for window in [200_000, 0] {
        let limits = policy.token_thresholds_within(window);
        assert_eq!(limits.auto_clear_threshold_tokens, Some(120_000));
        assert_eq!(limits.auto_compact_threshold_tokens, Some(175_000));
    }
}

#[test]
fn mixed_token_and_percentage_limits_always_clear_before_compacting() {
    let base = ContextPolicy::default;
    let clear_tokens = |clear| ContextPolicy {
        auto_clear_threshold_tokens: Some(clear),
        ..base()
    };
    let compact_tokens = |compact, clear_pct| ContextPolicy {
        auto_compact_threshold_tokens: Some(compact),
        auto_clear_threshold_pct: clear_pct,
        ..base()
    };
    // (policy, window, first token count that clears, compaction backstop).
    for (policy, window, first_clear, backstop) in [
        (clear_tokens(120_000), 128_000, 68_800, 108_800),
        (clear_tokens(120_000), 130_000, 70_500, 110_500),
        (clear_tokens(190_000), 200_000, 130_000, 170_000),
        (compact_tokens(100_000, Some(60)), 200_000, 60_000, 100_000),
        // Percentages alone also need the headroom, not just the right order.
        (base(), 128_000, 68_800, 108_800),
        // Too small for headroom: a 60% clear of 24K would run after a 20K compact limit.
        (compact_tokens(20_000, Some(60)), 40_000, 20_000, 20_000),
    ] {
        let act = |policy: &ContextPolicy, used| {
            let mut latch = CompactionHysteresis::armed();
            evaluate_context_action_for_tokens(policy, used, window, 0, false, &mut latch)
        };
        let label = format!("{window}/{first_clear}: {policy:?}");
        assert_eq!(act(&policy, first_clear - 1), ContextAction::None, "{label}");
        for used in [first_clear, backstop, window] {
            assert_eq!(act(&policy, used), ContextAction::ClearWithHandoff, "{label}");
        }
        // The cap moves only the clear limit. Compaction alone still starts at its own backstop.
        let no_clear = ContextPolicy {
            auto_clear_enabled: false,
            ..policy.clone()
        };
        assert_eq!(act(&no_clear, backstop - 1), ContextAction::None, "{label}");
        assert_eq!(act(&no_clear, backstop), ContextAction::Compact, "{label}");
        // With compaction off there is nothing to stay ahead of.
        let no_compact = ContextPolicy {
            auto_compact_enabled: false,
            ..policy.clone()
        };
        assert_eq!(
            no_compact
                .token_thresholds_within(window)
                .auto_clear_threshold_tokens,
            policy.auto_clear_threshold_tokens,
            "{label}"
        );
    }
}
