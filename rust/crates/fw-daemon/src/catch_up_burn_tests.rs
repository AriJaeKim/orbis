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

pub(crate) fn raw_snapshot(now: DateTime<Utc>, used: f64) -> Value {
    let mut s = snapshot(now, used);
    s.as_object_mut().unwrap().remove("provider_pacing_modes");
    s
}

pub(crate) fn active(s: &Value, t: Option<&ToggleState>, now: DateTime<Utc>) -> bool {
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
    assert_eq!(choice.provider, expected);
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
        .provider.as_str()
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

fn pick(s: &Value, policy: Option<&crate::auto_router::AutoRoutePolicy>, now: DateTime<Utc>) -> String {
    crate::web_host_routes::select_cloud_candidate(
        s,
        &json!({}),
        RiskLevel::Medium,
        policy,
        None,
        true,
        now,
    )
    .unwrap()
    .provider.as_str().to_owned()
}

/// Claude at `claude_used` and Codex 5 points behind pace, both in Catch Up.
fn two_contenders(now: DateTime<Utc>, claude_used: f64) -> Value {
    let mut s = snapshot(now, claude_used);
    s["provider_pacing_modes"]["codex"] = json!("catch_up");
    s["meters"]["codex"]["weekly"] = json!({"pct":45.0, "window_min":10080,
        "resets_at":now + chrono::Duration::hours(84)});
    s
}

#[test]
fn request_filters_and_fallback_do_not_reset_a_settled_contender() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let codex_blocked = crate::auto_router::AutoRoutePolicy {
        allowed_providers: vec!["claude".into(), "gemini".into()],
        ..Default::default()
    };
    for policy in [None, Some(&codex_blocked)] {
        assert!(!active(&two_contenders(now, 50.0), None, now));
        let s = two_contenders(now, 49.0);
        for _ in 0..3 {
            let expected = if policy.is_some() { "claude" } else { "codex" };
            assert_eq!(pick(&s, policy, now), expected);
            assert!(!active(&s, None, now), "Settled at -1 must stay settled");
        }
    }
    let settled = two_contenders(now, 49.0);
    let mut excluded = json!({});
    crate::web_host_routes::disable_provider_in_map(&mut excluded, "claude");
    assert!(!catch_up_burn_active(&settled, &settled, &excluded, None, "claude", now));
    assert!(!active(&settled, None, now));
    // Filtering a provider the operator already disabled is still an operator disable.
    let mut operator = json!({"anthropic":{"enabled":false}});
    crate::web_host_routes::disable_provider_in_map(&mut operator, "claude");
    assert!(!catch_up_burn_active(&settled, &settled, &operator, None, "claude", now));
    assert!(active(&settled, None, now));
}

#[test]
fn an_older_meter_cannot_settle_a_newer_active_latch() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let earlier = now - chrono::Duration::seconds(30);
    assert!(active(&snapshot(now, 47.0), None, now));
    // Even a fresh evaluation can see an older meter.
    assert!(active(&snapshot(earlier, 50.0), None, now));
    assert!(active(&snapshot(now, 49.0), None, now));
}

#[test]
fn caps_and_limits_block_priority_without_resetting_the_latch() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    assert!(!active(&snapshot(now, 50.0), None, now));
    let mut limited = snapshot(now, 49.0);
    limited["meters"]["claude"]["limit_reached"] = json!(true);
    let mut capped = snapshot(now, 49.0);
    capped["meters"]["claude"]["five_hour"]["pct"] = json!(99.0);
    for s in [limited, capped] {
        assert!(!active(&s, None, now));
        assert!(!active(&snapshot(now, 49.0), None, now));
    }
}

#[test]
fn unavailable_settings_give_no_priority() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let mut s = snapshot(now, 40.0);
    assert!(active(&s, None, now));
    s["pre_reset_burn_settings_unavailable"] = json!(true);
    assert!(!active(&s, None, now));
    let mut t = ToggleState::default();
    t.provider_pacing.entry("claude".into()).or_default().mode = Some("catch_up".into());
    assert!(active(&s, Some(&t), now), "loaded settings are authoritative");
}

#[test]
fn a_new_weekly_window_starts_fresh_without_an_invalid_poll() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let hours = chrono::Duration::hours;
    assert!(!active(&snapshot(now, 50.0), None, now));
    let mut jitter = snapshot(now, 49.0);
    jitter["meters"]["claude"]["seven_day"]["resets_at"] = json!(now + hours(84) + chrono::Duration::seconds(90));
    assert!(!active(&jitter, None, now), "poll jitter is the same window");
    // 84 hours into the next window: again 50% elapsed, now one point behind pace.
    let next = now + hours(168);
    assert!(active(&snapshot(next, 49.0), None, next));
}

#[test]
fn ordinary_dispatch_skips_providers_over_a_saved_cap_or_reserve() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let base = |claude_5h: f64| {
        let mut s = snapshot(now, 35.0);
        s["provider_pacing_modes"]["claude"] = json!("normal");
        s["meters"]["claude"]["five_hour"]["pct"] = json!(claude_5h);
        s["meters"]["codex"]["five_hour"]["pct"] = json!(70.0);
        s
    };
    let capped = |s: &Value| worker_capped(s, &json!({}), "claude", now);
    assert_routes(&base(30.0), now, ProviderKind::Claude);
    for (cap, reserve) in [(Some(30.0), None), (None, Some(70.0))] {
        let mut t = ToggleState::default();
        let saved = t.provider_pacing.entry("anthropic".into()).or_default();
        saved.hard_cap_pct = cap;
        saved.reserve_5h_pct = reserve;
        let mut s = base(30.0);
        assert!(!capped(&s));
        overlay_pre_reset_burn_windows(&mut s, &t);
        assert!(capped(&s));
        assert_routes(&s, now, ProviderKind::Codex);
        let request = req(TaskKind::Implementation, RiskLevel::Medium);
        let decide = |is_orchestrator| {
            evaluate_for_tier(&request, &s, &json!({}), None, now,
                TierSelection { is_orchestrator, tier: None, rule: None, policy: None }, |_| true)
        };
        let row = |d: DispatchDecision| {
            d.considered_providers.into_iter().find(|p| p.provider == ProviderKind::Claude).unwrap()
        };
        assert_eq!(row(decide(false)).reason, "hard_cap");
        assert!(row(decide(true)).eligible, "orchestrators bypass saved pacing");
    }
    let mut invalid = base(1.0);
    invalid["provider_worker_caps"] = json!({"claude":null});
    assert!(capped(&invalid));
}

#[test]
fn a_slower_alias_beats_catch_up_streams() {
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let mut s = snapshot(now, 40.0);
    s["provider_pacing_modes"]["anthropic"] = json!("never_hold_slow");
    let mut t = ToggleState::default();
    t.provider_pacing.entry("claude".into()).or_default().mode = Some("catch_up".into());
    t.provider_pacing.entry("anthropic".into()).or_default().mode = Some("never_hold_slow".into());
    for toggles in [None, Some(&t)] {
        for name in ["claude", "anthropic"] {
            assert_eq!(
                stream_concurrency(&s, &s, &Value::Null, toggles, name, false, now),
                StreamConcurrency::Serial
            );
        }
    }
}
