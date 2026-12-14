use crate::context_policy::*;

#[test]
fn threshold_overrides_validate_and_clamp_strict_clear_gt_compact() {
    let base = ContextPolicy {
        auto_compact_threshold_tokens: Some(80_000),
        auto_clear_threshold_tokens: Some(120_000),
        ..ContextPolicy::default()
    };

    // Valid per-model, per-task, per-effort, and combined overrides.
    let valid = ContextPolicy {
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(100_000),
                auto_clear_threshold_tokens: Some(160_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::High),
                auto_compact_threshold_tokens: Some(90_000),
                auto_clear_threshold_tokens: None, // inherits global 120_000 (> 90_000)
            },
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: Some(ContextTaskKind::Quick),
                effort: Some(ContextEffort::Low),
                auto_compact_threshold_tokens: Some(30_000),
                auto_clear_threshold_tokens: Some(50_000),
            },
        ],
        ..base.clone()
    };
    assert_eq!(valid.validate(), Ok(()));

    // Missing selector fails closed.
    let no_selector = ContextPolicy {
        threshold_overrides: vec![ContextThresholdOverride {
            model: None,
            task: None,
            effort: None,
            auto_compact_threshold_tokens: Some(50_000),
            auto_clear_threshold_tokens: Some(90_000),
        }],
        ..base.clone()
    };
    assert!(no_selector.validate().is_err());

    // Missing thresholds fails closed.
    let no_thresholds = ContextPolicy {
        threshold_overrides: vec![ContextThresholdOverride {
            model: Some("claude-sonnet-4-6".into()),
            task: None,
            effort: None,
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: None,
        }],
        ..base.clone()
    };
    assert!(no_thresholds.validate().is_err());

    // Invalid model identifier fails closed.
    for bad_model in ["", "   ", "bad model", " leadingspace"] {
        let bad = ContextPolicy {
            threshold_overrides: vec![ContextThresholdOverride {
                model: Some(bad_model.into()),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(50_000),
                auto_clear_threshold_tokens: Some(90_000),
            }],
            ..base.clone()
        };
        assert!(bad.validate().is_err(), "model={bad_model:?}");
    }

    // Auto-Clear <= Auto-Compact within override fails closed; clamped restores strict >.
    for (compact, clear) in [
        (100_000, 100_000),
        (140_000, 90_000),
        (MAX_THRESHOLD_TOKENS, MAX_THRESHOLD_TOKENS),
    ] {
        let inverted = ContextPolicy {
            threshold_overrides: vec![ContextThresholdOverride {
                model: Some("claude-sonnet-4-6".into()),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(compact),
                auto_clear_threshold_tokens: Some(clear),
            }],
            ..base.clone()
        };
        assert!(inverted.validate().is_err());
        let clamped = inverted.clamped();
        assert_eq!(clamped.validate(), Ok(()));
        let ov = &clamped.threshold_overrides[0];
        assert!(
            ov.auto_clear_threshold_tokens.unwrap() > ov.auto_compact_threshold_tokens.unwrap()
        );
    }

    // Partial override conflicting with global fallback fails closed; clamped restores validity.
    let partial_compact_too_high = ContextPolicy {
        auto_compact_threshold_tokens: None,
        auto_clear_threshold_tokens: Some(MIN_THRESHOLD_TOKENS),
        threshold_overrides: vec![ContextThresholdOverride {
            model: None,
            task: Some(ContextTaskKind::Standard),
            effort: None,
            auto_compact_threshold_tokens: Some(10_000),
            auto_clear_threshold_tokens: None,
        }],
        ..ContextPolicy::default()
    };
    assert!(partial_compact_too_high.validate().is_err());
    assert_eq!(partial_compact_too_high.clamped().validate(), Ok(()));

    let partial_clear_too_low = ContextPolicy {
        auto_compact_threshold_tokens: Some(MAX_THRESHOLD_TOKENS),
        auto_clear_threshold_tokens: None,
        threshold_overrides: vec![ContextThresholdOverride {
            model: None,
            task: None,
            effort: Some(ContextEffort::Max),
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: Some(100_000),
        }],
        ..ContextPolicy::default()
    };
    assert!(partial_clear_too_low.validate().is_err());
    assert_eq!(partial_clear_too_low.clamped().validate(), Ok(()));

    // Duplicate selector fails closed.
    let duplicate = ContextPolicy {
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: Some(ContextTaskKind::Standard),
                effort: None,
                auto_compact_threshold_tokens: Some(70_000),
                auto_clear_threshold_tokens: Some(110_000),
            },
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: Some(ContextTaskKind::Standard),
                effort: None,
                auto_compact_threshold_tokens: Some(75_000),
                auto_clear_threshold_tokens: Some(115_000),
            },
        ],
        ..base.clone()
    };
    assert!(duplicate.validate().is_err());

    // Exceeding MAX_THRESHOLD_OVERRIDES fails closed and clamped truncates.
    let too_many = ContextPolicy {
        threshold_overrides: (0..=MAX_THRESHOLD_OVERRIDES)
            .map(|i| ContextThresholdOverride {
                model: Some(format!("model-{i}")),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(50_000),
                auto_clear_threshold_tokens: Some(90_000),
            })
            .collect(),
        ..base
    };
    assert!(too_many.validate().is_err());
    let clamped_many = too_many.clamped();
    assert_eq!(
        clamped_many.threshold_overrides.len(),
        MAX_THRESHOLD_OVERRIDES
    );
    assert_eq!(clamped_many.validate(), Ok(()));
}

