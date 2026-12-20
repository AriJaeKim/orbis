use crate::context_policy::*;

#[test]
fn policy_defaults_and_range_boundaries() {
    let default = ContextPolicy::default();
    assert_eq!(default.auto_compact_threshold_pct, 85);
    for (model, tokens) in [("claude-opus-5-5", 155_000), ("gemini-4-neon", 250_000)] {
        let p = default.effective_for_context(Some(model), None, None, 400_000);
        assert_eq!(p.auto_compact_threshold_tokens, Some(tokens));
        assert_eq!(
            serde_json::from_value::<ContextPolicy>(serde_json::to_value(&p).unwrap()).unwrap(),
            p
        );
    }
    assert_eq!(default.context_window_k_tokens, None);
    assert_eq!(default.compact_rearm_pct, Some(60));
    assert_eq!(default.auto_clear_threshold_pct, Some(95));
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
        ..ContextPolicy::default()
    };
    for (trigger, usage, idle, handoff, expected) in [
        (AfterTaskHandoff, 100, 60, false, ClearWithHandoff),
        (AfterTaskHandoff, 10, 0, true, ClearWithHandoff),
        (At95PctFull, 94, 60, true, Compact),
        (At95PctFull, 95, 0, false, ClearWithHandoff),
        (AfterIdleMinutes(30), 84, 29, true, None),
        (AfterIdleMinutes(30), 95, 30, false, ClearWithHandoff),
        (ManualOnly, 84, 60, true, None),
        (ManualOnly, 85, 60, true, Compact),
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
fn token_and_clear_pct_thresholds_validate_and_clamp() {
    let base = ContextPolicy::default();

    // Valid token thresholds with Auto-Clear > Auto-Compact.
    let valid = ContextPolicy {
        auto_compact_threshold_tokens: Some(80_000),
        auto_clear_threshold_tokens: Some(120_000),
        auto_clear_threshold_pct: Some(92),
        auto_select_window: Some(true),
        ..base.clone()
    };
    assert_eq!(valid.validate(), Ok(()));

    // Out-of-bounds token thresholds rejected, clamped restores validity.
    for bad in [0, 3_999, 2_000_001, u64::MAX] {
        let p1 = ContextPolicy {
            auto_compact_threshold_tokens: Some(bad),
            ..base.clone()
        };
        assert!(p1.validate().is_err(), "compact_tokens={bad}");
        assert_eq!(p1.clamped().validate(), Ok(()));

        let p2 = ContextPolicy {
            auto_clear_threshold_tokens: Some(bad),
            ..base.clone()
        };
        assert!(p2.validate().is_err(), "clear_tokens={bad}");
        assert_eq!(p2.clamped().validate(), Ok(()));
    }

    // Auto-Clear <= Auto-Compact token threshold rejected; clamped enforces strict >.
    for (compact, clear) in [
        (100_000, 100_000),
        (120_000, 80_000),
        (2_000_000, 2_000_000),
    ] {
        let p = ContextPolicy {
            auto_compact_threshold_tokens: Some(compact),
            auto_clear_threshold_tokens: Some(clear),
            ..base.clone()
        };
        assert!(p.validate().is_err());
        let clamped = p.clamped();
        assert_eq!(clamped.validate(), Ok(()));
        assert!(
            clamped.auto_clear_threshold_tokens.unwrap()
                > clamped.auto_compact_threshold_tokens.unwrap()
        );
    }

    // auto_clear_threshold_pct must be 55..=99 and > auto_compact_threshold_pct (85).
    for bad_pct in [0, 54, 85, 100, 255] {
        let p = ContextPolicy {
            auto_clear_threshold_pct: Some(bad_pct),
            ..base.clone()
        };
        assert!(p.validate().is_err(), "clear_pct={bad_pct}");
        let clamped = p.clamped();
        assert_eq!(clamped.validate(), Ok(()));
        assert!(clamped.auto_clear_threshold_pct.unwrap() > clamped.auto_compact_threshold_pct);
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
        auto_compact_threshold_tokens: Some(60_000),
        auto_clear_threshold_tokens: Some(100_000),
        ..Default::default()
    };
    policy.validate().unwrap();
    std::fs::create_dir(path).unwrap();
    assert!(policy.validate().is_err());
    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 60_000, 200_000, 0, false, &mut hyst),
        ContextAction::Compact
    );
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 100_000, 200_000, 0, false, &mut hyst),
        ContextAction::ClearWithHandoff
    );
}

#[test]
fn evaluate_context_action_for_tokens_enforces_clear_over_compact_precedence() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 80,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_compact_threshold_tokens: Some(60_000),
        auto_clear_threshold_tokens: Some(100_000),
        compact_rearm_pct: Some(50),
        ..ContextPolicy::default()
    };
    let mut hyst = CompactionHysteresis::armed();

    // Below both thresholds -> None.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 50_000, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );

    // At compact threshold -> Compact, disarms hysteresis.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 60_000, 200_000, 0, false, &mut hyst),
        ContextAction::Compact
    );
    assert!(!hyst.is_armed());
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 80_000, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );

    // Dropping to <= 50% of compact token threshold (30_000) rearms hysteresis.
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 30_000, 200_000, 0, false, &mut hyst),
        ContextAction::None
    );
    assert!(hyst.is_armed());

    // At clear threshold -> ClearWithHandoff overrides compact and rearms hysteresis.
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
    assert_eq!(
        evaluate_context_action_for_tokens(&policy, 65_000, 0, 0, false, &mut hyst),
        ContextAction::Compact
    );

    // Configurable auto_clear_threshold_pct overrides compact in both evaluators.
    let pct_policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 80,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_pct: Some(90),
        ..ContextPolicy::default()
    };
    let mut pct_hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_with_hysteresis(&pct_policy, Some(85), 0, false, &mut pct_hyst),
        ContextAction::Compact
    );
    assert_eq!(
        evaluate_context_action_with_hysteresis(&pct_policy, Some(90), 0, false, &mut pct_hyst),
        ContextAction::ClearWithHandoff
    );
    assert_eq!(
        evaluate_context_action_for_tokens(&pct_policy, 90_000, 100_000, 0, false, &mut pct_hyst),
        ContextAction::ClearWithHandoff
    );
}
