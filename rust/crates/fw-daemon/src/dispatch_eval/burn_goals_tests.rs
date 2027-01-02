use super::burn_goals::{BurnGoalState, evaluate_burn_goal, evaluate_burn_goals};
use super::tests::{healthy_meters, now, req};
use super::*;
use crate::toggles::{BurnGoalMode, BurnTimeGoal, ToggleState, ToggleStore};
use serde_json::json;
use std::collections::BTreeMap;

fn deadline_goal(enabled: bool, at: &str, target_pct: f64) -> BurnTimeGoal {
    BurnTimeGoal {
        enabled,
        mode: BurnGoalMode::ByDeadline,
        target_reset_at: Some(at.to_owned()),
        target_pct,
        note: Some("banked reset".into()),
    }
}

fn on_pace_goal(enabled: bool, target_pct: f64) -> BurnTimeGoal {
    BurnTimeGoal {
        enabled,
        mode: BurnGoalMode::ToOnPace,
        target_reset_at: None,
        target_pct,
        note: None,
    }
}

#[test]
fn w18_membership_both_goals_require_observation_inside_every_advertised_window() {
    let t = now();
    let future = (t + chrono::Duration::hours(2)).to_rfc3339();
    let mut status = healthy_meters(10., 10., 10.);
    status["snapshot_at"] = json!(t);
    status["meters"]["codex"]["checked_at"] = json!(t);
    status["meters"]["codex"]["weekly"]["resets_at_epoch"] = json!(t.timestamp() + 302_400);
    for goal in [deadline_goal(true, &future, 95.), on_pace_goal(true, 95.)] {
        let evaluate = |s: &Value| evaluate_burn_goal("codex", &goal, s, &Value::Null, t);
        assert!(evaluate(&status).active);
        for (field, duration) in [("weekly", 604_800), ("five_hour", 18_000)] {
            let mut sample = status.clone();
            // The original observation was two minutes before the successful heartbeat.
            for offset in [-119, 1] {
                sample["meters"]["codex"][field]["resets_at_epoch"] = json!(t.timestamp() + duration + offset);
                let result = evaluate(&sample);
                assert!(!result.active);
                assert_eq!(result.status, BurnGoalState::UnknownMeter);
                assert_eq!(result.required_pct_per_hour, None);
            }
        }
        let mut sample = status.clone();
        sample["meters"]["codex"]["five_hour"]["resets_at_epoch"] = json!(t.timestamp() + 18_000 - 120);
        assert!(evaluate(&sample).active);
        sample["meters"]["codex"]["as_of"] = json!(t.timestamp() + 1);
        assert_eq!(evaluate(&sample).status, BurnGoalState::UnknownMeter);
    }
}

#[test]
fn w18_membership_bad_weekly_window_does_not_cancel_an_independent_session_hold() {
    let t = now();
    let mut status = healthy_meters(10., 100., 10.);
    status["meters"]["codex"]["weekly"]["resets_at_epoch"] = json!(t.timestamp() + 604_800);
    status["meters"]["codex"]["five_hour"]["resets_at_epoch"] = json!(t.timestamp() + 60);
    assert_eq!(exhausted_reset_ms(&status, "codex", t), Some(t.timestamp_millis() + 60_000));
}

