//! Integration and edge-case tests for `fw_core::maximize_usage`.

use fw_core::maximize_usage::{
    BackgroundTaskCategory, BurnWindow, BurnWindowKind, CacheWarmthContext, CacheWarmthState,
    DEFAULT_MAX_TELEMETRY_AGE_S, EffortHint, FIVE_HOUR_WINDOW_MINUTES, FIVE_HOUR_WINDOW_S,
    FiveHourWindowState, GlidePathPosture, LeverAction, LeverId, LeverStatus, MaximizePlan,
    MaximizeSnapshot, MaximizeUsageConfig, ModelTierHint, PlanStatus, QueuedTask, SchmittLatch,
    SchmittSample, SecondaryProviderTelemetry, StreamScalingHint, TaskRisk, WEEKLY_WINDOW_MINUTES,
    WindowTelemetry, dhondt_outranks, evaluate_maximize_plan, pipeline_headroom,
    smith_effective_pct,
};
use serde_json::json;

const NOW: f64 = 1_800_000_000.0;

fn win(used_pct: f64, remaining_s: f64, window_minutes: f64) -> WindowTelemetry {
    WindowTelemetry {
        used_pct: Some(used_pct),
        observed_at: Some(NOW - 30.0),
        reset_at: Some(NOW + remaining_s),
        window_minutes: Some(window_minutes),
        elapsed_pct: None,
    }
}

fn task(
    id: &str,
    title: &str,
    category: BackgroundTaskCategory,
    risk: TaskRisk,
    repo: Option<&str>,
    cost: Option<f64>,
) -> QueuedTask {
    QueuedTask {
        id: id.to_owned(),
        title: title.to_owned(),
        category,
        risk,
        repo: repo.map(ToOwned::to_owned),
        cache_identity: None,
        estimated_cost_pct: cost,
    }
}

#[test]
fn partial_json_config_defaults_and_modular_overrides() {
    let raw = json!({
        "window_kickoff_5h": { "enabled": false },
        "cross_provider_spillover": { "primary_5h_ceiling_pct": 80.0 }
    });
    let cfg: MaximizeUsageConfig = serde_json::from_value(raw).unwrap();
    assert!(!cfg.window_kickoff_5h.enabled);
    assert!(cfg.weekly_glide_path.enabled);
    assert!(cfg.end_of_window_burn.enabled);
    assert!(cfg.cache_warmth_batching.enabled);
    assert!(cfg.cross_provider_spillover.enabled);
    assert_eq!(cfg.cross_provider_spillover.primary_5h_ceiling_pct, 80.0);
    assert_eq!(cfg.enabled_lever_count(), 4);
    assert_eq!(cfg.max_telemetry_age_s, DEFAULT_MAX_TELEMETRY_AGE_S);
}

