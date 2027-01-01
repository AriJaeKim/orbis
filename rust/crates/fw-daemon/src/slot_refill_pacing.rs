//! Quota gates and stream modes for each provider.
use super::*;
use crate::dispatch_eval::{HARD_CAP_PCT, usage::catch_up_burn_active};
use crate::slot_refill_concurrency::{burn_deadline, burn_requests_parallel};
use fw_core::maximize_usage::GlidePathPosture;
use std::collections::BTreeSet;

#[path = "slot_refill_pacing/step_down.rs"]
pub(crate) mod step_down;

/// Burn-plan cap and step-down hold bound. Burn never raises it.
/// The refill gate uses the saved cap instead, up to [`HARD_CAP_PCT`].
pub(crate) const WORKER_HARD_CAP_PCT: f64 = crate::dispatch_eval::WORKER_CAP_PCT;

/// Returns true when a provider may admit `RefillMode::BurnUntilOnPace` work.
/// Fails closed when the gate is not `Allow` or when posture is `Even`, `StepDown`,
/// `Hold`, or `None` (unknown) without an explicit `burn` override.
pub(crate) fn burn_until_on_pace_eligible(
    gate: ProviderGateDecision,
    explicit_burn: bool,
    posture: Option<GlidePathPosture>,
) -> bool {
    gate == ProviderGateDecision::Allow
        && (explicit_burn || matches!(posture, Some(GlidePathPosture::CatchUp)))
}

/// Deterministic positive weight for weighted multi-provider burn balancing.
/// Favors providers further behind weekly pace (`deficit = -gap_pct`) and with
/// more remaining quota headroom (`100 - used_pct`).
pub(crate) fn burn_balance_weight(gap_pct: Option<f64>, used_pct: Option<f64>) -> u64 {
    let deficit = gap_pct.filter(|v| v.is_finite()).map_or(0.0, |g| (-g).max(0.0));
    let headroom = used_pct
        .filter(|v| v.is_finite())
        .map_or(10.0, |u| (100.0 - u).clamp(0.0, 100.0));
    let score = (deficit * 2.0 + headroom * 0.5).round();
    (score as u64).max(1)
}

/// Pick the eligible provider maximizing `weight / (assigned + 1)` via exact cross-multiplication.
/// Ties prefer higher weight, then earlier order.
pub(crate) fn select_balanced_provider(
    eligible: &[(&str, u64)],
    assigned: &BTreeMap<String, u64>,
) -> Option<usize> {
    let mut best: Option<(usize, u64, u64)> = None;
    for (idx, &(provider, weight)) in eligible.iter().enumerate() {
        let weight = weight.max(1);
        let count = assigned.get(provider).copied().unwrap_or(0);
        let better = match best {
            None => true,
            Some((_, best_weight, best_count)) => {
                let lhs = u128::from(weight) * u128::from(best_count + 1);
                let rhs = u128::from(best_weight) * u128::from(count + 1);
                lhs > rhs || (lhs == rhs && weight > best_weight)
            }
        };
        if better {
            best = Some((idx, weight, count));
        }
    }
    best.map(|(idx, _, _)| idx)
}

/// Live check for `RefillMode::BurnUntilOnPace` eligibility under a specific toggle state.
pub(crate) fn provider_burn_until_on_pace_eligible(
    status: &Value,
    modes: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    let gate = pacing_gate_with_toggles(status, modes, toggles, provider);
    let explicit_burn = burn_requests_parallel(modes, toggles, provider);
    let pace = crate::dispatch_eval::usage::provider_pace(status, providers, toggles, provider, now);
    let deadline = burn_deadline(status, providers, toggles, provider, now).is_some_and(|at| at > now);
    let catch_up_burn = catch_up_burn_active(status, modes, providers, toggles, provider, now);
    let goal_active = crate::dispatch_eval::burn_goals::has_active_burn_goal_opt(
        toggles, status, providers, provider, None, now,
    );
    burn_until_on_pace_eligible(
        gate,
        explicit_burn || deadline || catch_up_burn || goal_active,
        pace.weekly_posture,
    )
}

pub(super) struct ProviderStreams {
    pub gates: BTreeMap<String, ProviderGateDecision>,
    pub parallel: BTreeSet<String>,
    pub serial: BTreeSet<String>,
    pub burn_eligible: BTreeSet<String>,
    pub burn_weights: BTreeMap<String, u64>,
}

