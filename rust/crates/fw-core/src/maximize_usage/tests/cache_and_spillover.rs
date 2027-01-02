use super::*;

#[test]
fn cache_warmth_requires_exact_confirmed_identity_inside_ttl() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cache_warmth_batching.enabled = true;

    let identity = CacheIdentity {
        provider_route: "claude-subscription".to_owned(),
        model: "sonnet".to_owned(),
        stable_prompt_prefix: "prefix-v1".to_owned(),
    };
    let mut snap = base_on_track_snapshot();
    snap.cache_warmth = Some(CacheWarmthContext {
        confirmed_identity: Some(identity.clone()),
        last_repo: Some("fleet-watch".to_owned()),
        last_activity_at: Some(NOW - 120.0),
        next_repo: Some("other-repo".to_owned()),
        ..CacheWarmthContext::default()
    });
    snap.queued_tasks = [
        ("exact", Some(identity.clone())),
        (
            "route",
            Some(CacheIdentity {
                provider_route: "claude-api".to_owned(),
                ..identity.clone()
            }),
        ),
        (
            "model",
            Some(CacheIdentity {
                model: "opus".to_owned(),
                ..identity.clone()
            }),
        ),
        (
            "prefix",
            Some(CacheIdentity {
                stable_prompt_prefix: "prefix-v2".to_owned(),
                ..identity
            }),
        ),
        ("missing", None),
    ]
    .into_iter()
    .map(|(id, cache_identity)| QueuedTask {
        id: id.to_owned(),
        title: id.to_owned(),
        category: BackgroundTaskCategory::Tests,
        risk: TaskRisk::Low,
        repo: Some("fleet-watch".to_owned()),
        cache_identity,
        estimated_cost_pct: None,
    })
    .collect();

    for (age, expected_state) in [
        (120.0, CacheWarmthState::Warm),
        (250.0, CacheWarmthState::ExpiringSoon),
    ] {
        snap.cache_warmth.as_mut().unwrap().last_activity_at = Some(NOW - age);
        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::CacheWarmthBatching).unwrap();
        assert_eq!(eval.status, LeverStatus::Actionable);
        assert_eq!(
            eval.action,
            LeverAction::CacheWarmthBatch {
                state: expected_state,
                repo: Some("fleet-watch".to_owned()),
                prefix_key: Some("prefix-v1".to_owned()),
                age_s: age,
                ttl_remaining_s: 300.0 - age,
                warm_hit_weight_pct: Some(10.0),
                avoids_context_switch: true,
                matching_task_ids: vec!["exact".to_owned()],
            }
        );
    }

    snap.cache_warmth.as_mut().unwrap().last_activity_at = Some(NOW - 300.0);
    let plan = evaluate_maximize_plan(&snap, &cfg);
    let eval = plan.lever(LeverId::CacheWarmthBatching).unwrap();
    assert!(matches!(
        &eval.action,
        LeverAction::CacheWarmthBatch {
            state: CacheWarmthState::Cold,
            warm_hit_weight_pct: None,
            matching_task_ids,
            ..
        } if matching_task_ids == &["exact", "route", "model", "prefix", "missing"]
    ));
    assert!(!eval.guidance.contains("token weight"));
}

#[test]
fn cache_warmth_preserves_unknown_when_context_missing_or_future() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cache_warmth_batching.enabled = true;

    let mut snap = base_on_track_snapshot();
    snap.cache_warmth = None;
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );

    snap.cache_warmth = Some(CacheWarmthContext {
        last_repo: Some("repo".to_owned()),
        confirmed_identity: None,
        last_prefix_key: None,
        last_activity_at: Some(NOW + 10.0),
        next_repo: None,
        next_prefix_key: None,
    });
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );
}

// ---- Lever 5: cross_provider_spillover ----