#[test]
fn weekly_glide_path_exact_boundaries_and_sixty_second_grace() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.weekly_glide_path.enabled = true;

    let eval_gap = |used: f64, elapsed: f64| {
        let snap = MaximizeSnapshot {
            now_epoch_s: NOW,
            primary_provider: "claude".to_owned(),
            weekly: Some(WindowTelemetry {
                used_pct: Some(used),
                observed_at: Some(NOW),
                reset_at: Some(NOW + 86_400.0),
                window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                elapsed_pct: Some(elapsed),
            }),
            ..MaximizeSnapshot::default()
        };
        let plan = evaluate_maximize_plan(&snap, &cfg);
        plan.lever(LeverId::WeeklyGlidePath).unwrap().clone()
    };

    // Exact boundary: -10.0 -> CatchUp; -9.9 -> Even
    assert!(matches!(
        eval_gap(40.0, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::CatchUp,
            gap_pct: -10.0,
            model_tier: ModelTierHint::Higher,
            effort: EffortHint::High,
            streams: StreamScalingHint::ScaleUp,
            ..
        }
    ));
    assert!(matches!(
        eval_gap(40.1, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Even,
            gap_pct: -9.9,
            ..
        }
    ));

    // Exact zero gap normalizes -0.0 to 0.0
    if let LeverAction::WeeklyGlidePath { gap_pct, .. } = eval_gap(50.0, 50.0).action {
        assert_eq!(gap_pct, 0.0);
        assert!(!gap_pct.is_sign_negative());
    } else {
        panic!("expected WeeklyGlidePath action");
    }

    // Exact boundary: +5.0 -> Even; +5.1 -> StepDown; +24.9 -> StepDown; +25.0 -> Hold
    assert!(matches!(
        eval_gap(55.0, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Even,
            gap_pct: 5.0,
            ..
        }
    ));
    assert!(matches!(
        eval_gap(55.1, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::StepDown,
            gap_pct: 5.1,
            model_tier: ModelTierHint::Lighter,
            effort: EffortHint::Low,
            streams: StreamScalingHint::ScaleDown,
            ..
        }
    ));
    assert!(matches!(
        eval_gap(74.9, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::StepDown,
            gap_pct: 24.9,
            ..
        }
    ));
    assert!(matches!(
        eval_gap(75.0, 50.0).action,
        LeverAction::WeeklyGlidePath {
            posture: GlidePathPosture::Hold,
            gap_pct: 25.0,
            model_tier: ModelTierHint::Pause,
            effort: EffortHint::Pause,
            streams: StreamScalingHint::HoldNewWork,
            ..
        }
    ));

    // 60-second grace on window open: 60s before open is accepted, 61s is rejected as unknown.
    let len = WEEKLY_WINDOW_MINUTES * 60.0;
    let ok_snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        weekly: Some(WindowTelemetry {
            used_pct: Some(2.0),
            observed_at: Some(NOW),
            reset_at: Some(NOW + len + 60.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: None,
        }),
        ..MaximizeSnapshot::default()
    };
    assert_eq!(
        evaluate_maximize_plan(&ok_snap, &cfg)
            .lever(LeverId::WeeklyGlidePath)
            .unwrap()
            .status,
        LeverStatus::NoActionNeeded
    );

    let bad_snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        weekly: Some(WindowTelemetry {
            used_pct: Some(2.0),
            observed_at: Some(NOW),
            reset_at: Some(NOW + len + 61.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: None,
        }),
        ..MaximizeSnapshot::default()
    };
    assert_eq!(
        evaluate_maximize_plan(&bad_snap, &cfg)
            .lever(LeverId::WeeklyGlidePath)
            .unwrap()
            .status,
        LeverStatus::Unknown
    );
}

#[test]
fn kickoff_5h_inclusive_age_boundary_and_invalid_config_degrade() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.window_kickoff_5h.enabled = true;

    // Exact max_telemetry_age_s boundary is still fresh (with known weekly headroom).
    let snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "codex".to_owned(),
        five_hour: FiveHourWindowState::Idle {
            observed_at: NOW - cfg.max_telemetry_age_s,
            last_reset_at: Some(NOW - 3_600.0),
        },
        weekly: Some(win(40.0, 3.0 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
        ..MaximizeSnapshot::default()
    };
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    assert_eq!(
        plan.lever(LeverId::WindowKickoff5h).unwrap().action,
        LeverAction::KickoffFiveHourWindow {
            provider: "codex".to_owned(),
            target_windows_per_day: 3,
            projected_reset_at: NOW + FIVE_HOUR_WINDOW_S,
        }
    );

    // Future last_reset_at -> Unknown.
    let future_reset = MaximizeSnapshot {
        five_hour: FiveHourWindowState::Idle {
            observed_at: NOW,
            last_reset_at: Some(NOW + 1.0),
        },
        ..snap.clone()
    };
    assert_eq!(
        evaluate_maximize_plan(&future_reset, &cfg).status,
        PlanStatus::Unknown
    );

    // Invalid target_windows_per_day -> Unknown.
    cfg.window_kickoff_5h.target_windows_per_day = 0;
    assert_eq!(
        evaluate_maximize_plan(&snap, &cfg).status,
        PlanStatus::Unknown
    );
}

