use super::*;

#[test]
fn expired_reset_timestamps_fail_closed_before_flattened_aliases() {
    let eval_now = now();
    let now_epoch = eval_now.timestamp();

    // 1. Claude five_hour expired by `resets_at` RFC3339 (without `reset_passed`)
    //    must NOT fall back to flattened `session_pct`.
    let claude_expired_5h = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 10.0, "resets_at": "2026-12-06T17:59:59Z" },
                "seven_day": { "pct": 20.0, "resets_at": "2026-12-10T00:00:00Z" },
                "session_pct": 10.0,
                "weekly_pct": 20.0
            }
        }
    });
    let d = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &claude_expired_5h,
        &json!({}),
        None,
        eval_now,
    );
    assert!(!d.allowed);
    let claude = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude.eligible);
    assert_eq!(claude.reason, "stale_telemetry");

    // 2. Gemini primary expired by `resets_at_epoch <= now_s` (as emitted by gemini.rs
    //    without `reset_passed`) must NOT fall back to flattened `session_pct`.
    let gemini_expired_primary = json!({
        "meters": {
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 15.0, "window_min": 300, "resets_at_epoch": now_epoch },
                "secondary": { "pct": 25.0, "window_min": 10080, "resets_at_epoch": now_epoch + 86400 },
                "session_pct": 15.0,
                "weekly_pct": 25.0
            }
        }
    });
    let d_gem = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &gemini_expired_primary,
        &json!({}),
        None,
        eval_now,
    );
    assert!(!d_gem.allowed);
    let agy = d_gem
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Antigravity)
        .unwrap();
    assert!(!agy.eligible);
    assert_eq!(agy.reason, "stale_telemetry");

    // 3. Expired weekly window (`seven_day` / `secondary`) must NOT fall back to
    //    flattened `weekly_pct` and must hold the provider.
    let expired_weekly = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 10.0, "resets_at": "2026-12-06T22:00:00Z" },
                "seven_day": { "pct": 20.0, "resets_at": "2026-12-06T17:59:00Z" },
                "weekly_pct": 20.0
            }
        }
    });
    let d_week = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &expired_weekly,
        &json!({}),
        None,
        eval_now,
    );
    assert!(!d_week.allowed);
    let claude_w = d_week
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude_w.eligible);
    assert_eq!(claude_w.reason, "stale_telemetry");

    // 4. Future reset timestamps pass normally.
    let future_resets = json!({
        "meters": {
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 15.0, "window_min": 300, "resets_at_epoch": now_epoch + 3600 },
                "secondary": { "pct": 25.0, "window_min": 10080, "resets_at_epoch": now_epoch + 86400 }
            }
        }
    });
    let d_ok = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &future_resets,
        &json!({}),
        None,
        eval_now,
    );
    assert!(d_ok.allowed);
    assert_eq!(d_ok.provider, Some(ProviderKind::Antigravity));
}

#[test]
fn missing_invalid_or_expired_weekly_window_holds_cloud_providers_not_bonsai() {
    let snap = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 10.0 }
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 10.0, "window_min": 300 },
                "weekly": { "pct": -5.0 }
            },
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "primary": { "pct": 10.0, "window_min": 300 },
                "secondary": { "pct": 20.0, "window_min": 300 }
            },
            "bonsai": {
                "ok": true,
                "stale": false,
                "online": true,
                "as_of": "2026-12-06T17:59:00Z"
            }
        }
    });

    // Medium implementation cannot use Bonsai -> all cloud providers fail closed.
    let d_cloud = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Medium),
        &snap,
        &json!({}),
        None,
        now(),
    );
    assert!(!d_cloud.allowed);
    for prov in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let c = d_cloud
            .considered_providers
            .iter()
            .find(|c| c.provider == prov)
            .unwrap();
        assert!(!c.eligible, "{prov:?} must fail closed without valid weekly");
        assert_eq!(c.reason, "unknown_telemetry");
    }

    // Lightweight mechanical task can still use local Bonsai (no weekly quota).
    let mut r_mech = req(TaskKind::Mechanical, RiskLevel::Low);
    r_mech.scope_size = Some(ScopeSize::Small);
    let d_bonsai = evaluate_at(&r_mech, &snap, &json!({}), None, now());
    assert!(d_bonsai.allowed);
    assert_eq!(d_bonsai.provider, Some(ProviderKind::Bonsai));
    assert_eq!(d_bonsai.model.as_deref(), Some("bonsai-2.5-27b"));
    assert!(d_bonsai.fallback.is_none());
}

