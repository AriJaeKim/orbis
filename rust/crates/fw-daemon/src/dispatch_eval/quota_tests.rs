use super::*;
use super::tests::{codex_from_app_server, healthy_meters, now};
use serde_json::json;

#[test]
fn pre_reset_burn_cannot_start_by_stepping_the_clock_into_the_window() {
    let at = now();
    let t = at.timestamp();
    let mut status = healthy_meters(80., 10., 10.);
    let meter = &mut status["meters"]["claude"];
    meter["as_of"] = json!(t);
    meter["five_hour"]["resets_at_epoch"] = json!(t + 1_860);
    meter["seven_day"]["resets_at_epoch"] = json!(t + 86_400);
    let burn = |status: &Value, seconds| {
        let now = at + chrono::Duration::seconds(seconds);
        let report = pre_reset_burn_status(status, &json!({}), now);
        let active = &report["providers"]["claude"]["pre_reset_burn_active"];
        let pace = usage::provider_pace(status, &json!({}), None, "claude", now);
        assert_eq!(active, &json!(pace.reset_burn));
        active.clone()
    };
    assert_eq!(burn(&status, 0), false);
    assert_eq!(burn(&status, 120), false);
    status["meters"]["claude"]["as_of"] = json!(t + 120);
    assert_eq!(burn(&status, 120), true);
    assert_eq!(burn(&status, 119), Value::Null);
    assert_eq!(burn(&status, 1_860), Value::Null);
}

#[test]
fn pre_reset_burn_rejects_rollback_past_a_check_or_snapshot_without_age_min() {
    let at = now();
    let t = at.timestamp();
    let mut status = healthy_meters(10., 80., 10.);
    status["provider_pre_reset_burn_windows"] = json!({"codex": 30});
    let meter = &mut status["meters"]["codex"];
    meter["as_of"] = json!(t - 120);
    meter["five_hour"]["resets_at_epoch"] = json!(t + 600);
    meter["weekly"]["resets_at_epoch"] = json!(t + 86_400);
    assert!(meter.get("age_min").is_none());
    let burn = |s: &Value, when| {
        let report = pre_reset_burn_status(s, &json!({}), when);
        let active = &report["providers"]["codex"]["pre_reset_burn_active"];
        let pace = usage::provider_pace(s, &json!({}), None, "codex", when);
        assert_eq!(active, &json!(pace.reset_burn));
        active.clone()
    };
    let rolled_back = at - chrono::Duration::seconds(1);
    assert_eq!(burn(&status, rolled_back), true);
    for field in ["checked_at", "last_error", "snapshot_at", "updated_at"] {
        let mut stamped = status.clone();
        if field == "checked_at" {
            stamped["meters"]["codex"][field] = json!(t);
        } else if field == "last_error" {
            stamped["meters"]["codex"]["checked_at"] = json!(t - 120);
            stamped["meters"]["codex"][field] = json!({"error": "timeout", "checked_at": t});
        } else {
            stamped[field] = json!(at.to_rfc3339());
        }
        assert_eq!(burn(&stamped, at), true, "{field}");
        assert_eq!(burn(&stamped, rolled_back), Value::Null, "{field}");
    }
}

#[test]
fn pre_reset_burn_rejects_contradictory_age_and_impossible_companion_window() {
    let at = now();
    let t = at.timestamp();
    let mut status = healthy_meters(80., 10., 10.);
    let meter = &mut status["meters"]["claude"];
    meter["five_hour"]["resets_at_epoch"] = json!(t + 600);
    meter["seven_day"]["resets_at_epoch"] = json!(t + 604_800 - 120);
    let burn = |s: &Value| usage::provider_pace(s, &json!({}), None, "claude", at).reset_burn;
    assert_eq!(burn(&status), Some(true));
    for age in [json!(-0.1), json!(3), json!("invalid")] {
        status["meters"]["claude"]["age_min"] = age;
        assert_eq!(burn(&status), None);
    }
    status["meters"]["claude"]["age_min"] = json!(2);
    status["meters"]["claude"]["seven_day"]["resets_at_epoch"] = json!(t + 604_800);
    assert_eq!(burn(&status), None);
    assert!(!worker_capped(&status, &json!({}), "claude", at));
}

/// `(name, hard_cap_pct, reserve_5h_pct)` for each saved pacing entry.
type SavedPacing<'a> = (&'a str, Option<f64>, Option<f64>);