#[test]
fn threshold_overrides_resolve_by_specificity_and_evaluate_clear_over_compact() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_compact_threshold_tokens: Some(80_000),
        auto_clear_threshold_tokens: Some(120_000),
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: None,
                task: None,
                effort: Some(ContextEffort::Low),
                auto_compact_threshold_tokens: Some(40_000),
                auto_clear_threshold_tokens: Some(60_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::DeepResearch),
                effort: None,
                auto_compact_threshold_tokens: Some(100_000),
                auto_clear_threshold_tokens: Some(150_000),
            },
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: None,
                effort: None,
                auto_compact_threshold_tokens: Some(110_000),
                auto_clear_threshold_tokens: None, // inherits global 120_000
            },
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::Max),
                auto_compact_threshold_tokens: Some(140_000),
                auto_clear_threshold_tokens: Some(180_000),
            },
        ],
        ..ContextPolicy::default()
    };
    assert_eq!(policy.validate(), Ok(()));

    // Unmatched context uses global thresholds.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("gpt-5"),
            Some(ContextTaskKind::Standard),
            Some(ContextEffort::Medium)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(80_000),
            auto_clear_threshold_tokens: Some(120_000),
        }
    );

    // Effort-only match.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("gpt-5"),
            Some(ContextTaskKind::Standard),
            Some(ContextEffort::Low)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(40_000),
            auto_clear_threshold_tokens: Some(60_000),
        }
    );

    // Model-only beats task-only and effort-only on tie (1 selector each: model > task > effort).
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Low)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(110_000),
            auto_clear_threshold_tokens: Some(120_000),
        }
    );

    // 3-selector exact match wins over all lower-specificity rules.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(140_000),
            auto_clear_threshold_tokens: Some(180_000),
        }
    );

    // Context-aware evaluation enforces Auto-Clear > Auto-Compact per override.
    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            139_999,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::None
    );
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            140_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::Compact
    );
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            180_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::ClearWithHandoff
    );

    // Invalid policy fails closed to ContextAction::None.
    let mut invalid = policy;
    invalid.auto_clear_threshold_tokens = Some(50_000);
    assert_eq!(
        evaluate_context_action_for_context(
            &invalid,
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            190_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::None
    );
}

#[test]
fn auto_select_window_by_model_task_and_effort_in_effective_policy() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 80,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_pct: Some(90),
        auto_select_window: Some(true),
        ..ContextPolicy::default()
    };

    // Quick + Low on 200K model selects 30K window -> 24K triggers Compact, 27K triggers Clear.
    let quick_low = policy.effective_for_context(
        Some("claude-sonnet-4-6"),
        Some(ContextTaskKind::Quick),
        Some(ContextEffort::Low),
        200_000,
    );
    assert_eq!(quick_low.context_window_k_tokens, Some(30));

    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-sonnet-4-6"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            24_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::Compact
    );
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-sonnet-4-6"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            27_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::ClearWithHandoff
    );

    // DeepResearch + High on 200K model selects 180K window -> 27K is well below Compact.
    let deep_high = policy.effective_for_context(
        Some("claude-opus-4-6"),
        Some(ContextTaskKind::DeepResearch),
        Some(ContextEffort::High),
        200_000,
    );
    assert_eq!(deep_high.context_window_k_tokens, Some(180));
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-4-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::High),
            27_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::None
    );

    // Explicit context_window_k_tokens is never overwritten by auto_select_window.
    let pinned = ContextPolicy {
        context_window_k_tokens: Some(64),
        ..policy
    };
    assert_eq!(
        pinned
            .effective_for_context(
                Some("claude-opus-4-6"),
                Some(ContextTaskKind::DeepResearch),
                Some(ContextEffort::Max),
                200_000,
            )
            .context_window_k_tokens,
        Some(64)
    );
}

#[test]
fn context_policy_threshold_overrides_persistence_round_trip() {
    let dir = std::env::temp_dir().join(format!(
        "fw-context-policy-roundtrip-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_compact_threshold_pct: 80,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_compact_threshold_tokens: Some(75_000),
        auto_clear_threshold_tokens: Some(125_000),
        auto_clear_threshold_pct: Some(92),
        auto_select_window: Some(true),
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-4-6".into()),
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::High),
                auto_compact_threshold_tokens: Some(120_000),
                auto_clear_threshold_tokens: Some(170_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::Quick),
                effort: Some(ContextEffort::Low),
                auto_compact_threshold_tokens: Some(30_000),
                auto_clear_threshold_tokens: Some(50_000),
            },
        ],
        ..ContextPolicy::default()
    };

    let saved = store.set_context_policy(policy.clone()).unwrap();
    assert_eq!(saved, policy);

    // Reopen store to verify disk persistence round-trip.
    let reopened = crate::threads::ThreadStore::open(&dir).unwrap();
    assert_eq!(reopened.context_policy().unwrap(), policy);

    // Invalid override (clear <= compact) fails closed and does not overwrite persisted state.
    let mut invalid = policy.clone();
    invalid.threshold_overrides[0].auto_clear_threshold_tokens = Some(120_000);
    assert!(reopened.set_context_policy(invalid).is_err());
    assert_eq!(reopened.context_policy().unwrap(), policy);

    let _ = std::fs::remove_dir_all(&dir);
}