#[test]
fn strict_as_of_freshness_and_generic_slot_window_min() {
    let eval_now = now();
    let fresh_epoch = eval_now.timestamp() - 60;
    let stale_epoch = eval_now.timestamp() - 3600;

    // Missing or non-string/non-number `as_of` must fail closed.
    for bad_as_of in [
        json!(null),
        json!(""),
        json!(true),
        json!({}),
        json!(stale_epoch),
    ] {
        let snap = json!({
            "meters": {
                "claude": {
                    "ok": true,
                    "stale": false,
                    "as_of": bad_as_of,
                    "five_hour": { "pct": 10.0 },
                    "seven_day": { "pct": 20.0 }
                }
            }
        });
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            eval_now,
        );
        assert!(!d.allowed, "bad as_of {bad_as_of} must fail closed");
        let claude = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Claude)
            .unwrap();
        assert_eq!(claude.reason, "stale_telemetry");
    }

    // Documented numeric epoch `as_of` (e.g. raw `gemini_meter`) passes when fresh.
    let epoch_snap = json!({
        "gemini_meter": {
            "ok": true,
            "stale": false,
            "as_of": fresh_epoch,
            "primary": { "pct": 12.0, "window_min": 300 },
            "secondary": { "pct": 24.0, "window_min": 10080 }
        }
    });
    let d_epoch = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &epoch_snap,
        &json!({}),
        None,
        eval_now,
    );
    assert!(d_epoch.allowed);
    assert_eq!(d_epoch.provider, Some(ProviderKind::Antigravity));

    // Generic `primary` without `window_min: 300` or `secondary` without `window_min: 10080`
    // must NOT be treated as 5h / weekly windows.
    for bad_gemini in [
        json!({
            "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
            "primary": { "pct": 10.0 },
            "secondary": { "pct": 20.0, "window_min": 10080 }
        }),
        json!({
            "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
            "primary": { "pct": 10.0, "window_min": 60 },
            "secondary": { "pct": 20.0, "window_min": 10080 }
        }),
        json!({
            "ok": true, "stale": false, "as_of": "2026-12-06T17:58:00Z",
            "primary": { "pct": 10.0, "window_min": 300 },
            "secondary": { "pct": 20.0 }
        }),
    ] {
        let snap = json!({ "meters": { "gemini": bad_gemini } });
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &snap,
            &json!({}),
            None,
            eval_now,
        );
        assert!(!d.allowed, "generic slot without exact window_min must hold");
    }
}

#[test]
fn live_host_ram_takes_precedence_over_embedded_status_ram() {
    let mut snap = healthy_meters(10.0, 10.0, 10.0);
    // Embedded status claims healthy 35% RAM, but live sample is Critical (94%).
    snap["host"] = json!({ "memory": { "used_percent": 35.0 } });
    let live_critical = snapshot_from_bytes(1000, 60).unwrap();
    assert_eq!(live_critical.pressure, MemoryPressure::Critical);

    let d_crit = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap,
        &json!({}),
        Some(live_critical),
        now(),
    );
    assert!(!d_crit.allowed);
    assert_eq!(d_crit.reason, "host_ram_critical");

    // Embedded status claims stale 95% RAM, but live sample is Normal (40%) -> live wins.
    snap["host"] = json!({ "memory": { "used_percent": 95.0 } });
    let live_normal = snapshot_from_bytes(1000, 600).unwrap();
    assert_eq!(live_normal.pressure, MemoryPressure::Normal);

    let d_ok = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap,
        &json!({}),
        Some(live_normal),
        now(),
    );
    assert!(d_ok.allowed);

    // When no live sample is supplied, embedded status RAM still applies.
    let d_fallback = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap,
        &json!({}),
        None,
        now(),
    );
    assert!(!d_fallback.allowed);
    assert_eq!(d_fallback.reason, "host_ram_critical");
}

#[test]
fn reset_invalid_on_claude_meter_or_window_holds_fail_closed() {
    // 1. Meter-level `reset_invalid: true` as emitted by `meters::claude_meter`
    //    when `seven_day.resets_at` is malformed while retaining the percentage.
    let snap_meter_flag = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "reset_invalid": true,
                "five_hour": { "pct": 15.0, "resets_at_epoch": 1796594400 },
                "seven_day": { "pct": 25.0 }
            }
        }
    });
    let d_meter = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap_meter_flag,
        &json!({}),
        None,
        now(),
    );
    assert!(!d_meter.allowed);
    let claude_m = d_meter
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude_m.eligible);
    assert_eq!(claude_m.reason, "unknown_telemetry");

    // 2. Window-level `reset_invalid: true` on `seven_day`.
    let snap_window_flag = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 15.0 },
                "seven_day": { "pct": 25.0, "reset_invalid": true }
            }
        }
    });
    let d_win = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap_window_flag,
        &json!({}),
        None,
        now(),
    );
    assert!(!d_win.allowed);
    let claude_w = d_win
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Claude)
        .unwrap();
    assert!(!claude_w.eligible);
    assert_eq!(claude_w.reason, "unknown_telemetry");
}

#[test]
fn primary_reset_invalid_without_window_min_fails_closed_before_flattened_fallback() {
    let snap = json!({
        "meters": {
            "gemini": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "primary": { "reset_invalid": true },
                "session_pct": 10.0,
                "secondary": { "pct": 25.0, "window_min": 10080 }
            }
        }
    });
    let d = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap,
        &json!({}),
        None,
        now(),
    );
    assert!(!d.allowed);
    assert_eq!(d.reason, "unknown_telemetry");
    let agy = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Antigravity)
        .unwrap();
    assert!(!agy.eligible);
    assert_eq!(agy.reason, "unknown_telemetry");
}

