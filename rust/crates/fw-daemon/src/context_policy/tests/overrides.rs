use crate::context_policy::*;

#[test]
fn threshold_overrides_validate_and_reject_headroom_violations() {
    let base = ContextPolicy {
        auto_clear_threshold_tokens: Some(100_000),
        auto_compact_threshold_tokens: Some(160_000),
        ..ContextPolicy::default()
    };

    // Valid per-model, per-task, per-effort, and combined overrides (clear + 40K <= compact).
    let valid = ContextPolicy {
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: None,
                effort: None,
                auto_clear_threshold_tokens: Some(120_000),
                auto_compact_threshold_tokens: Some(175_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::High),
                auto_clear_threshold_tokens: None, // inherits global 100_000 (+ 40K <= 150K)
                auto_compact_threshold_tokens: Some(150_000),
            },
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: Some(ContextTaskKind::Quick),
                effort: Some(ContextEffort::Low),
                auto_clear_threshold_tokens: Some(30_000),
                auto_compact_threshold_tokens: Some(80_000),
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
            auto_clear_threshold_tokens: Some(50_000),
            auto_compact_threshold_tokens: Some(100_000),
        }],
        ..base.clone()
    };
    assert!(no_selector.validate().is_err());

    // Missing thresholds fails closed.
    let no_thresholds = ContextPolicy {
        threshold_overrides: vec![ContextThresholdOverride {
            model: Some("claude-sonnet-5-5".into()),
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
                auto_clear_threshold_tokens: Some(50_000),
                auto_compact_threshold_tokens: Some(100_000),
            }],
            ..base.clone()
        };
        assert!(bad.validate().is_err(), "model={bad_model:?}");
    }

    // clear + 40_000 > compact within override fails closed and is NOT silently rewritten by clamped().
    for (clear, compact) in [
        (100_000, 100_000),
        (150_000, 155_000),
        (180_000, 150_000),
        (MAX_THRESHOLD_TOKENS, MAX_THRESHOLD_TOKENS),
    ] {
        let inverted = ContextPolicy {
            threshold_overrides: vec![ContextThresholdOverride {
                model: Some("claude-sonnet-5-5".into()),
                task: None,
                effort: None,
                auto_clear_threshold_tokens: Some(clear),
                auto_compact_threshold_tokens: Some(compact),
            }],
            ..base.clone()
        };
        assert!(inverted.validate().is_err());
        assert!(inverted.clamped().validate().is_err());
    }

    // Partial override conflicting with global fallback fails closed.
    let partial_compact_too_low = ContextPolicy {
        auto_compact_threshold_tokens: None,
        auto_clear_threshold_tokens: Some(120_000),
        threshold_overrides: vec![ContextThresholdOverride {
            model: None,
            task: Some(ContextTaskKind::Standard),
            effort: None,
            auto_compact_threshold_tokens: Some(150_000), // 120K + 40K > 150K
            auto_clear_threshold_tokens: None,
        }],
        ..ContextPolicy::default()
    };
    assert!(partial_compact_too_low.validate().is_err());

    let partial_clear_too_high = ContextPolicy {
        auto_compact_threshold_tokens: Some(160_000),
        auto_clear_threshold_tokens: None,
        threshold_overrides: vec![ContextThresholdOverride {
            model: None,
            task: None,
            effort: Some(ContextEffort::Max),
            auto_compact_threshold_tokens: None,
            auto_clear_threshold_tokens: Some(130_000), // 130K + 40K > 160K
        }],
        ..ContextPolicy::default()
    };
    assert!(partial_clear_too_high.validate().is_err());

    // Duplicate selector fails closed.
    let duplicate = ContextPolicy {
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: Some(ContextTaskKind::Standard),
                effort: None,
                auto_clear_threshold_tokens: Some(70_000),
                auto_compact_threshold_tokens: Some(120_000),
            },
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: Some(ContextTaskKind::Standard),
                effort: None,
                auto_clear_threshold_tokens: Some(75_000),
                auto_compact_threshold_tokens: Some(125_000),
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
                auto_clear_threshold_tokens: Some(50_000),
                auto_compact_threshold_tokens: Some(100_000),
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
fn threshold_overrides_resolve_by_specificity_and_evaluate_clear_before_compact() {
    let policy = ContextPolicy {
        auto_compact_enabled: true,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_tokens: Some(100_000),
        auto_compact_threshold_tokens: Some(160_000),
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: None,
                task: None,
                effort: Some(ContextEffort::Low),
                auto_clear_threshold_tokens: Some(40_000),
                auto_compact_threshold_tokens: Some(90_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::DeepResearch),
                effort: None,
                auto_clear_threshold_tokens: Some(110_000),
                auto_compact_threshold_tokens: Some(160_000),
            },
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: None,
                effort: None,
                auto_clear_threshold_tokens: Some(120_000),
                auto_compact_threshold_tokens: None, // inherits global 160_000 (120K + 40K <= 160K)
            },
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::Max),
                auto_clear_threshold_tokens: Some(130_000),
                auto_compact_threshold_tokens: Some(180_000),
            },
        ],
        ..ContextPolicy::default()
    };
    assert_eq!(policy.validate(), Ok(()));

    // Unmatched context uses global thresholds.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("gpt-6.2-sol"),
            Some(ContextTaskKind::Standard),
            Some(ContextEffort::Medium)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(160_000),
            auto_clear_threshold_tokens: Some(100_000),
        }
    );

    // Effort-only match.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("gpt-6.2-sol"),
            Some(ContextTaskKind::Standard),
            Some(ContextEffort::Low)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(90_000),
            auto_clear_threshold_tokens: Some(40_000),
        }
    );

    // Model-only beats task-only and effort-only on tie (1 selector each: model > task > effort).
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Low)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(160_000),
            auto_clear_threshold_tokens: Some(120_000),
        }
    );

    // 3-selector exact match wins over all lower-specificity rules.
    assert_eq!(
        policy.resolve_token_thresholds(
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max)
        ),
        ResolvedTokenThresholds {
            auto_compact_threshold_tokens: Some(180_000),
            auto_clear_threshold_tokens: Some(130_000),
        }
    );

    // Context-aware evaluation fires ClearWithHandoff at clear limit (130K) before compact (180K).
    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            119_999,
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
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::Max),
            130_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::ClearWithHandoff
    );

    // Invalid policy fails closed to ContextAction::None.
    let mut invalid = policy;
    invalid.auto_clear_threshold_tokens = Some(150_000); // 150K + 40K > 160K
    assert_eq!(
        evaluate_context_action_for_context(
            &invalid,
            Some("claude-opus-5-6"),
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
        auto_compact_threshold_pct: 85,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_pct: Some(60),
        auto_select_window: Some(true),
        ..ContextPolicy::default()
    };

    // Quick + Low on 200K model selects 30K window -> 18K (60%) triggers Clear.
    let quick_low = policy.effective_for_context(
        Some("claude-sonnet-5-5"),
        Some(ContextTaskKind::Quick),
        Some(ContextEffort::Low),
        200_000,
    );
    assert_eq!(quick_low.context_window_k_tokens, Some(30));

    let mut hyst = CompactionHysteresis::armed();
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-sonnet-5-5"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            17_999,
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
            Some("claude-sonnet-5-5"),
            Some(ContextTaskKind::Quick),
            Some(ContextEffort::Low),
            18_000,
            200_000,
            0,
            false,
            &mut hyst,
        ),
        ContextAction::ClearWithHandoff
    );

    // DeepResearch + High on 200K model selects 180K window -> 18K is well below Clear.
    let deep_high = policy.effective_for_context(
        Some("claude-opus-5-6"),
        Some(ContextTaskKind::DeepResearch),
        Some(ContextEffort::High),
        200_000,
    );
    assert_eq!(deep_high.context_window_k_tokens, Some(180));
    assert_eq!(
        evaluate_context_action_for_context(
            &policy,
            Some("claude-opus-5-6"),
            Some(ContextTaskKind::DeepResearch),
            Some(ContextEffort::High),
            18_000,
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
                Some("claude-opus-5-6"),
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
        auto_compact_threshold_pct: 85,
        auto_clear_enabled: true,
        auto_clear_trigger: AutoClearTrigger::ManualOnly,
        auto_clear_threshold_tokens: Some(100_000),
        auto_compact_threshold_tokens: Some(160_000),
        auto_clear_threshold_pct: Some(60),
        auto_select_window: Some(true),
        threshold_overrides: vec![
            ContextThresholdOverride {
                model: Some("claude-opus-5-6".into()),
                task: Some(ContextTaskKind::DeepResearch),
                effort: Some(ContextEffort::High),
                auto_clear_threshold_tokens: Some(120_000),
                auto_compact_threshold_tokens: Some(175_000),
            },
            ContextThresholdOverride {
                model: None,
                task: Some(ContextTaskKind::Quick),
                effort: Some(ContextEffort::Low),
                auto_clear_threshold_tokens: Some(30_000),
                auto_compact_threshold_tokens: Some(80_000),
            },
        ],
        ..ContextPolicy::default()
    };

    let saved = store.set_context_policy(policy.clone()).unwrap();
    assert_eq!(saved, policy);

    // Reopen store to verify disk persistence round-trip.
    let reopened = crate::threads::ThreadStore::open(&dir).unwrap();
    assert_eq!(reopened.context_policy().unwrap(), policy);

    // Invalid override (clear + 40K > compact) fails closed and does not overwrite persisted state.
    let mut invalid = policy.clone();
    invalid.threshold_overrides[0].auto_clear_threshold_tokens = Some(150_000);
    assert!(reopened.set_context_policy(invalid).is_err());
    assert_eq!(reopened.context_policy().unwrap(), policy);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn override_compact_must_fit_the_configured_window() {
    let with_compact = |compact| ContextPolicy {
        context_window_k_tokens: Some(100),
        threshold_overrides: vec![ContextThresholdOverride {
            model: Some("claude-opus-5-6".into()),
            task: None,
            effort: None,
            auto_clear_threshold_tokens: Some(50_000),
            auto_compact_threshold_tokens: Some(compact),
        }],
        ..ContextPolicy::default()
    };
    assert_eq!(with_compact(99_999).validate(), Ok(()));
    for compact in [100_000, 175_000] {
        assert_eq!(
            with_compact(compact).validate(),
            Err("auto_compact_threshold_tokens must be less than context_window_k_tokens")
        );
        // A policy saved before this rule still loads.
        let legacy = ContextPolicy {
            schema_version: 2,
            ..with_compact(compact)
        };
        assert_eq!(legacy.migrate_legacy().0.validate(), Ok(()));
    }
}