#[test]
fn spillover_routes_to_most_under_pace_secondary_or_falls_back_to_local_bonsai() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cross_provider_spillover.enabled = true;
    cfg.cross_provider_spillover.primary_5h_ceiling_pct = 85.0;

    let mut snap = base_on_track_snapshot();
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(87.5, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));
    snap.secondary_providers = vec![
        SecondaryProviderTelemetry {
            provider_id: "codex".to_owned(),
            display_name: Some("Codex".to_owned()),
            weekly_only: false,
            is_local_bonsai: false,
            available: Some(true),
            five_hour: Some(fresh_window(30.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
            weekly: Some(WindowTelemetry {
                used_pct: Some(25.0),
                observed_at: Some(NOW),
                reset_at: Some(NOW + 3.5 * 86_400.0),
                window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                elapsed_pct: Some(50.0),
            }),
        },
        SecondaryProviderTelemetry {
            provider_id: "gemini".to_owned(),
            display_name: Some("Gemini".to_owned()),
            weekly_only: false,
            is_local_bonsai: false,
            available: Some(true),
            five_hour: Some(fresh_window(15.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
            weekly: Some(WindowTelemetry {
                used_pct: Some(15.0),
                observed_at: Some(NOW),
                reset_at: Some(NOW + 3.5 * 86_400.0),
                window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                elapsed_pct: Some(50.0),
            }),
        },
        SecondaryProviderTelemetry {
            provider_id: "bonsai".to_owned(),
            display_name: Some("Local Bonsai".to_owned()),
            weekly_only: false,
            is_local_bonsai: true,
            available: Some(true),
            five_hour: None,
            weekly: None,
        },
    ];

    // Gemini has gap -35.0 vs Codex -25.0 -> Gemini wins, Bonsai listed as fallback.
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    assert_eq!(
        plan.lever(LeverId::CrossProviderSpillover).unwrap().action,
        LeverAction::SpilloverRoute {
            primary_5h_used_pct: 87.5,
            ceiling_pct: 85.0,
            target_provider: "gemini".to_owned(),
            target_is_local_bonsai: false,
            target_weekly_gap_pct: Some(-35.0),
            target_5h_used_pct: Some(15.0),
            fallback_local_bonsai: Some("bonsai".to_owned()),
        }
    );

    // When metered secondaries are over pace or hot on 5h, fall back cleanly to Local Bonsai.
    snap.secondary_providers[0].weekly = Some(WindowTelemetry {
        used_pct: Some(70.0),
        observed_at: Some(NOW),
        reset_at: Some(NOW + 3.5 * 86_400.0),
        window_minutes: Some(WEEKLY_WINDOW_MINUTES),
        elapsed_pct: Some(50.0),
    });
    snap.secondary_providers[1].five_hour =
        Some(fresh_window(80.0, 3.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));

    let bonsai_plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(bonsai_plan.status, PlanStatus::Actionable);
    assert_eq!(
        bonsai_plan
            .lever(LeverId::CrossProviderSpillover)
            .unwrap()
            .action,
        LeverAction::SpilloverRoute {
            primary_5h_used_pct: 87.5,
            ceiling_pct: 85.0,
            target_provider: "bonsai".to_owned(),
            target_is_local_bonsai: true,
            target_weekly_gap_pct: None,
            target_5h_used_pct: None,
            fallback_local_bonsai: None,
        }
    );
}

#[test]
fn spillover_requires_known_short_window_headroom_unless_weekly_only() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cross_provider_spillover.enabled = true;
    let mut snap = base_on_track_snapshot();
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(90.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));
    let paid = SecondaryProviderTelemetry {
        provider_id: "secondary".to_owned(),
        display_name: None,
        weekly_only: false,
        is_local_bonsai: false,
        available: Some(true),
        five_hour: None,
        weekly: Some(fresh_window(10.0, 3.5 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
    };
    let mut stale = fresh_window(10.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES);
    stale.observed_at = Some(NOW - DEFAULT_MAX_TELEMETRY_AGE_S - 1.0);

    for (case, five_hour, weekly_only, expected) in [
        ("missing", None, false, None),
        ("stale", Some(stale.clone()), false, None),
        (
            "capped",
            Some(fresh_window(75.0, 7_200.0, FIVE_HOUR_WINDOW_MINUTES)),
            false,
            None,
        ),
        (
            "below cap",
            Some(fresh_window(74.9, 7_200.0, FIVE_HOUR_WINDOW_MINUTES)),
            false,
            Some(Some(74.9)),
        ),
        ("weekly only", None, true, Some(None)),
    ] {
        snap.secondary_providers = vec![SecondaryProviderTelemetry {
            five_hour,
            weekly_only,
            ..paid.clone()
        }];
        let plan = evaluate_maximize_plan(&snap, &cfg);
        let eval = plan.lever(LeverId::CrossProviderSpillover).unwrap();
        match expected {
            Some(expected_usage) => assert!(
                matches!(
                    &eval.action,
                    LeverAction::SpilloverRoute { target_provider, target_5h_used_pct, .. }
                        if target_provider == "secondary" && *target_5h_used_pct == expected_usage
                ),
                "{case}: {:?}",
                eval.action
            ),
            None => assert_eq!(plan.status, PlanStatus::Hold, "{case}"),
        }
    }

    snap.secondary_providers = vec![
        paid.clone(),
        SecondaryProviderTelemetry {
            provider_id: "stale-secondary".to_owned(),
            five_hour: Some(stale),
            ..paid
        },
    ];
    assert_eq!(evaluate_maximize_plan(&snap, &cfg).status, PlanStatus::Hold);
    snap.secondary_providers.push(SecondaryProviderTelemetry {
        provider_id: "bonsai".to_owned(),
        display_name: None,
        weekly_only: false,
        is_local_bonsai: true,
        available: Some(true),
        five_hour: None,
        weekly: None,
    });
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert!(matches!(
        &plan.lever(LeverId::CrossProviderSpillover).unwrap().action,
        LeverAction::SpilloverRoute { target_provider, target_is_local_bonsai: true, .. }
            if target_provider == "bonsai"
    ));
}

#[test]
fn spillover_holds_when_no_safe_target_and_never_routes_to_unknown_secondary() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cross_provider_spillover.enabled = true;

    let mut snap = base_on_track_snapshot();
    snap.five_hour =
        FiveHourWindowState::Active(fresh_window(90.0, 1.5 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES));
    // Secondary with unknown health and secondary with missing weekly telemetry
    snap.secondary_providers = vec![
        SecondaryProviderTelemetry {
            provider_id: "bonsai".to_owned(),
            display_name: None,
            weekly_only: false,
            is_local_bonsai: true,
            available: None,
            five_hour: None,
            weekly: None,
        },
        SecondaryProviderTelemetry {
            provider_id: "codex".to_owned(),
            display_name: None,
            weekly_only: false,
            is_local_bonsai: false,
            available: Some(true),
            five_hour: None,
            weekly: Some(WindowTelemetry {
                used_pct: None,
                observed_at: Some(NOW),
                reset_at: Some(NOW + 86_400.0),
                window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                elapsed_pct: Some(50.0),
            }),
        },
    ];

    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Hold);
    let eval = plan.lever(LeverId::CrossProviderSpillover).unwrap();
    assert_eq!(
        eval.action,
        LeverAction::SpilloverHoldPrimary {
            primary_5h_used_pct: 90.0,
            ceiling_pct: 85.0,
        }
    );
    assert_eq!(
        eval.reason.as_deref(),
        Some("no_eligible_spillover_target_unknown_secondaries")
    );
}