#[test]
fn end_of_window_burn_dual_trigger_idle_5h_and_partial_unknown() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.end_of_window_burn.enabled = true;
    cfg.end_of_window_burn.max_tasks_to_surface = 2;

    // Both 5h (40m left, 50% used -> 49% headroom) and 7d (12h left, 75% used -> 24% headroom) trigger.
    // Effective headroom is min(49, 24) = 24%.
    let dual_snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Active(win(50.0, 40.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES)),
        weekly: Some(win(75.0, 12.0 * 3_600.0, WEEKLY_WINDOW_MINUTES)),
        queued_tasks: vec![
            task(
                "t1",
                "Audit locks",
                BackgroundTaskCategory::Audits,
                TaskRisk::Low,
                None,
                Some(10.0),
            ),
            task(
                "t2",
                "Refactor parser",
                BackgroundTaskCategory::Refactors,
                TaskRisk::Low,
                None,
                Some(24.0),
            ),
            task(
                "t3",
                "Extra docs",
                BackgroundTaskCategory::Docs,
                TaskRisk::Low,
                None,
                Some(5.0),
            ),
            task(
                "t-nan",
                "Bad estimate",
                BackgroundTaskCategory::Tests,
                TaskRisk::Low,
                None,
                Some(f64::NAN),
            ),
        ],
        ..MaximizeSnapshot::default()
    };
    let plan = evaluate_maximize_plan(&dual_snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    match &plan.lever(LeverId::EndOfWindowBurn).unwrap().action {
        LeverAction::EndOfWindowBurn {
            triggers,
            effective_headroom_pct,
            suggested_tasks,
        } => {
            assert_eq!(triggers.len(), 2);
            assert_eq!(triggers[0].window, BurnWindowKind::FiveHour);
            assert_eq!(triggers[1].window, BurnWindowKind::Weekly);
            assert_eq!(*effective_headroom_pct, 24.0);
            let ids: Vec<&str> = suggested_tasks.iter().map(|t| t.id.as_str()).collect();
            assert_eq!(ids, vec!["t1", "t3"]); // t1 (10%) + t2 (24%) exceeds 24% budget; t3 (5%) fits remaining 14%
        }
        other => panic!("expected EndOfWindowBurn, got {other:?}"),
    }

    // 5h expiring, 7d at 99% reserve -> Hold.
    let weekly_hold = MaximizeSnapshot {
        weekly: Some(win(99.0, 2.0 * 86_400.0, WEEKLY_WINDOW_MINUTES)),
        ..dual_snap
    };
    assert_eq!(
        evaluate_maximize_plan(&weekly_hold, &cfg)
            .lever(LeverId::EndOfWindowBurn)
            .unwrap()
            .action,
        LeverAction::HoldBurnCompanionReserve {
            blocked_by: BurnWindowKind::Weekly,
            companion_used_pct: 99.0,
        }
    );

    // 7d expiring with 5h freshly Idle -> Actionable with full 7d headroom, even with no queued tasks.
    let idle_5h_snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Idle {
            observed_at: NOW - 10.0,
            last_reset_at: None,
        },
        weekly: Some(win(70.0, 10.0 * 3_600.0, WEEKLY_WINDOW_MINUTES)),
        queued_tasks: Vec::new(),
        ..MaximizeSnapshot::default()
    };
    let idle_plan = evaluate_maximize_plan(&idle_5h_snap, &cfg);
    assert_eq!(idle_plan.status, PlanStatus::Actionable);
    let eval = idle_plan.lever(LeverId::EndOfWindowBurn).unwrap();
    assert!(
        eval.guidance
            .contains("tests, audits, docs, or safe refactors")
    );

    // Partial unknown: 5h active not expiring, weekly missing -> Unknown (never false NoActionNeeded).
    let partial_unknown = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Active(win(30.0, 4.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
        weekly: None,
        ..MaximizeSnapshot::default()
    };
    assert_eq!(
        evaluate_maximize_plan(&partial_unknown, &cfg).status,
        PlanStatus::Unknown
    );
}