fn saved_pacing(entries: &[SavedPacing<'_>]) -> ToggleState {
    let mut t = ToggleState::default();
    for &(name, hard_cap_pct, reserve_5h_pct) in entries {
        let saved = t.provider_pacing.entry(name.into()).or_default();
        saved.hard_cap_pct = hard_cap_pct;
        saved.reserve_5h_pct = reserve_5h_pct;
    }
    t
}

#[test]
fn pacing_caps_use_strictest_explicit_alias_and_isolate_providers() {
    let caps = |entries: &[SavedPacing<'_>], provider| {
        usage::pacing_caps(Some(&saved_pacing(entries)), provider)
    };
    let default = Some((WORKER_CAP_PCT, WORKER_CAP_PCT));
    assert_eq!(usage::pacing_caps(None, "gemini"), default);
    for provider in ["gemini", "antigravity", "agy"] {
        for (entries, expected) in [
            (&[("gemini", None, None)][..], default),
            (&[("gemini", Some(60.0), None)], Some((60.0, 60.0))),
            (&[("gemini", Some(99.0), None)], Some((HARD_CAP_PCT, HARD_CAP_PCT))),
            (&[("gemini", Some(95.0), None), ("antigravity", None, Some(10.0))], Some((90.0, 95.0))),
            (&[("gemini", Some(95.0), None), ("antigravity", Some(89.0), None)], Some((89.0, 89.0))),
            (&[("gemini", Some(95.0), None), ("agy", Some(f64::NAN), None)], None),
        ] {
            assert_eq!(caps(entries, provider), expected, "{provider}: {entries:?}");
        }
    }
    for (cap, codex) in [(95.0, Some((95.0, 95.0))), (f64::NAN, None)] {
        let entries = [("codex", Some(cap), None)];
        assert_eq!(caps(&entries, "codex"), codex);
        assert_eq!(caps(&entries, "claude"), default);
        assert_eq!(caps(&entries, "gemini"), default);
    }
}

#[test]
fn dispatch_honors_saved_cap_and_defaults_to_worker_cap() {
    // Only Claude has headroom to spare, so the decision turns on its cap alone.
    let held = |t: &ToggleState, providers: &Value, window: &str, pct: f64| {
        let mut status = healthy_meters(10., 99., 99.);
        status["meters"]["claude"][window]["pct"] = json!(pct);
        usage::overlay_pacing_caps(status.as_object_mut().unwrap(), t);
        let capped = worker_capped(&status, providers, "claude", now());
        let request = super::tests::req(TaskKind::Implementation, RiskLevel::Medium);
        let decision = evaluate_at(&request, &status, providers, None, now());
        assert_eq!(decision.provider != Some(ProviderKind::Claude), capped, "{window} {pct}: {decision:?}");
        capped
    };
    let none = json!({});
    let unset = saved_pacing(&[("claude", None, None)]);
    let saved = saved_pacing(&[("claude", Some(95.0), None)]);
    let invalid = saved_pacing(&[("claude", Some(f64::NAN), None)]);
    let other = saved_pacing(&[("codex", Some(95.0), None)]);
    let registry = json!({"claude":{"caps":{"five_hour_pct":90, "weekly_pct":90}}});
    for window in ["five_hour", "seven_day"] {
        for (t, providers, pct, expected) in [
            (&saved, &none, 88.0, false),
            (&saved, &none, 94.9, false),
            (&saved, &none, 95.0, true),
            (&unset, &none, 84.9, false),
            (&unset, &none, 85.0, true),
            (&other, &none, 85.0, true),
            (&invalid, &none, 10.0, true),
            (&saved, &registry, 89.9, false),
            (&saved, &registry, 90.0, true),
        ] {
            assert_eq!(held(t, providers, window, pct), expected, "{window} {pct}");
        }
    }
    // A reserve on a sibling alias lowers the 5h cap only.
    let reserve = saved_pacing(&[("claude", Some(95.0), None), ("anthropic", None, Some(10.0))]);
    assert!(!held(&reserve, &none, "five_hour", 88.0));
    assert!(held(&reserve, &none, "five_hour", 90.0));
    assert!(!held(&reserve, &none, "seven_day", 94.9));
    assert!(held(&reserve, &none, "seven_day", 95.0));
}

#[test]
fn worker_capped_respects_lower_provider_caps_per_window() {
    for (window, cap) in [("five_hour", "five_hour_pct"), ("seven_day", "weekly_pct")] {
        let mut status = healthy_meters(10., 10., 10.);
        status["meters"]["claude"][window]["pct"] = json!(75);
        assert!(!worker_capped(&status, &json!({}), "claude", now()));
        let providers = json!({"claude":{"caps":{(cap):70}}});
        assert!(worker_capped(&status, &providers, "claude", now()));
    }
}

#[test]
fn worker_capped_fails_closed_on_partial_or_missing_windows() {
    let mut status = healthy_meters(10., 10., 10.);
    assert!(!worker_capped(&status, &json!({}), "claude", now()));
    for (session, weekly) in [(Some(90.), None), (None, Some(85.)), (Some(10.), None),
                               (None, None), (Some(85.), Some(10.)), (Some(10.), Some(85.))] {
        status["meters"]["claude"]["five_hour"]["pct"] = json!(session);
        status["meters"]["claude"]["seven_day"]["pct"] = json!(weekly);
        assert!(worker_capped(&status, &json!({}), "claude", now()));
    }
    status["meters"]["claude"]["seven_day"]["pct"] = json!(10);
    status["meters"]["claude"]["limit_reached"] = json!(true);
    assert!(worker_capped(&status, &json!({}), "claude", now()));
}

#[test]
fn quota_resets_use_dispatch_freshness_and_window_priority() {
    let now = now();
    let reset = now.timestamp() + 7200;
    let mut status = healthy_meters(100.0, 5.0, 5.0);
    status["meters"]["claude"]["five_hour"]["resets_at_epoch"] = json!(reset);
    for age in [240, -240] {
        status["meters"]["claude"]["age_min"] = json!(age);
        assert!(matches!(
            read_cloud_meter(&status, ProviderKind::Claude, now),
            MeterReading::Unusable("stale_telemetry")
        ));
        assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
        assert_eq!(exhausted_reset_ms(&status, "claude", now), None);
    }

    let mut status = healthy_meters(15.0, 5.0, 5.0);
    for (key, minutes) in [
        ("primary", 30),
        ("primary", 300),
        ("weekly", 10080),
        ("secondary", 10080),
    ] {
        status["meters"]["claude"][key] =
            json!({"pct": 100, "window_min": minutes, "resets_at_epoch": reset});
        assert!(matches!(
            read_cloud_meter(&status, ProviderKind::Claude, now),
            MeterReading::Known { session: Some(s), weekly: Some(w), .. }
                if s.pct == 15.0 && w.pct == 35.0
        ));
        assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
        assert_eq!(exhausted_reset_ms(&status, "claude", now), None);
    }
    status["meters"]["claude"]["five_hour"] = json!({"reset_passed": true});
    assert_eq!(schedule_quota_reset_ms(&status, "claude", now), None);
}

#[test]
fn quota_resets_keep_independent_evidence_and_latest_exhaustion() {
    let now = now();
    let session = now.timestamp() + 900;
    let weekly = now.timestamp() + 86400;
    let mut status = healthy_meters(5.0, 5.0, 100.0);
    status["meters"]["gemini"]["primary"]["resets_at_epoch"] = json!(session);
    status["meters"]["gemini"]["secondary"] = Value::Null;
    let check = |status: &Value, reset: i64| {
        let expected = Some(reset * 1000);
        assert_eq!(schedule_quota_reset_ms(status, "antigravity", now), expected);
        assert_eq!(exhausted_reset_ms(status, "antigravity", now), expected);
    };
    check(&status, session);
    status["meters"]["gemini"]["secondary"] =
        json!({"pct": 100, "window_min": 10080, "resets_at_epoch": weekly});
    check(&status, weekly);
    status["meters"]["gemini"]["primary"]["reset_invalid"] = json!(true);
    check(&status, weekly);

    // Wrong-duration generic slots alone are not quota evidence either.
    status["meters"]["gemini"]["primary"] =
        json!({"pct": 100, "window_min": 30, "resets_at_epoch": session});
    status["meters"]["gemini"]["secondary"]["window_min"] = json!(300);
    assert_eq!(schedule_quota_reset_ms(&status, "antigravity", now), None);
}

#[test]
fn quota_resets_recognize_weekly_only_codex_primary_with_plan_evidence() {
    let now = now();
    let reset = now.timestamp() + 86400;
    let mut meter = codex_from_app_server(json!({
        "rateLimitsByLimitId": {"codex": {
            "limitId": "codex", "planType": "pro",
            "primary": {"windowDurationMins": 10080, "usedPercent": 100, "resetsAt": reset},
            "secondary": null
        }}
    }));
    assert_eq!(meter["five_hour_applicable"], false);
    // Keep just the original generic slot, without the normalized alias.
    meter["weekly"] = Value::Null;
    let mut status = json!({"meters": {"codex": meter}});
    assert!(matches!(
        read_cloud_meter(&status, ProviderKind::Codex, now),
        MeterReading::Known { session: None, weekly: Some(w), .. } if w.pct == 100.0
    ));
    assert_eq!(
        schedule_quota_reset_ms(&status, "codex", now),
        Some(reset * 1000)
    );
    status["meters"]["codex"]["plan_type"] = json!("unknown");
    assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
}

#[test]
fn reported_limit_requires_an_unambiguous_reset_and_only_holds_schedules() {
    let now = now();
    let reset = now.timestamp() + 900;
    let mut status = json!({"meters": {"codex": {
        "ok": true, "as_of": now.timestamp(), "limit_reached": "rate_limit_reached",
        "primary": {"pct": 80, "resets_at_epoch": reset}
    }}});
    assert_eq!(
        schedule_quota_reset_ms(&status, "codex", now),
        Some(reset * 1000)
    );
    assert_eq!(exhausted_reset_ms(&status, "codex", now), None);
    status["meters"]["codex"]["primary"]["window_min"] = json!(30);
    assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
    status["meters"]["codex"]["primary"]["window_min"] = json!(300);
    status["meters"]["codex"]["primary"]["resets_at_epoch"] = json!(now.timestamp() + 18001);
    assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
    status["meters"]["codex"]["primary"]["resets_at_epoch"] = json!(reset);
    status["meters"]["codex"]["secondary"] = json!({"pct": 10, "resets_at_epoch": reset + 60});
    assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
    status["meters"]["codex"]["secondary"] = Value::Null;
    status["meters"]["codex"]["limit_reached"] = json!("workspace_limit_reached");
    assert_eq!(schedule_quota_reset_ms(&status, "codex", now), None);
}

#[test]
fn known_quota_exhausted_survives_missing_or_unusable_companion_window() {
    let at = now();
    let ts = at.to_rfc3339();
    // Exhausted 5h with missing/null/invalid weekly still reads as exhausted.
    for weekly in [Value::Null, json!({"pct": "bad"}), json!({"reset_invalid": true})] {
        let status = json!({
            "meters": {
                "claude": {
                    "ok": true, "stale": false, "as_of": ts,
                    "five_hour": {"pct": QUOTA_EXHAUSTED_PCT},
                    "seven_day": weekly,
                }
            }
        });
        assert!(known_quota_exhausted(&status, ProviderKind::Claude, at));
    }
    // Exhausted weekly with missing/unusable 5h still reads as exhausted.
    for session in [Value::Null, json!({"reset_invalid": true})] {
        let status = json!({
            "meters": {
                "codex": {
                    "ok": true, "stale": false, "as_of": ts,
                    "five_hour": session,
                    "weekly": {"pct": QUOTA_EXHAUSTED_PCT, "window_min": 10080},
                }
            }
        });
        assert!(known_quota_exhausted(&status, ProviderKind::Codex, at));
    }
    // Explicit limit_reached stays exhausted even when companion windows are absent.
    let limited = json!({
        "meters": {
            "claude": {"ok": true, "stale": false, "as_of": ts, "limit_reached": true}
        }
    });
    assert!(known_quota_exhausted(&limited, ProviderKind::Claude, at));
    // Healthy partial window, stale, demo, or ok:false must not report exhausted.
    let partial_healthy = json!({
        "meters": {
            "claude": {
                "ok": true, "stale": false, "as_of": ts,
                "five_hour": {"pct": 20.0},
            }
        }
    });
    assert!(!known_quota_exhausted(&partial_healthy, ProviderKind::Claude, at));
    let mut stale = limited.clone();
    stale["meters"]["claude"]["stale"] = json!(true);
    assert!(!known_quota_exhausted(&stale, ProviderKind::Claude, at));
}

#[test]
fn schedule_defers_at_global_cap_without_reporting_full_exhaustion() {
    let at = now();
    let reset = at.timestamp() + 900;
    for key in ["five_hour", "weekly"] {
        let mut status = healthy_meters(5., 5., 5.);
        status["meters"]["codex"][key] = json!({"pct":94.99, "resets_at_epoch":reset});
        assert_eq!(schedule_quota_reset_ms(&status, "codex", at), None);
        status["meters"]["codex"][key]["pct"] = json!(95.);
        assert_eq!(schedule_quota_reset_ms(&status, "codex", at), Some(reset * 1000));
        assert_eq!(exhausted_reset_ms(&status, "codex", at), None);
        status["meters"]["codex"]["stale"] = json!(true);
        assert_eq!(schedule_quota_reset_ms(&status, "codex", at), None);
    }
}