#[test]
fn burn_goal_status_computes_burning_met_expired_paused_and_unknown() {
    let t = now();
    let future = (t + chrono::Duration::hours(2)).to_rfc3339();
    let past = (t - chrono::Duration::minutes(1)).to_rfc3339();
    let exact = t.to_rfc3339();

    let mut snap = healthy_meters(20.0, 55.0, 25.0);
    // Codex: 5h=55%, weekly=30%, max=55%. Target=95% over 2h => 20.0%/hr.
    let burning = evaluate_burn_goal("codex", &deadline_goal(true, &future, 95.0), &snap, &json!({}), t);
    assert!(burning.active);
    assert_eq!(burning.status, BurnGoalState::Burning);
    assert_eq!(burning.remaining_secs, Some(7200));
    assert_eq!(burning.required_pct_per_hour, Some(20.0));
    assert_eq!(burning.current_pct, Some(55.0));

    // Met once current_pct >= target_pct.
    let met = evaluate_burn_goal("codex", &deadline_goal(true, &future, 55.0), &snap, &json!({}), t);
    assert!(!met.active);
    assert_eq!(met.status, BurnGoalState::Met);
    assert_eq!(met.required_pct_per_hour, Some(0.0));

    // Expired once now >= target_reset_at (both exact and past).
    for ts in [&exact, &past] {
        let exp = evaluate_burn_goal("codex", &deadline_goal(true, ts, 95.0), &snap, &json!({}), t);
        assert!(!exp.active);
        assert_eq!(exp.status, BurnGoalState::Expired);
        assert_eq!(exp.remaining_secs, Some(0));
        assert_eq!(exp.required_pct_per_hour, None);
    }

    // Paused when enabled == false.
    let paused = evaluate_burn_goal("codex", &deadline_goal(false, &future, 95.0), &snap, &json!({}), t);
    assert!(!paused.active);
    assert_eq!(paused.status, BurnGoalState::Paused);
    assert_eq!(paused.required_pct_per_hour, None);

    // Never burns past 100% or when limit_reached is true.
    snap["meters"]["codex"]["limit_reached"] = json!(true);
    let limited = evaluate_burn_goal("codex", &deadline_goal(true, &future, 100.0), &snap, &json!({}), t);
    assert!(!limited.active);
    assert_eq!(limited.status, BurnGoalState::Met);

    // Unknown/stale meter fails closed as unknown_meter.
    let mut stale = healthy_meters(20.0, 40.0, 25.0);
    stale["meters"]["codex"]["stale"] = json!(true);
    let unk = evaluate_burn_goal("codex", &deadline_goal(true, &future, 95.0), &stale, &json!({}), t);
    assert!(!unk.active);
    assert_eq!(unk.status, BurnGoalState::UnknownMeter);
    assert_eq!(unk.required_pct_per_hour, None);
}

#[test]
fn burn_goal_to_on_pace_tracks_even_pace_and_disengages_when_caught_up() {
    let t = now();
    let mut snap = healthy_meters(20.0, 30.0, 25.0);
    // 50% of 7-day window elapsed -> 3.5 days (302_400s) remaining -> even_pace_pct = 50.0%.
    let reset_epoch = t.timestamp() + 302_400;
    snap["meters"]["gemini"]["secondary"]["resets_at_epoch"] = json!(reset_epoch);
    snap["meters"]["gemini"]["secondary"]["pct"] = json!(30.0);

    let behind = evaluate_burn_goal("gemini", &on_pace_goal(true, 95.0), &snap, &json!({}), t);
    assert!(behind.active);
    assert_eq!(behind.status, BurnGoalState::Burning);
    assert_eq!(behind.even_pace_pct, Some(50.0));
    assert_eq!(behind.current_pct, Some(30.0));
    assert_eq!(behind.remaining_secs, Some(302_400));
    assert_eq!(behind.required_pct_per_hour, Some(0.24));

    // Once weekly usage reaches even_pace_pct (50.0%), auto-disengages as Met.
    snap["meters"]["gemini"]["secondary"]["pct"] = json!(50.0);
    let caught_up = evaluate_burn_goal("gemini", &on_pace_goal(true, 95.0), &snap, &json!({}), t);
    assert!(!caught_up.active);
    assert_eq!(caught_up.status, BurnGoalState::Met);
    assert_eq!(caught_up.even_pace_pct, Some(50.0));
}

#[test]
fn dispatch_eval_boosts_active_burn_goal_and_disengages_on_expiry_or_target() {
    let t = now();
    let request = req(TaskKind::Implementation, RiskLevel::Medium);
    let providers = json!({});

    // Baseline: antigravity has lowest usage (10%), codex has 50%.
    let base = healthy_meters(20.0, 50.0, 10.0);
    assert_eq!(
        evaluate_at(&request, &base, &providers, None, t).provider,
        Some(ProviderKind::Antigravity)
    );

    // Active provider burn goal on codex elevates codex into burn priority.
    let mut with_goal = base.clone();
    let future = (t + chrono::Duration::hours(2)).to_rfc3339();
    with_goal["burn_goals"] = json!({
        "codex": {
            "enabled": true,
            "mode": "by_deadline",
            "target_reset_at": future,
            "target_pct": 80.0
        }
    });
    assert_eq!(
        evaluate_at(&request, &with_goal, &providers, None, t).provider,
        Some(ProviderKind::Codex)
    );

    // Auto-disengages once deadline expires (at t + 2h).
    let expired_at = t + chrono::Duration::hours(2);
    let mut fresh_after = healthy_meters(20.0, 50.0, 10.0);
    fresh_after["meters"]["claude"]["as_of"] = json!(expired_at.to_rfc3339());
    fresh_after["meters"]["codex"]["as_of"] = json!(expired_at.to_rfc3339());
    fresh_after["meters"]["gemini"]["as_of"] = json!(expired_at.to_rfc3339());
    fresh_after["burn_goals"] = with_goal["burn_goals"].clone();
    assert_eq!(
        evaluate_at(&request, &fresh_after, &providers, None, expired_at).provider,
        Some(ProviderKind::Antigravity)
    );

    // Auto-disengages once current_pct reaches target_pct (50% >= 50%).
    let mut met_goal = base.clone();
    met_goal["burn_goals"] = json!({
        "codex": {
            "enabled": true,
            "mode": "by_deadline",
            "target_reset_at": future,
            "target_pct": 50.0
        }
    });
    assert_eq!(
        evaluate_at(&request, &met_goal, &providers, None, t).provider,
        Some(ProviderKind::Antigravity)
    );

    // Model-level burn goal targets a specific model (e.g. claude-sonnet-5-6).
    let mut model_goal = base;
    model_goal["burn_goals"] = json!({
        "claude-sonnet-5-6": {
            "enabled": true,
            "mode": "by_deadline",
            "target_reset_at": future,
            "target_pct": 85.0
        }
    });
    let decision = evaluate_at(&request, &model_goal, &providers, None, t);
    assert_eq!(decision.provider, Some(ProviderKind::Claude));
    assert_eq!(decision.model.as_deref(), Some("claude-sonnet-5-6"));
}