#[test]
fn cache_warmth_legacy_prefix_has_no_benefit_and_cold_batching_breaks_ties() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cache_warmth_batching.enabled = true;

    // A legacy prefix alone cannot confirm cache identity, even inside the TTL.
    let prefix_snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        cache_warmth: Some(CacheWarmthContext {
            last_repo: None,
            confirmed_identity: None,
            last_prefix_key: Some("sys-prompt-v1".to_owned()),
            last_activity_at: Some(NOW - 299.9),
            next_repo: None,
            next_prefix_key: Some("sys-prompt-v2".to_owned()),
        }),
        ..MaximizeSnapshot::default()
    };
    let plan = evaluate_maximize_plan(&prefix_snap, &cfg);
    assert_eq!(plan.status, PlanStatus::OnTrack);
    assert_eq!(
        plan.lever(LeverId::CacheWarmthBatching).unwrap().action,
        LeverAction::CacheWarmthBatch {
            state: CacheWarmthState::Unconfirmed,
            repo: None,
            prefix_key: Some("sys-prompt-v1".to_owned()),
            age_s: 299.9,
            ttl_remaining_s: 0.1,
            warm_hit_weight_pct: None,
            avoids_context_switch: false,
            matching_task_ids: Vec::new(),
        }
    );

    // Exact 300.0s TTL expiry -> Cold; tie-break between two 2-task repos picks alphabetical "alpha".
    let cold_tie = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        cache_warmth: Some(CacheWarmthContext {
            last_repo: Some("misc".to_owned()),
            confirmed_identity: None,
            last_prefix_key: None,
            last_activity_at: Some(NOW - 300.0),
            next_repo: None,
            next_prefix_key: None,
        }),
        queued_tasks: vec![
            task(
                "z1",
                "Z1",
                BackgroundTaskCategory::Tests,
                TaskRisk::Low,
                Some("zeta"),
                None,
            ),
            task(
                "z2",
                "Z2",
                BackgroundTaskCategory::Tests,
                TaskRisk::Low,
                Some("ZETA"),
                None,
            ),
            task(
                "a1",
                "A1",
                BackgroundTaskCategory::Docs,
                TaskRisk::Low,
                Some("alpha"),
                None,
            ),
            task(
                "a2",
                "A2",
                BackgroundTaskCategory::Docs,
                TaskRisk::Low,
                Some("Alpha"),
                None,
            ),
        ],
        ..MaximizeSnapshot::default()
    };
    let cold_plan = evaluate_maximize_plan(&cold_tie, &cfg);
    assert_eq!(cold_plan.status, PlanStatus::Actionable);
    assert_eq!(
        cold_plan
            .lever(LeverId::CacheWarmthBatching)
            .unwrap()
            .action,
        LeverAction::CacheWarmthBatch {
            state: CacheWarmthState::Cold,
            repo: Some("alpha".to_owned()),
            prefix_key: None,
            age_s: 300.0,
            ttl_remaining_s: 0.0,
            warm_hit_weight_pct: None,
            avoids_context_switch: false,
            matching_task_ids: vec!["a1".to_owned(), "a2".to_owned()],
        }
    );
}

