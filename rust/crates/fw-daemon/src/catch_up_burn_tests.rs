use super::*;
use crate::dispatch_eval::tests::{healthy_meters, req};
use crate::slot_refill_concurrency::{burn_raises_quota_cap, stream_concurrency};
use fw_core::pacing_concurrency::StreamConcurrency;

pub(crate) fn snapshot(now: DateTime<Utc>, used: f64) -> Value {
    let mut status = healthy_meters(60.0, 10.0, 20.0);
    status["provider_pacing_modes"] = json!({"claude":"catch_up"});
    let meter = &mut status["meters"]["claude"];
    meter["as_of"] = json!(now);
    meter["five_hour"]["resets_at"] = json!(now + chrono::Duration::hours(3));
    meter["seven_day"] = json!({"pct":used, "window_min":10080,
        "resets_at":now + chrono::Duration::hours(84)});
    status["meters"]["codex"]["as_of"] = json!(now);
    status["meters"].as_object_mut().unwrap().remove("gemini");
    status
}

fn active(s: &Value, t: Option<&ToggleState>, now: DateTime<Utc>) -> bool {
    catch_up_burn_active(s, s, &Value::Null, t, "claude", now)
}

fn assert_routes(s: &Value, now: DateTime<Utc>, expected: ProviderKind) {
    let request = req(TaskKind::Implementation, RiskLevel::Medium);
    let decision = evaluate_at(&request, s, &json!({}), None, now);
    assert_eq!(decision.provider, Some(expected));
    let choice = crate::web_host_routes::select_cloud_candidate(
        s,
        &json!({}),
        RiskLevel::Medium,
        None,
        None,
        true,
        now,
    )
    .unwrap();
    assert_eq!(choice.0, expected.as_str());
}

#[test]
fn under_pace_prioritizes_catch_up_and_respects_host_pressure() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let s = snapshot(now, 49.0);
    assert_routes(&s, now, ProviderKind::Claude);
    let streams = |busy| stream_concurrency(&s, &s, &Value::Null, None, "claude", busy, now);
    assert_eq!(streams(false), StreamConcurrency::Parallel);
    assert_eq!(streams(true), StreamConcurrency::Normal);
    let mut normal = s.clone();
    normal["provider_pacing_modes"]["claude"] = json!("normal");
    assert_routes(&normal, now, ProviderKind::Codex);
    let mut t = ToggleState::default();
    t.provider_pacing.entry("claude".into()).or_default().mode = Some("catch_up".into());
    let pick = |t: &ToggleState| {
        crate::web_host_routes::select_cloud_candidate(
            &normal,
            &json!({}),
            RiskLevel::Medium,
            None,
            Some(t),
            true,
            now,
        )
        .unwrap()
        .0
    };
    assert_eq!(pick(&t), "claude");
    t.provider_pacing.get_mut("claude").unwrap().hard_cap_pct = Some(55.0);
    assert_eq!(pick(&t), "codex");
}

#[test]
fn exits_at_zero_reenters_at_minus_two_and_resets_on_hold_or_disable() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    for (used, expected) in [
        (49.9, true),
        (50.0, false),
        (48.1, false), // Weekly glide reports tenths of a percentage point.
        (48.0, true),
        (49.9, true),
    ] {
        assert_eq!(active(&snapshot(now, used), None, now), expected, "{used}");
    }
    for mode in ["hold", "normal"] {
        let mut s = snapshot(now, 50.0);
        assert!(!active(&s, None, now));
        s["provider_pacing_modes"]["claude"] = json!(mode);
        assert!(!active(&s, None, now));
        assert!(active(&snapshot(now, 49.9), None, now));
    }
}

#[test]
fn on_or_ahead_of_pace_returns_to_normal_routing() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    for used in [50.0, 56.0] {
        let s = snapshot(now, used);
        assert_routes(&s, now, ProviderKind::Codex);
        assert_eq!(
            stream_concurrency(&s, &s, &Value::Null, None, "claude", false, now),
            StreamConcurrency::Normal
        );
    }
}

#[test]
fn worker_and_lower_caps_and_reserve_are_inclusive() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let mut s = snapshot(now, 85.0);
    s["meters"]["claude"]["seven_day"]["resets_at"] = json!(now + chrono::Duration::hours(12));
    assert!(!burn_raises_quota_cap(&s, None, "claude"));
    assert!(!active(&s, None, now));
    s["meters"]["claude"]["seven_day"]["pct"] = json!(84.9);
    assert!(active(&s, None, now));
    s["meters"]["claude"]["five_hour"]["pct"] = json!(85.0);
    assert!(!active(&s, None, now));
    for (cap, reserve) in [(Some(60.0), None), (None, Some(40.0))] {
        let mut s = snapshot(now, 49.0);
        let mut t = ToggleState::default();
        let saved = t.provider_pacing.entry("anthropic".into()).or_default();
        saved.hard_cap_pct = cap;
        saved.reserve_5h_pct = reserve;
        assert!(!active(&s, Some(&t), now));
        overlay_pre_reset_burn_windows(&mut s, &t);
        assert!(!active(&s, None, now));
        s["meters"]["claude"]["five_hour"]["pct"] = json!(59.9);
        assert!(active(&s, Some(&t), now));
    }
}

#[test]
fn unknown_stale_or_missing_buckets_clear_the_latch() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    for (key, value) in [
        ("stale", json!(true)),
        ("as_of", json!(now - chrono::Duration::days(1))),
        ("seven_day", Value::Null),
        ("five_hour", Value::Null),
        ("seven_day", json!({"pct":null})),
        ("hold", json!(true)),
    ] {
        assert!(!active(&snapshot(now, 50.0), None, now));
        let mut s = snapshot(now, 49.0);
        s["meters"]["claude"][key] = value;
        assert!(!active(&s, None, now), "{key}");
        assert!(active(&snapshot(now, 49.0), None, now), "{key}");
    }
}
