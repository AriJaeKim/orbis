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