impl ProviderStreams {
    pub fn read(
        t: &ToggleState,
        policy: Option<&SlotRefillPolicy>,
        config: &Value,
        status: &Value,
        providers: &Value,
        ram: Option<f64>,
        cpu: Option<f64>,
    ) -> Self {
        let modes = pacing_modes(status, config, t);
        let mut gates = BTreeMap::new();
        for key in modes["provider_pacing_modes"]
            .as_object()
            .into_iter()
            .flat_map(|map| map.keys())
            .map(String::as_str)
            .chain(["codex", "claude", "gemini", "antigravity"])
        {
            gates.insert(key.to_owned(), pacing_gate_with_toggles(status, &modes, Some(t), key));
        }
        let (mut parallel, mut serial) = (BTreeSet::new(), BTreeSet::new());
        let (mut burn_eligible, mut burn_weights) = (BTreeSet::new(), BTreeMap::new());
        let constrained = policy.is_some_and(|p| host_constrained(p, ram, cpu));
        let now = chrono::Utc::now();
        for provider in gates.keys().chain(t.providers.keys()) {
            let group = match stream_concurrency(status, &modes, providers, Some(t), provider, constrained, now) {
                StreamConcurrency::Parallel => &mut parallel,
                StreamConcurrency::Serial => &mut serial,
                StreamConcurrency::Normal => continue,
            };
            group.insert(provider.clone());
        }
        for (provider, &gate) in &gates {
            let mut explicit_burn = burn_requests_parallel(&modes, Some(t), provider);
            let pace = crate::dispatch_eval::usage::provider_pace(status, providers, Some(t), provider, now);
            let deadline = burn_deadline(status, providers, Some(t), provider, now)
                .is_some_and(|at| at > now);
            let catch_up_burn = catch_up_burn_active(status, &modes, providers, Some(t), provider, now);
            let goal_active = crate::dispatch_eval::burn_goals::has_active_burn_goal(
                &t.burn_goals, status, providers, provider, None, now,
            );
            // A saved burn toggle is an opt-in, not proof of a live window.
            if burn::enabled(t, provider) && !deadline && !catch_up_burn && !goal_active
                && pace.reset_burn != Some(true)
                && !crate::web_host_routes::never_hold(&modes, Some(t), provider)
            {
                parallel.remove(provider);
                explicit_burn = false;
            }
            let adaptive = gate == ProviderGateDecision::Allow && !constrained
                && !serial.contains(provider) && burn::auto(status, &modes, providers, t, provider, now)
                && (deadline || goal_active || pace.weekly_posture == Some(GlidePathPosture::CatchUp)
                    || catch_up_burn);
            if adaptive {
                parallel.insert(provider.clone());
            }
            if burn_until_on_pace_eligible(
                gate, explicit_burn || deadline || catch_up_burn || goal_active, pace.weekly_posture,
            ) {
                burn_eligible.insert(provider.clone());
                burn_weights.insert(
                    provider.clone(),
                    burn_balance_weight(pace.weekly_gap_pct, pace.weekly_used_pct),
                );
            }
        }
        Self { gates, parallel, serial, burn_eligible, burn_weights }
    }

    fn allowed(&self) -> impl Iterator<Item = &String> {
        self.gates.iter().filter(|(_, gate)| **gate == ProviderGateDecision::Allow).map(|(name, _)| name)
    }

    pub fn allows_burn(&self) -> bool {
        self.allowed().any(|name| self.parallel.contains(name))
    }

    /// Serial providers start one worker, and only while nothing else runs.
    pub fn headroom(&self, active: Option<usize>) -> usize {
        if self.allowed().any(|name| !self.serial.contains(name)) {
            usize::MAX
        } else if self.allowed().next().is_some() {
            1usize.saturating_sub(active.unwrap_or(1))
        } else {
            0
        }
    }

    /// Headroom across providers eligible for `RefillMode::BurnUntilOnPace`.
    pub fn burn_eligible_headroom(&self, active: Option<usize>) -> usize {
        if self.burn_eligible.iter().any(|name| !self.serial.contains(name)) {
            usize::MAX
        } else if !self.burn_eligible.is_empty() {
            1usize.saturating_sub(active.unwrap_or(1))
        } else {
            0
        }
    }
}

fn flag_not_false(value: &Value) -> bool {
    !matches!(value, Value::Null | Value::Bool(false))
}

fn reset_expired_or_invalid(value: &Value, now_epoch_secs: f64) -> bool {
    let epoch = &value["resets_at_epoch"];
    if !epoch.is_null() {
        let Some(ts) = epoch.as_f64().filter(|v| v.is_finite()) else {
            return true;
        };
        if ts <= now_epoch_secs {
            return true;
        }
    }
    let iso = &value["resets_at"];
    if !iso.is_null() {
        let Some(ts) = iso
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
            .map(|dt| dt.timestamp() as f64)
        else {
            return true;
        };
        if ts <= now_epoch_secs {
            return true;
        }
    }
    false
}