#[test]
fn weekly_only_codex_pro_routes_on_weekly_util_and_respects_caps_and_holds() {
    let now_s = now().timestamp() as f64;
    let codex_low = codex_from_app_server(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "planType": "pro",
                "primary": {
                    "windowDurationMins": 10080,
                    "usedPercent": 22.0,
                    "resetsAt": now_s + 86_400.0
                },
                "secondary": null
            }
        }
    }));
    assert_eq!(codex_low["five_hour_applicable"], false);

    // Claude at 30% 5h / 35% weekly vs weekly-only Codex Pro at 22% weekly -> Codex wins.
    let snap = json!({
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-06T17:58:00Z",
                "five_hour": { "pct": 30.0 },
                "seven_day": { "pct": 35.0 }
            },
            "codex": codex_low
        }
    });
    let d = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap,
        &json!({}),
        None,
        now(),
    );
    assert!(d.allowed);
    assert_eq!(d.provider, Some(ProviderKind::Codex));
    let codex_c = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Codex)
        .unwrap();
    assert!(codex_c.eligible);
    assert_eq!(codex_c.session_pct, None);
    assert_eq!(codex_c.weekly_pct, Some(22.0));

    // Higher weekly utilization (50%) ranks behind Claude (30%/35%) but stays eligible as fallback.
    let codex_higher = codex_from_app_server(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "planType": "pro",
                "primary": {
                    "windowDurationMins": 10080,
                    "usedPercent": 50.0,
                    "resetsAt": now_s + 86_400.0
                },
                "secondary": null
            }
        }
    }));
    let snap_higher = json!({
        "meters": {
            "claude": snap["meters"]["claude"],
            "codex": codex_higher
        }
    });
    let d_higher = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &snap_higher,
        &json!({}),
        None,
        now(),
    );
    assert!(d_higher.allowed);
    assert_eq!(d_higher.provider, Some(ProviderKind::Claude));
    assert_eq!(
        d_higher.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Codex)
    );

    // At hard weekly cap (99%) -> ineligible.
    let codex_at_cap = codex_from_app_server(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "planType": "pro",
                "primary": {
                    "windowDurationMins": 10080,
                    "usedPercent": 99.0,
                    "resetsAt": now_s + 86_400.0
                },
                "secondary": null
            }
        }
    }));
    let d_cap = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &json!({"meters": {"codex": codex_at_cap}}),
        &json!({}),
        None,
        now(),
    );
    assert!(!d_cap.allowed);
    let codex_cap_c = d_cap
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Codex)
        .unwrap();
    assert!(!codex_cap_c.eligible);
    assert_eq!(codex_cap_c.reason, "hard_cap");

    // Configured weekly cap (80%) also holds weekly-only Codex at 80%.
    let codex_80 = codex_from_app_server(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "planType": "pro",
                "primary": {
                    "windowDurationMins": 10080,
                    "usedPercent": 80.0,
                    "resetsAt": now_s + 86_400.0
                },
                "secondary": null
            }
        }
    }));
    let d_cfg_cap = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &json!({"meters": {"codex": codex_80}}),
        &json!({"codex": {"caps": {"weekly_pct": 80.0}}}),
        None,
        now(),
    );
    assert!(!d_cfg_cap.allowed);
    let codex_cfg_cap_c = d_cfg_cap
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Codex)
        .unwrap();
    assert!(!codex_cfg_cap_c.eligible);
    assert_eq!(codex_cfg_cap_c.reason, "hard_cap");

    // Explicit provider hold via disabled provider -> ineligible.
    let d_disabled = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &json!({"meters": {"codex": snap["meters"]["codex"]}}),
        &json!({"codex": {"enabled": false}}),
        None,
        now(),
    );
    assert!(!d_disabled.allowed);
    let codex_dis_c = d_disabled
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Codex)
        .unwrap();
    assert!(!codex_dis_c.eligible);
    assert_eq!(codex_dis_c.reason, "provider_disabled");

    // Explicit provider hold via rateLimitReachedType -> ineligible.
    let codex_held = codex_from_app_server(json!({
        "rateLimitsByLimitId": {
            "codex": {
                "limitId": "codex",
                "planType": "pro",
                "rateLimitReachedType": "codex",
                "primary": {
                    "windowDurationMins": 10080,
                    "usedPercent": 20.0,
                    "resetsAt": now_s + 86_400.0
                },
                "secondary": null
            }
        }
    }));
    let d_held = evaluate_at(
        &req(TaskKind::Implementation, RiskLevel::Low),
        &json!({"meters": {"codex": codex_held}}),
        &json!({}),
        None,
        now(),
    );
    assert!(!d_held.allowed);
    let codex_held_c = d_held
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Codex)
        .unwrap();
    assert!(!codex_held_c.eligible);
    assert_eq!(codex_held_c.reason, "hard_cap");
}