#[test]
fn dispatch_evaluate_http_and_slot_refill_surface_and_honor_burn_goals() {
    let dir = crate::storage::tests::temp_root("dispatch-burn-goals-http");
    let store = ToggleStore::new(&dir);
    let t = now();
    let future = (t + chrono::Duration::hours(3)).to_rfc3339();
    let patch = serde_json::from_value(json!({
        "burn_goals": {
            "codex": {
                "enabled": true,
                "mode": "by_deadline",
                "target_reset_at": future,
                "target_pct": 85.0,
                "note": "banked reset"
            }
        }
    }))
    .unwrap();
    let state: ToggleState = store.apply_patch(&patch, t.timestamp_millis()).unwrap();

    let status = healthy_meters(15.0, 55.0, 10.0);
    let token = "0123456789abcdef0123456789abcdef";
    let bearer = crate::http::BearerToken::new(token).unwrap();
    let snap = crate::http::Snapshot {
        status: &status.clone().into(),
        providers: &json!({}),
    };
    let body = r#"{"task_kind":"implementation","risk_level":"medium"}"#;
    let req_raw = format!(
        "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let resp = crate::http::route_with_toggles(
        req_raw.as_bytes(),
        &snap,
        Some(&store),
        Some(&bearer),
        t,
    );
    assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
    let parsed: Value = serde_json::from_slice(&resp.body).unwrap();
    assert_eq!(parsed["provider"], "codex");
    assert_eq!(parsed["burn_goals"]["codex"]["note"], "banked reset");
    assert_eq!(parsed["burn_goal_status"]["codex"]["active"], true);
    assert_eq!(parsed["burn_goal_status"]["codex"]["status"], "burning");
    assert_eq!(parsed["burn_goal_status"]["codex"]["remaining_secs"], 10800);
    assert_eq!(parsed["burn_goal_status"]["codex"]["required_pct_per_hour"], 10.0);

    // Slot refill concurrency recognizes active burn goal deadline as Parallel and stops after expiry.
    let modes = json!({"provider_pacing_modes": {"codex": "auto"}});
    assert_eq!(
        crate::slot_refill_concurrency::stream_concurrency(
            &status,
            &modes,
            &json!({}),
            Some(&state),
            "codex",
            false,
            t,
        ),
        fw_core::pacing_concurrency::StreamConcurrency::Parallel
    );
    assert!(
        crate::slot_refill_concurrency::burn_deadline(&status, &json!({}), Some(&state), "codex", t)
            .is_some()
    );
    let after_deadline = t + chrono::Duration::hours(3);
    assert_eq!(
        crate::slot_refill_concurrency::burn_deadline(
            &status,
            &json!({}),
            Some(&state),
            "codex",
            after_deadline,
        ),
        None
    );

    let all_statuses = evaluate_burn_goals(&BTreeMap::from([("codex".into(), state.burn_goals["codex"].clone())]), &status, &json!({}), t);
    assert_eq!(all_statuses["codex"].status, BurnGoalState::Burning);
}

