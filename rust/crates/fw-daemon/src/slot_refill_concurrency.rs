//! One answer to "how many streams may this provider run", shared by the published plan,
//! locked refill admission and the delegate guard.

#![forbid(unsafe_code)]

use crate::toggles::ToggleState;
use crate::web_host_routes::{never_hold, pacing_modes_in_effect, provider_name_aliases};
use chrono::{DateTime, Utc};
use fw_contract::settings::{PacingConcurrency, ProviderPacingMode};
use fw_core::pacing_concurrency::{AutoPaceInput, StreamConcurrency, auto_concurrency};
use fw_core::resource_scaling::{
    CPU_STEP_DOWN_MARGIN_PCT, RAM_STEP_DOWN_MARGIN_PCT, in_step_down_band,
};
use fw_core::slot_refill::SlotRefillPolicy;
use serde_json::Value;

fn is_burn(value: &Value) -> bool {
    value.as_str().and_then(ProviderPacingMode::parse) == Some(ProviderPacingMode::Burn)
}

fn burn_toggle(toggles: Option<&ToggleState>, provider: &str) -> bool {
    toggles
        .and_then(|t| t.providers.get(provider))
        .is_some_and(|p| p.burn_mode)
}

/// Raises the 85% hard cap, so only the exact provider key counts. An alias cannot opt us in.
pub(crate) fn burn_raises_quota_cap(
    modes: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> bool {
    is_burn(&modes["provider_pacing_modes"][provider]) || burn_toggle(toggles, provider)
}

/// Asks for parallel streams. Any alias counts because this never raises a quota cap.
/// Meters are not read: only an operator can turn burn on.
pub(crate) fn burn_requests_parallel(
    modes: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
) -> bool {
    std::iter::once(provider)
        .chain(provider_name_aliases(provider).iter().copied())
        .any(|key| burn_raises_quota_cap(modes, toggles, key))
}

/// Provider-level `provider_pacing.burn_deadline_at` only (excludes `burn_goals`).
/// A deadline belongs to one weekly window. Keep an elapsed deadline
/// binding until the meter proves that the next window has started.
pub(crate) fn provider_pacing_burn_deadline(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    use crate::dispatch_eval::{MeterReading, ProviderKind, read_cloud_meter};
    let aliases = provider_name_aliases(provider);
    let settings = &toggles?.provider_pacing;
    let deadlines = aliases
        .iter()
        .filter_map(|&key| settings.get(key)?.burn_deadline_at);
    let first = deadlines.clone().min()?;
    if first > now {
        return Some(first);
    }
    let kind = ProviderKind::ALL
        .into_iter()
        .find(|k| k.has_weekly_quota() && aliases.contains(&k.as_str()))?;
    let MeterReading::Known {
        weekly: Some(weekly),
        ..
    } = read_cloud_meter(status, kind, now)
    else {
        return Some(first);
    };
    let Some(left) = weekly.reset_in_s else {
        return Some(first);
    };
    let elapsed = fw_core::maximize_usage::WEEKLY_WINDOW_MINUTES * 60.0 - left;
    deadlines
        .filter(|at| *at > now || (now - *at).num_milliseconds() as f64 / 1000.0 < elapsed)
        .min()
}

/// A deadline belongs to one weekly window. Keep an elapsed deadline
/// binding until the meter proves that the next window has started.
pub(crate) fn burn_deadline(
    status: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let goal_deadline = crate::dispatch_eval::burn_goals::active_goal_deadline(
        toggles,
        status,
        providers,
        provider,
        now,
    );
    let pacing_deadline = provider_pacing_burn_deadline(status, toggles, provider, now);
    match (pacing_deadline, goal_deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// Whether RAM or CPU is inside the step-down band below its gate. An unknown reading is not.
pub(crate) fn host_constrained(
    policy: &SlotRefillPolicy,
    ram_pct: Option<f64>,
    cpu_pct: Option<f64>,
) -> bool {
    in_step_down_band(ram_pct, policy.max_ram_pct, RAM_STEP_DOWN_MARGIN_PCT)
        || in_step_down_band(
            cpu_pct,
            policy.effective_max_cpu_pct(),
            CPU_STEP_DOWN_MARGIN_PCT,
        )
}

/// `modes` is the status after the saved pacing modes are applied. When aliases disagree the
/// slower mode wins, and auto applies only if every alias skips meter pacing.
pub(crate) fn stream_concurrency(
    status: &Value,
    modes: &Value,
    providers: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    host_constrained: bool,
    now: DateTime<Utc>,
) -> StreamConcurrency {
    let catch_up = crate::dispatch_eval::usage::catch_up_burn_active(
        status, modes, providers, toggles, provider, now,
    );
    let goal_active = crate::dispatch_eval::burn_goals::has_active_burn_goal_opt(
        toggles, status, providers, provider, None, now,
    );
    // An operator's burn deadline outranks the saved modes. Catch Up is only a mode.
    if !host_constrained
        && burn_deadline(status, providers, toggles, provider, now).is_some_and(|at| at > now)
    {
        return StreamConcurrency::Parallel;
    }
    let in_effect = pacing_modes_in_effect(modes, toggles, provider);
    let any = |wanted| in_effect.iter().any(|mode| mode.concurrency() == wanted);
    if any(PacingConcurrency::Serial) {
        return StreamConcurrency::Serial;
    }
    if (catch_up || goal_active) && !host_constrained {
        return StreamConcurrency::Parallel;
    }
    let burn = burn_requests_parallel(modes, toggles, provider);
    if any(PacingConcurrency::Auto) && never_hold(modes, toggles, provider) {
        let pace =
            crate::dispatch_eval::usage::provider_pace(status, providers, toggles, provider, now);
        return auto_concurrency(AutoPaceInput {
            host_constrained,
            burn: burn || pace.reset_burn == Some(true),
            posture: pace.weekly_posture,
        });
    }
    if burn {
        StreamConcurrency::Parallel
    } else {
        StreamConcurrency::Normal
    }
}

pub(crate) fn account_identity(meter: &Value) -> Value {
    serde_json::json!([
        meter["account_id"], meter["account"], meter["plan_type"], meter["limit_id"]
    ])
}

/// Per-provider AIMD for automatic refill. A live rate-limit refusal cuts
/// actual concurrency in half. Probe one stream higher only after a distinct
/// healthy sample at the reduced ceiling. Idle ticks never earn credit.
#[derive(Default)]
pub(crate) struct AdaptiveCeiling {
    account: Value,
    last: Option<f64>,
    limit: Option<usize>,
}

impl AdaptiveCeiling {
    pub(crate) fn observe(
        &mut self,
        status: &Value,
        kind: crate::dispatch_eval::ProviderKind,
        active: Option<usize>,
        now: DateTime<Utc>,
    ) -> Option<usize> {
        use crate::dispatch_eval::{self as eval, MeterReading};
        if eval::is_demo_object(status) {
            return self.limit;
        }
        let Some(meter) = eval::cloud_meter(status, kind) else { return self.limit };
        let Some(at) = eval::meter_observation_s(status, kind, now.timestamp_millis() as f64 / 1000.)
            else { return self.limit };
        let reading = eval::read_cloud_meter(status, kind, now);
        let limit_reached = match &reading {
            MeterReading::Known { limit_reached, .. } => *limit_reached,
            MeterReading::Unusable(_) if eval::fresh_limit_reached(status, kind, now) => true,
            MeterReading::Unusable(_) => return self.limit,
        };
        let account = account_identity(meter);
        if self.account != account {
            self.account = account;
            self.last = None;
            self.limit = None;
        }
        if self.last.is_some_and(|last| at <= last) {
            return self.limit;
        }
        self.last = Some(at);
        if limit_reached {
            // Unknown occupancy permits only a single recovery probe.
            let used = active.unwrap_or(1).min(self.limit.unwrap_or(usize::MAX));
            self.limit = Some((used / 2).max(1));
        } else if let (Some(used), Some(limit)) = (active, self.limit)
            && used >= limit
            && eval::check_cloud_quota(&Value::Null, kind, &reading, Some(status)).is_ok()
        {
            self.limit = Some(limit.saturating_add(1));
        }
        self.limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch_eval::ProviderKind;
    use serde_json::json;

    #[test]
    fn refusal_halves_once_and_only_saturated_fresh_success_recovers() {
        let now = Utc::now();
        let mut ceiling = AdaptiveCeiling::default();
        let mut poll = |age: i64, active, refused: bool, stale: bool, account: &str| {
            let meter = json!({"ok":true, "as_of":now.timestamp() - age, "account_id":account,
                "stale":stale, "limit_reached":refused, "five_hour":{"pct":10.}, "weekly":{"pct":20.}});
            ceiling.observe(&json!({"meters":{"codex":meter}}), ProviderKind::Codex, active, now)
        };
        assert_eq!(poll(10, Some(8), true, true, "a"), None);
        assert_eq!(poll(9, Some(8), true, false, "a"), Some(4));
        assert_eq!(poll(9, Some(4), true, false, "a"), Some(4));
        assert_eq!(poll(8, Some(4), true, false, "a"), Some(2));
        assert_eq!(poll(7, Some(1), false, false, "a"), Some(2));
        assert_eq!(poll(6, None, false, false, "a"), Some(2));
        assert_eq!(poll(5, Some(2), false, false, "a"), Some(3));
        assert_eq!(poll(4, Some(3), false, false, "b"), None);
    }

    #[test]
    fn refusal_with_missing_windows_halves_while_recovery_requires_complete_telemetry() {
        let now = Utc::now();
        let mut ceiling = AdaptiveCeiling::default();
        let observe = |ceiling: &mut AdaptiveCeiling, meter: Value, active| {
            ceiling.observe(&json!({"meters":{"codex":meter}}), ProviderKind::Codex, active, now)
        };
        // Fresh refusal with missing weekly still halves actual concurrency.
        let missing_weekly = json!({"ok":true, "stale":false, "as_of":now.timestamp() - 10,
            "account_id":"a", "limit_reached":"rate_limit_reached", "five_hour":{"pct":10.}});
        assert_eq!(observe(&mut ceiling, missing_weekly.clone(), Some(8)), Some(4));
        assert_eq!(observe(&mut ceiling, missing_weekly, Some(4)), Some(4));
        // Fresh refusal with both windows absent still halves.
        let no_windows = json!({"ok":true, "stale":false, "as_of":now.timestamp() - 9,
            "account_id":"a", "limit_reached":true});
        assert_eq!(observe(&mut ceiling, no_windows, Some(4)), Some(2));
        // Stale refusal with missing windows is ignored.
        let stale_refusal = json!({"ok":true, "stale":true, "as_of":now.timestamp() - 8,
            "account_id":"a", "limit_reached":true});
        assert_eq!(observe(&mut ceiling, stale_refusal, Some(2)), Some(2));
        // Healthy sample missing a companion window cannot recover the ceiling.
        let incomplete_healthy = json!({"ok":true, "stale":false, "as_of":now.timestamp() - 7,
            "account_id":"a", "limit_reached":false, "five_hour":{"pct":10.}});
        assert_eq!(observe(&mut ceiling, incomplete_healthy, Some(2)), Some(2));
        // Complete healthy telemetry at saturation recovers by one slot.
        let complete_healthy = json!({"ok":true, "stale":false, "as_of":now.timestamp() - 6,
            "account_id":"a", "limit_reached":false, "five_hour":{"pct":10.}, "weekly":{"pct":20.}});
        assert_eq!(observe(&mut ceiling, complete_healthy, Some(2)), Some(3));
    }

    #[test]
    fn recovery_advances_when_usage_exceeds_lowered_ceiling() {
        let now = Utc::now();
        let mut ceiling = AdaptiveCeiling::default();
        let mut poll = |age: i64, active, refused: bool| {
            let meter = json!({"ok":true, "as_of":now.timestamp() - age, "account_id":"a",
                "stale":false, "limit_reached":refused, "five_hour":{"pct":10.}, "weekly":{"pct":20.}});
            ceiling.observe(&json!({"meters":{"codex":meter}}), ProviderKind::Codex, active, now)
        };
        assert_eq!(poll(10, Some(4), true), Some(2));
        // Direct orchestrator work holding usage above the ceiling still earns recovery.
        assert_eq!(poll(9, Some(5), false), Some(3));
        assert_eq!(poll(8, Some(3), false), Some(4));
        assert_eq!(poll(7, Some(2), false), Some(4));
    }

    #[test]
    fn account_switch_resets_ceiling_even_with_older_cached_timestamp() {
        let now = Utc::now();
        let mut ceiling = AdaptiveCeiling::default();
        let mut poll = |age: i64, active, refused: bool, account: &str| {
            let meter = json!({"ok":true, "as_of":now.timestamp() - age, "account_id":account,
                "stale":false, "limit_reached":refused, "five_hour":{"pct":10.}, "weekly":{"pct":20.}});
            ceiling.observe(&json!({"meters":{"codex":meter}}), ProviderKind::Codex, active, now)
        };
        assert_eq!(poll(5, Some(4), true, "a"), Some(2));
        // New account's cached timestamp predates old account's last observation.
        assert_eq!(poll(10, Some(1), false, "b"), None);
        // Switching again to a refused account with an even older timestamp applies its refusal.
        assert_eq!(poll(15, Some(6), true, "c"), Some(3));
    }
}
