//! Deterministic, zero-network "Maximize Usage" subscription optimization engine.
//!
//! Models five real-world subscription metering levers as independently toggleable
//! switches in [`MaximizeUsageConfig`]:
//! 1. `window_kickoff_5h`: detect an idle/reset 5-hour rolling session window and
//!    recommend an early lightweight kickoff so users can unlock up to 3 full
//!    5-hour windows per day instead of 1-2.
//! 2. `weekly_glide_path`: compute exact `gap = used_pct - elapsed_pct` (never
//!    treating `None` or stale/invalid telemetry as `0.0`) and recommend
//!    tier/effort/stream scaling (`catch_up`, `even`, `step_down`, or `hold`).
//! 3. `end_of_window_burn`: detect short remaining time with high unused headroom
//!    in the 5-hour or 7-day window and surface queued low-risk background tasks
//!    (tests, audits, docs, refactors) so paid quota is not wasted.
//! 4. `cache_warmth_batching`: track last repo/prefix activity against the 5-minute
//!    prompt-cache TTL to group same-repo work and keep cache hits near ~10% token
//!    weight.
//! 5. `cross_provider_spillover`: recommend overflow routing to an under-pace
//!    secondary provider or local Bonsai when primary 5-hour usage crosses a
//!    configurable ceiling (default 85%).
//!
//! Pure advisory logic: performs no network calls, no filesystem I/O, and reads no
//! wall clock. Missing, stale, future-dated, expired, or non-finite telemetry always
//! preserves `unknown` semantics instead of defaulting to `0.0`.

use std::collections::BTreeMap;

mod burn;
mod cache_warmth;
mod config;
mod evaluate;
mod glide_path;
mod kickoff;
mod plan;
mod smith_schmitt;
mod snapshot;
mod spillover;
mod validation;

use crate::pacing::round_decimal;
use burn::{FiveHourParsed, evaluate_end_of_window_burn};
use cache_warmth::evaluate_cache_warmth_batching;
pub use config::*;
pub use evaluate::evaluate_maximize_plan;
use glide_path::evaluate_weekly_glide_path;
use kickoff::evaluate_window_kickoff_5h;
pub use plan::*;
pub use smith_schmitt::*;
pub use snapshot::*;
use spillover::evaluate_cross_provider_spillover;
use validation::*;

/// Default maximum telemetry age in seconds (30 minutes).
pub const DEFAULT_MAX_TELEMETRY_AGE_S: f64 = 1_800.0;
/// Length of a 5-hour rolling session window in seconds.
pub const FIVE_HOUR_WINDOW_S: f64 = 5.0 * 3_600.0;
/// Default 5-hour rolling session window length in minutes.
pub const FIVE_HOUR_WINDOW_MINUTES: f64 = 300.0;
/// Default 7-day weekly window length in minutes.
pub const WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;
/// Grace period in seconds for observations slightly before window open or reset skew.
const WINDOW_GRACE_S: f64 = 60.0;
/// Hard reserve percentage matching Fleet Watch's 99% hold/stop ceiling.
const HARD_RESERVE_PCT: f64 = 99.0;

fn default_true() -> bool {
    true
}

fn round_1(x: f64) -> f64 {
    let r = round_decimal(x, 1);
    if r == 0.0 { 0.0 } else { r }
}

fn non_empty_trimmed(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn format_duration_short(seconds: f64) -> String {
    let total_min = (seconds.max(0.0) / 60.0).round() as u64;
    if total_min >= 120 {
        let hours = total_min / 60;
        let mins = total_min % 60;
        if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        }
    } else if total_min >= 1 {
        format!("{total_min}m")
    } else {
        format!("{}s", seconds.max(0.0).round() as u64)
    }
}

#[cfg(test)]
mod tests;