fn invalid_usage(value: &Value, now_epoch_secs: f64) -> bool {
    flag_not_false(&value["reset_invalid"])
        || flag_not_false(&value["reset_passed"])
        || reset_expired_or_invalid(value, now_epoch_secs)
        || match &value["limit_reached"] {
            Value::Null | Value::Bool(false) => false,
            Value::String(s) => !s.trim().is_empty() && !s.trim().eq_ignore_ascii_case("none"),
            _ => true,
        }
}

fn meter_within_caps(meter: &Value, hard_cap: f64, five_h_cap: f64, now_epoch_secs: f64) -> bool {
    if invalid_usage(meter, now_epoch_secs) {
        return false;
    }
    let mut observed = false;
    for key in ["five_hour", "weekly", "seven_day", "primary", "secondary"] {
        let window = &meter[key];
        if window.is_null() {
            continue;
        }
        if !window.is_object() || invalid_usage(window, now_epoch_secs) {
            return false;
        }
        let cap = match key {
            "five_hour" => five_h_cap,
            "primary" | "secondary" if window["window_min"].as_f64() == Some(300.0) => five_h_cap,
            _ => hard_cap,
        };
        let percent = 0.0..=100.0;
        if !window["pct"].as_f64().is_some_and(|used| {
            percent.contains(&used) && percent.contains(&cap) && used < cap.min(HARD_CAP_PCT)
        }) {
            return false;
        }
        observed = true;
    }
    observed
}

/// Saved and metered modes come from hand-edited files and other processes, so case and
/// surrounding space are not significant.
pub(crate) fn is_step_down_mode(mode: &str) -> bool {
    matches!(mode.trim().to_ascii_lowercase().as_str(), "slow" | "step_down")
}

#[cfg(test)]
pub(super) fn pacing_gate(status: &Value, modes: &Value, provider: &str) -> ProviderGateDecision {
    pacing_gate_with_toggles(status, modes, None, provider)
}