#[test]
fn spillover_ignores_self_honors_custom_ceiling_and_bonsai_toggle() {
    let mut cfg = MaximizeUsageConfig::all_disabled();
    cfg.cross_provider_spillover.enabled = true;
    cfg.cross_provider_spillover.primary_5h_ceiling_pct = 70.0;
    cfg.cross_provider_spillover.allow_local_bonsai_fallback = false;

    let snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Active(win(72.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
        secondary_providers: vec![
            // Same ID as primary -> must be ignored!
            SecondaryProviderTelemetry {
                provider_id: "CLAUDE".to_owned(),
                display_name: None,
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(true),
                five_hour: Some(win(10.0, 2.0 * 3_600.0, FIVE_HOUR_WINDOW_MINUTES)),
                weekly: Some(WindowTelemetry {
                    used_pct: Some(10.0),
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 3.5 * 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
            // Unavailable secondary -> skipped
            SecondaryProviderTelemetry {
                provider_id: "codex".to_owned(),
                display_name: None,
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(false),
                five_hour: None,
                weekly: Some(WindowTelemetry {
                    used_pct: Some(10.0),
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 3.5 * 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
            // Stale 5h on secondary -> must NOT be assumed 0%
            SecondaryProviderTelemetry {
                provider_id: "gemini".to_owned(),
                display_name: None,
                weekly_only: false,
                is_local_bonsai: false,
                available: Some(true),
                five_hour: Some(WindowTelemetry {
                    used_pct: Some(5.0),
                    observed_at: Some(NOW - 5_000.0),
                    reset_at: Some(NOW + 2.0 * 3_600.0),
                    window_minutes: Some(FIVE_HOUR_WINDOW_MINUTES),
                    elapsed_pct: None,
                }),
                weekly: Some(WindowTelemetry {
                    used_pct: Some(10.0),
                    observed_at: Some(NOW),
                    reset_at: Some(NOW + 3.5 * 86_400.0),
                    window_minutes: Some(WEEKLY_WINDOW_MINUTES),
                    elapsed_pct: Some(50.0),
                }),
            },
            // Local Bonsai available, but allow_local_bonsai_fallback = false
            SecondaryProviderTelemetry {
                provider_id: "bonsai".to_owned(),
                display_name: Some("Local Bonsai".to_owned()),
                weekly_only: false,
                is_local_bonsai: true,
                available: Some(true),
                five_hour: None,
                weekly: None,
            },
        ],
        ..MaximizeSnapshot::default()
    };

    // With Bonsai fallback disabled and no eligible metered secondary -> Hold.
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Hold);
    assert_eq!(
        plan.lever(LeverId::CrossProviderSpillover).unwrap().action,
        LeverAction::SpilloverHoldPrimary {
            primary_5h_used_pct: 72.0,
            ceiling_pct: 70.0,
        }
    );

    // Enable Bonsai fallback -> routes cleanly to Bonsai!
    cfg.cross_provider_spillover.allow_local_bonsai_fallback = true;
    let plan2 = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan2.status, PlanStatus::Actionable);
    assert_eq!(
        plan2.lever(LeverId::CrossProviderSpillover).unwrap().action,
        LeverAction::SpilloverRoute {
            primary_5h_used_pct: 72.0,
            ceiling_pct: 70.0,
            target_provider: "bonsai".to_owned(),
            target_is_local_bonsai: true,
            target_weekly_gap_pct: None,
            target_5h_used_pct: None,
            fallback_local_bonsai: None,
        }
    );
}

#[test]
fn full_five_lever_plan_roundtrips_json_and_preserves_canonical_order() {
    let snap = MaximizeSnapshot {
        now_epoch_s: NOW,
        primary_provider: "claude".to_owned(),
        five_hour: FiveHourWindowState::Active(win(88.0, 30.0 * 60.0, FIVE_HOUR_WINDOW_MINUTES)),
        weekly: Some(WindowTelemetry {
            used_pct: Some(25.0),
            observed_at: Some(NOW - 10.0),
            reset_at: Some(NOW + 12.0 * 3_600.0),
            window_minutes: Some(WEEKLY_WINDOW_MINUTES),
            elapsed_pct: Some(92.0),
        }),
        queued_tasks: vec![task(
            "t-doc",
            "Update docs",
            BackgroundTaskCategory::Docs,
            TaskRisk::Low,
            Some("claude-usage-watch"),
            Some(5.0),
        )],
        cache_warmth: Some(CacheWarmthContext {
            last_repo: Some("claude-usage-watch".to_owned()),
            confirmed_identity: None,
            last_prefix_key: None,
            last_activity_at: Some(NOW - 240.0),
            next_repo: Some("other-repo".to_owned()),
            next_prefix_key: None,
        }),
        secondary_providers: vec![SecondaryProviderTelemetry {
            provider_id: "bonsai".to_owned(),
            display_name: Some("Local Bonsai".to_owned()),
            weekly_only: false,
            is_local_bonsai: true,
            available: Some(true),
            five_hour: None,
            weekly: None,
        }],
    };

    let cfg = MaximizeUsageConfig::default();
    let plan = evaluate_maximize_plan(&snap, &cfg);
    assert_eq!(plan.status, PlanStatus::Actionable);
    assert!(!plan.has_unknown_telemetry());
    let ids: Vec<LeverId> = plan.levers.iter().map(|l| l.lever).collect();
    assert_eq!(
        ids,
        vec![
            LeverId::WindowKickoff5h,
            LeverId::WeeklyGlidePath,
            LeverId::EndOfWindowBurn,
            LeverId::CacheWarmthBatching,
            LeverId::CrossProviderSpillover,
        ]
    );
    assert_eq!(
        plan.actionable_levers(),
        vec![
            LeverId::WeeklyGlidePath,
            LeverId::EndOfWindowBurn,
            LeverId::CrossProviderSpillover,
        ]
    );

    // Round-trip snapshot and plan through JSON cleanly even under serde_json arbitrary_precision.
    let snap_roundtrip: MaximizeSnapshot =
        serde_json::from_str(&serde_json::to_string(&snap).unwrap()).unwrap();
    assert_eq!(snap, snap_roundtrip);
    let plan_roundtrip: MaximizePlan =
        serde_json::from_str(&serde_json::to_string(&plan).unwrap()).unwrap();
    assert_eq!(plan, plan_roundtrip);
}

#[test]
fn reservations_stop_catch_up_before_the_meter_shows_them() {
    let weekly = |inflight_pct| BurnWindow {
        observed_pct: Some(30.0),
        inflight_pct,
        cap_pct: 85.0,
    };
    let mut latch = SchmittLatch::default();
    let mut step = |inflight: f64, now_s: f64| {
        let used = smith_effective_pct(Some(30.0), inflight).unwrap();
        latch.update(SchmittSample {
            now_s,
            observed_at_s: Some(NOW),
            reset_at_s: Some(NOW + 86_400.0),
            gap_pct: Some(used - 50.0),
            tripped: weekly(inflight).is_full(),
        })
    };
    assert!(step(0.0, NOW));
    assert!(
        !step(20.0, NOW + 1.0),
        "the reserved work reaches even pace"
    );
    assert_eq!(pipeline_headroom(&[weekly(20.0)]), Some(35));
    assert_eq!(pipeline_headroom(&[weekly(55.0)]), Some(0));
    assert!(dhondt_outranks(60, 1, 20, 0));
}
