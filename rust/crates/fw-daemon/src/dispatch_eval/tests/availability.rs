use super::*;

#[test]
fn weekly_only_codex_fails_closed_on_partial_unrecognized_stale_or_invalid_telemetry() {
    let now_s = now().timestamp() as f64;
    let future_reset = now_s + 86_400.0;

    let bad_cases = [
        // 1. Partial app-server response: missing `secondary` key.
        codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset }
                }
            }
        })),
        // 2. Unrecognized / non-Pro plan.
        codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "plus",
                    "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset },
                    "secondary": null
                }
            }
        })),
        // 3. Missing planType.
        codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": future_reset },
                    "secondary": null
                }
            }
        })),
        // 4. Stale/expired weekly window (resetsAt in the past).
        codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": { "windowDurationMins": 10080, "usedPercent": 15.0, "resetsAt": now_s - 60.0 },
                    "secondary": null
                }
            }
        })),
        // 5. Invalid weekly percentage (> 100%).
        codex_from_app_server(json!({
            "rateLimitsByLimitId": {
                "codex": {
                    "limitId": "codex",
                    "planType": "pro",
                    "primary": { "windowDurationMins": 10080, "usedPercent": 120.0, "resetsAt": future_reset },
                    "secondary": null
                }
            }
        })),
        // 6. Direct snapshot missing `five_hour_applicable: false`.
        json!({
            "ok": true,
            "stale": false,
            "as_of": "2026-12-06T17:58:00Z",
            "plan_type": "pro",
            "advertised_min": [10080],
            "weekly": { "pct": 15.0, "window_min": 10080, "resets_at_epoch": future_reset }
        }),
        // 7. Direct snapshot with invalid/non-weekly `window_min`.
        json!({
            "ok": true,
            "stale": false,
            "as_of": "2026-12-06T17:58:00Z",
            "plan_type": "pro",
            "five_hour_applicable": false,
            "advertised_min": [10080],
            "weekly": { "pct": 15.0, "window_min": 2880, "resets_at_epoch": future_reset }
        }),
        // 8. Direct snapshot with stale `as_of`.
        json!({
            "ok": true,
            "stale": false,
            "as_of": "2026-12-06T17:00:00Z",
            "plan_type": "pro",
            "five_hour_applicable": false,
            "advertised_min": [10080],
            "weekly": { "pct": 15.0, "window_min": 10080, "resets_at_epoch": future_reset }
        }),
    ];

    for (idx, codex_meter) in bad_cases.into_iter().enumerate() {
        let d = evaluate_at(
            &req(TaskKind::Implementation, RiskLevel::Low),
            &json!({"meters": {"codex": codex_meter}}),
            &json!({}),
            None,
            now(),
        );
        assert!(!d.allowed, "case {idx} must fail closed");
        let codex_c = d
            .considered_providers
            .iter()
            .find(|c| c.provider == ProviderKind::Codex)
            .unwrap();
        assert!(!codex_c.eligible, "case {idx} must not mark codex eligible");
    }
}

#[test]
fn bonsai_config_only_running_without_timestamp_fails_closed() {
    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);
    let snap = healthy_meters(45.0, 50.0, 15.0);
    let providers = json!({
        "bonsai": {
            "enabled": true,
            "running": true
        }
    });

    let d = evaluate_at(&r, &snap, &providers, None, now());
    assert!(d.allowed);
    assert_eq!(d.provider, Some(ProviderKind::Antigravity));
    assert_eq!(
        d.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Claude)
    );
    let bonsai = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Bonsai)
        .unwrap();
    assert!(!bonsai.eligible);
    assert_eq!(bonsai.reason, "stale_telemetry");

    let mut snap_top = healthy_meters(45.0, 50.0, 15.0);
    snap_top["bonsai"] = json!({ "running": true });
    let d_top = evaluate_at(&r, &snap_top, &json!({}), None, now());
    assert!(d_top.allowed);
    assert_ne!(d_top.provider, Some(ProviderKind::Bonsai));
    assert_ne!(
        d_top.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Bonsai)
    );
}