#[test]
fn burn_goal_to_on_pace_ignores_5h_primary_elapsed_pct_when_weekly_timing_unknown() {
    let t = now();
    let mut snap = healthy_meters(20.0, 30.0, 25.0);
    // gemini has 5h primary (window_min=300) and weekly secondary (window_min=10080) with no reset timing.
    snap["meters"]["gemini"]["primary"]["window_min"] = json!(300);
    snap["meters"]["gemini"]["primary"]["elapsed_pct"] = json!(85.0);

    let st = evaluate_burn_goal("gemini", &on_pace_goal(true, 95.0), &snap, &json!({}), t);
    assert!(!st.active, "5h primary.elapsed_pct must not trigger weekly to_on_pace");
    assert_eq!(st.status, BurnGoalState::UnknownMeter);
    assert_eq!(st.even_pace_pct, None);

    // If primary is explicitly a weekly window (>= 10080 min) on a weekly-only codex meter, its elapsed_pct is valid.
    let weekly_codex = json!({
        "meters": {
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": t.to_rfc3339(),
                "plan_type": "pro",
                "five_hour_applicable": false,
                "advertised_min": [10080],
                "primary": { "pct": 25.0, "window_min": 10080, "elapsed_pct": 85.0 }
            }
        }
    });
    let weekly_primary = evaluate_burn_goal("codex", &on_pace_goal(true, 95.0), &weekly_codex, &json!({}), t);
    assert!(weekly_primary.active);
    assert_eq!(weekly_primary.status, BurnGoalState::Burning);
    assert_eq!(weekly_primary.even_pace_pct, Some(85.0));
}

#[test]
fn burn_goal_on_disallowed_model_never_triggers_burn() {
    let t = now();
    let future = (t + chrono::Duration::hours(2)).to_rfc3339();
    let mut state = ToggleState::default();
    state
        .burn_goals
        .insert("gpt-6-luna".into(), deadline_goal(true, &future, 95.0));

    let status = healthy_meters(20.0, 40.0, 10.0);
    let providers = json!({});
    assert!(!super::burn_goals::has_active_burn_goal(
        &state.burn_goals,
        &status,
        &providers,
        "codex",
        None,
        t,
    ));
    assert!(!super::burn_goals::has_active_burn_goal(
        &state.burn_goals,
        &status,
        &providers,
        "codex",
        Some("gpt-6-luna"),
        t,
    ));
    assert_eq!(
        super::burn_goals::active_goal_deadline(Some(&state), &status, &providers, "codex", t),
        None
    );
    assert_eq!(
        super::burn_goals::active_goal_target_cap(&state, &status, &providers, "codex", t),
        None
    );
    assert!(
        super::burn_goals::active_goal_models(&state.burn_goals, &status, &providers, "codex", t)
            .is_empty()
    );
    let modes = json!({"provider_pacing_modes": {"codex": "auto"}});
    assert_ne!(
        crate::slot_refill_concurrency::stream_concurrency(
            &status,
            &modes,
            &providers,
            Some(&state),
            "codex",
            false,
            t,
        ),
        fw_core::pacing_concurrency::StreamConcurrency::Parallel
    );
}

#[test]
fn burn_targets_stop_at_the_global_ceiling_without_hiding_meter_values() {
    let t = now();
    let future = (t + chrono::Duration::hours(1)).to_rfc3339();
    let goal = deadline_goal(true, &future, 100.);
    let mut snap = healthy_meters(10., 94., 10.);
    let report = |s: &Value| evaluate_burn_goal("codex", &goal, s, &json!({}), t);
    assert_eq!(report(&snap).required_pct_per_hour, Some(1.));
    snap["meters"]["codex"]["five_hour"]["pct"] = json!(95.);
    assert_eq!(report(&snap).status, BurnGoalState::Met);
    assert_eq!(report(&snap).current_pct, Some(95.));
    snap["meters"]["codex"]["weekly"]["elapsed_pct"] = json!(98.);
    assert!(!evaluate_burn_goal("codex", &on_pace_goal(true, 100.), &snap, &json!({}), t).active);
    let request = req(TaskKind::Implementation, RiskLevel::Medium);
    let decide = || evaluate_at(&request, &snap, &json!({}), None, t);
    let decision = decide();
    assert_eq!(decision, decide());
    let row = decision.considered_providers.iter().find(|r| r.provider == ProviderKind::Codex).unwrap();
    assert_eq!((row.eligible, row.session_pct, row.reason.as_str()), (false, Some(95.), "hard_cap"));
    assert_ne!(decision.provider, Some(ProviderKind::Codex));
    assert!(decision.eligible_fallbacks.iter().all(|r| r.provider != ProviderKind::Codex));
}