pub(crate) fn pacing_gate_with_toggles(
    status: &Value,
    modes: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> ProviderGateDecision {
    use crate::web_host_routes::provider_name_aliases;
    let now = chrono::Utc::now();
    // On a partial poll, a saved mode alone cannot establish live capacity.
    if !status["error"].is_null() {
        use crate::dispatch_eval::{MeterReading, ProviderKind, meter_observation_s, read_cloud_meter};
        let aliases = provider_name_aliases(provider);
        let Some(kind) = ProviderKind::ALL.into_iter().find(|p| aliases.contains(&p.as_str())) else {
            return ProviderGateDecision::Hold;
        };
        if meter_observation_s(status, kind, now.timestamp_millis() as f64 / 1000.0).is_none()
            || !matches!(read_cloud_meter(status, kind, now), MeterReading::Known { limit_reached: false, .. })
        {
            return ProviderGateDecision::Hold;
        }
    }
    let never_hold = crate::web_host_routes::never_hold(modes, toggles, provider);
    if crate::web_host_routes::held_with_modes(status, &Value::Null, toggles, provider, modes)
    {
        return ProviderGateDecision::Hold;
    }
    if step_down::holds(status, toggles, provider, now) {
        return ProviderGateDecision::Hold;
    }
    let mut names = std::iter::once(provider).chain(
        provider_name_aliases(provider)
            .iter()
            .copied()
            .filter(|&k| k != provider),
    );
    let Some((five_h_cap, hard_cap)) = crate::dispatch_eval::usage::pacing_caps(toggles, provider) else {
        return ProviderGateDecision::Hold;
    };

    let now_epoch_secs = now.timestamp() as f64;
    let mut live = false;
    let mut step_down = false;
    for name in names.clone() {
        let meter = &status["meters"][name];
        if !meter.is_null() {
            if !meter.is_object()
                || meter["ok"] != true
                || flag_not_false(&meter["stale"])
                || !meter_within_caps(meter, hard_cap, five_h_cap, now_epoch_secs)
            {
                return ProviderGateDecision::Hold;
            }
            live = true;
        }
        let mode = &status["provider_pacing_modes"][name];
        step_down |= [
            mode,
            &meter["pacing_mode"],
            &modes["provider_pacing_modes"][name],
        ]
        .iter()
        .any(|m| m.as_str().is_some_and(is_step_down_mode));
    }
    if step_down && !never_hold {
        return ProviderGateDecision::StepDown;
    }
    if live {
        return ProviderGateDecision::Allow;
    }
    // Only a live mode can supply evidence in the absence of all alias meters.
    if names.any(|name| {
        matches!(
            status["provider_pacing_modes"][name].as_str(),
            Some("normal" | "burn" | "catch_up")
        )
    }) {
        ProviderGateDecision::Allow
    } else {
        ProviderGateDecision::Hold
    }
}

pub(super) fn candidate_capacity(
    t: &ToggleState,
    policy: &SlotRefillPolicy,
    snapshot: &SlotSnapshot,
    provider: &str,
) -> usize {
    let cap = crate::engine_limits_gate::refill_capacity(
        t,
        policy,
        snapshot.burn_mode_providers.contains(provider),
        snapshot.current_ram_pct,
        snapshot.current_cpu_pct,
    );
    if snapshot.serial_providers.contains(provider) { cap.min(1) } else { cap }
}

#[cfg(test)]
mod catch_up_burn_tests {
    use super::*;

    #[test]
    fn quant_risk_refill_respects_both_caps_and_unknown_usage() {
        let within = |pct: Value| {
            let meter = serde_json::json!({"weekly":{"pct":pct}});
            meter_within_caps(&meter, 100.0, 100.0, 1_000_000.0)
        };
        assert!(within(Value::from(94.9)));
        for pct in [95.0, 100.1, -0.1] {
            assert!(!within(Value::from(pct)), "{pct}");
        }
        assert!(!within(Value::Null));
        let low = serde_json::json!({"weekly":{"pct":1.0}});
        for cap in [f64::NAN, -1.0, 100.1] {
            assert!(!meter_within_caps(&low, cap, 85.0, 1_000_000.0), "{cap}");
        }
        let short = serde_json::json!({"five_hour":{"pct":75.0}});
        assert!(!meter_within_caps(&short, 85.0, 75.0, 1_000_000.0));
    }

    #[test]
    fn pacing_gate_honors_explicit_cap_and_defaults_to_worker_cap() {
        use ProviderGateDecision::{Allow, Hold};
        let gate = |cap: Option<f64>, used: f64, window: &str| {
            let mut t = ToggleState::default();
            t.provider_pacing.entry("codex".into()).or_default().hard_cap_pct = cap;
            let mut meter = serde_json::json!({
                "ok": true, "stale": false,
                "five_hour": {"pct": 10.0}, "weekly": {"pct": 10.0},
            });
            meter[window]["pct"] = used.into();
            let status = serde_json::json!({"meters": {"codex": meter.clone(), "claude": meter}});
            ["codex", "claude"]
                .map(|p| pacing_gate_with_toggles(&status, &Value::Null, Some(&t), p))
        };
        for window in ["five_hour", "weekly"] {
            // Claude has no saved cap, so the cap saved for Codex never moves it.
            assert_eq!(gate(Some(95.0), 84.9, window), [Allow, Allow], "{window}");
            assert_eq!(gate(Some(95.0), 88.0, window), [Allow, Hold], "{window}");
            assert_eq!(gate(Some(95.0), 95.0, window), [Hold, Hold], "{window}");
            assert_eq!(gate(None, 84.9, window), [Allow, Allow], "{window}");
            assert_eq!(gate(None, 85.0, window), [Hold, Hold], "{window}");
            assert_eq!(gate(Some(f64::NAN), 10.0, window), [Hold, Allow], "{window}");
        }
    }

    #[test]
    fn refill_plan_and_locked_admission_follow_the_same_latch() {
        let now = chrono::Utc::now();
        let t = ToggleState::default();
        for (used, expected) in [(49.0, true), (51.0, false), (49.0, false), (47.0, true)] {
            let s = crate::dispatch_eval::usage::catch_up_burn_tests::snapshot(now, used);
            let streams = ProviderStreams::read(&t, None, &Value::Null, &s, &Value::Null, None, None);
            assert_eq!(streams.parallel.contains("claude"), expected);
            assert_eq!(streams.burn_eligible.contains("claude"), expected);
            assert_eq!(
                provider_burn_until_on_pace_eligible(&s, &s, &Value::Null, Some(&t), "claude", now),
                expected
            );
        }
    }

    #[test]
    fn slot_refill_pacing_step_down_modes_ignore_case_and_space() {
        let gate = |mode: &str, place: &str| {
            let mut meter = serde_json::json!({
                "ok": true, "stale": false,
                "five_hour": {"pct": 10.0}, "weekly": {"pct": 10.0},
            });
            let mut status = serde_json::json!({});
            let mut saved = serde_json::json!({});
            match place {
                "meter" => meter["pacing_mode"] = mode.into(),
                "status" => status["provider_pacing_modes"]["claude"] = mode.into(),
                _ => saved["provider_pacing_modes"]["claude"] = mode.into(),
            }
            status["meters"]["claude"] = meter;
            pacing_gate(&status, &saved, "claude")
        };
        for place in ["meter", "status", "saved"] {
            for mode in ["slow", "Slow", "step_down", "STEP_DOWN", " Step_Down\n"] {
                let got = gate(mode, place);
                assert!(matches!(got, ProviderGateDecision::StepDown), "{place} {mode:?}");
            }
            for mode in ["normal", "slower", "step down", ""] {
                let got = gate(mode, place);
                assert!(matches!(got, ProviderGateDecision::Allow), "{place} {mode:?}");
            }
        }
    }
}