#[test]
fn bonsai_expired_timestamp_reading_fails_closed() {
    let eval_now = now();
    let stale_epoch = eval_now.timestamp() - (DEFAULT_MAX_TELEMETRY_AGE_S as i64 + 60);
    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);

    let mut snap = healthy_meters(45.0, 50.0, 15.0);
    snap["meters"]["bonsai"] = json!({
        "ok": true,
        "online": true,
        "as_of": stale_epoch
    });
    let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
    assert!(d.allowed);
    assert_ne!(d.provider, Some(ProviderKind::Bonsai));
    assert_ne!(
        d.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Bonsai)
    );
    let bonsai = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Bonsai)
        .unwrap();
    assert!(!bonsai.eligible);
    assert_eq!(bonsai.reason, "stale_telemetry");

    let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
    let stale_providers = json!({
        "bonsai": {
            "running": true,
            "healthy": true,
            "as_of": stale_epoch
        }
    });
    let d_prov = evaluate_at(&r, &snap_cloud, &stale_providers, None, eval_now);
    assert!(d_prov.allowed);
    assert_ne!(d_prov.provider, Some(ProviderKind::Bonsai));
    assert_ne!(
        d_prov.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Bonsai)
    );
}

#[test]
fn bonsai_unhealthy_timestamp_reading_fails_closed() {
    let eval_now = now();
    let fresh_epoch = eval_now.timestamp() - 30;
    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);

    let mut snap = healthy_meters(45.0, 50.0, 15.0);
    snap["meters"]["bonsai"] = json!({
        "ok": true,
        "healthy": false,
        "as_of": fresh_epoch
    });
    let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
    assert!(d.allowed);
    assert_ne!(d.provider, Some(ProviderKind::Bonsai));
    assert_ne!(
        d.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Bonsai)
    );
    let bonsai = d
        .considered_providers
        .iter()
        .find(|c| c.provider == ProviderKind::Bonsai)
        .unwrap();
    assert!(!bonsai.eligible);
    assert_eq!(bonsai.reason, "bonsai_offline");

    let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
    let unhealthy_providers = json!({
        "bonsai": {
            "running": true,
            "healthy": false,
            "as_of": fresh_epoch
        }
    });
    let d_prov = evaluate_at(&r, &snap_cloud, &unhealthy_providers, None, eval_now);
    assert!(d_prov.allowed);
    assert_ne!(d_prov.provider, Some(ProviderKind::Bonsai));
    assert_ne!(
        d_prov.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Bonsai)
    );
}

#[test]
fn bonsai_fresh_healthy_timestamp_reading_is_eligible_primary() {
    let eval_now = now();
    let fresh_epoch = eval_now.timestamp() - 30;
    let mut r = req(TaskKind::Mechanical, RiskLevel::Low);
    r.scope_size = Some(ScopeSize::Small);

    let mut snap = healthy_meters(45.0, 50.0, 15.0);
    snap["meters"]["bonsai"] = json!({
        "ok": true,
        "online": true,
        "as_of": fresh_epoch
    });
    let d = evaluate_at(&r, &snap, &json!({}), None, eval_now);
    assert!(d.allowed);
    assert_eq!(d.provider, Some(ProviderKind::Bonsai));
    assert_eq!(d.model.as_deref(), Some("bonsai-2.5-27b"));
    assert_eq!(d.effort, Some(EffortLevel::Low));
    assert_eq!(
        d.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Antigravity)
    );

    let snap_cloud = healthy_meters(45.0, 50.0, 15.0);
    let healthy_providers = json!({
        "bonsai": {
            "running": true,
            "healthy": true,
            "as_of": fresh_epoch
        }
    });
    let d_prov = evaluate_at(&r, &snap_cloud, &healthy_providers, None, eval_now);
    assert!(d_prov.allowed);
    assert_eq!(d_prov.provider, Some(ProviderKind::Bonsai));
    assert_eq!(d_prov.model.as_deref(), Some("bonsai-2.5-27b"));
    assert_eq!(d_prov.effort, Some(EffortLevel::Low));
    assert_eq!(
        d_prov.fallback.as_ref().map(|f| f.provider),
        Some(ProviderKind::Antigravity)
    );
}
