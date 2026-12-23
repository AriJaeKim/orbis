//! Quota gates and stream modes for each provider.
use super::*;
use crate::slot_refill_concurrency::burn_raises_quota_cap;
use std::collections::BTreeSet;

pub(super) struct ProviderStreams {
    pub gates: BTreeMap<String, ProviderGateDecision>,
    pub parallel: BTreeSet<String>,
    pub serial: BTreeSet<String>,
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
        Self { gates, parallel, serial }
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
        if !window["pct"]
            .as_f64()
            .is_some_and(|pct| (0.0..cap).contains(&pct))
        {
            return false;
        }
        observed = true;
    }
    observed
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
    let never_hold = crate::web_host_routes::never_hold(modes, toggles, provider);
    if crate::web_host_routes::held_with_modes(status, &Value::Null, toggles, provider, modes)
    {
        return ProviderGateDecision::Hold;
    }
    const DEFAULT_HARD_CAP_PCT: f64 = 85.0;
    let mut names = std::iter::once(provider).chain(
        provider_name_aliases(provider)
            .iter()
            .copied()
            .filter(|&k| k != provider),
    );
    let mut configured_cap: Option<f64> = None;
    let mut reserve: f64 = 0.0;
    if let Some(t) = toggles {
        for pacing in names.clone().filter_map(|k| t.provider_pacing.get(k)) {
            if pacing.validate().is_err() {
                return ProviderGateDecision::Hold;
            }
            if let Some(cap) = pacing.hard_cap_pct {
                configured_cap = Some(configured_cap.map_or(cap, |old| old.min(cap)));
            }
            reserve = reserve.max(pacing.reserve_5h_pct.unwrap_or_default());
        }
    }
    let burn = burn_raises_quota_cap(modes, toggles, provider);
    let hard_cap = configured_cap.unwrap_or(DEFAULT_HARD_CAP_PCT).min(if burn {
        100.0
    } else {
        DEFAULT_HARD_CAP_PCT
    });
    let five_h_cap = (100.0 - reserve).min(hard_cap);

    let now_epoch_secs = chrono::Utc::now().timestamp() as f64;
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
        .any(|m| matches!(m.as_str(), Some("slow" | "step_down")));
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
