//! Scheduler configuration and resource limits.

use super::*;
use std::{io, sync::Arc, time::Duration};

/// Host RAM usage in percent; `None` means unreadable, which never blocks a run.
pub type RamProbe = Arc<dyn Fn() -> Option<f64> + Send + Sync>;

/// Resource guards for cadence-due dispatch (`daemon_schedules` in config.json:
/// `max_dispatches_per_tick`, `max_ram_percent`). Manual runs are never capped or
/// RAM-deferred; they only use up the tick's dispatch budget first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScheduleResourceLimits {
    /// Cadence-class dispatches (due schedules, built-in loops, retries) per tick.
    /// `None` is unlimited. Runs over the cap stay due for the next tick.
    pub max_dispatches_per_tick: Option<usize>,
    /// Defer cadence-class dispatch while host RAM is above this percentage.
    pub max_ram_percent: f64,
    /// Wait before the one automatic retry of a transient CLI failure.
    pub transient_retry_backoff_ms: i64,
}

impl Default for ScheduleResourceLimits {
    fn default() -> Self {
        Self {
            max_dispatches_per_tick: None,
            max_ram_percent: DEFAULT_MAX_RAM_PERCENT,
            transient_retry_backoff_ms: TRANSIENT_RETRY_BACKOFF_MS,
        }
    }
}

impl ScheduleResourceLimits {
    /// What the daemon runs with when `daemon_schedules` omits the knobs: one
    /// cadence dispatch per tick, so a top-of-the-hour burst or a wake from sleep
    /// never stampedes parallel threads and builds.
    pub fn daemon_default() -> Self {
        Self {
            max_dispatches_per_tick: Some(DEFAULT_MAX_DISPATCHES_PER_TICK),
            ..Self::default()
        }
    }

    /// Read `daemon_schedules.max_dispatches_per_tick` and `.max_ram_percent`.
    /// Out-of-range numbers are clamped (`1..=4` and `10..=100`); missing or
    /// non-numeric values keep the daemon defaults.
    pub fn from_config(config: &serde_json::Value) -> Self {
        let section = &config[SCHEDULES_CONFIG_KEY];
        let mut limits = Self::daemon_default();
        if let Some(n) = section["max_dispatches_per_tick"]
            .as_f64()
            .filter(|n| n.is_finite())
        {
            let clamped = n.round().clamp(
                MIN_MAX_DISPATCHES_PER_TICK as f64,
                MAX_MAX_DISPATCHES_PER_TICK as f64,
            );
            limits.max_dispatches_per_tick = Some(clamped as usize);
        }
        if let Some(pct) = section["max_ram_percent"]
            .as_f64()
            .filter(|n| n.is_finite())
        {
            limits.max_ram_percent = pct.clamp(MIN_MAX_RAM_PERCENT, MAX_MAX_RAM_PERCENT);
        }
        limits
    }
}

/// Opt-in switch for stored schedules (`daemon_schedules` in config.json):
/// `{"enabled": true, "tick_interval_secs": 15}`. Off by default; only the JSON
/// value `true` turns it on. Needs the loopback HTTP API (`daemon_http`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScheduleConfig {
    pub enabled: bool,
    /// How often the scheduler thread looks for due schedules.
    pub tick_interval: Duration,
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            tick_interval: Duration::from_secs(DEFAULT_SCHEDULE_TICK_SECS),
        }
    }
}

impl ScheduleConfig {
    /// Read the switch from a parsed config.json. Enabled with a tick interval that is
    /// not a whole number of seconds within the allowed range fails closed with an
    /// error instead of guessing.
    pub fn from_config(config: &serde_json::Value) -> io::Result<Self> {
        let section = &config[SCHEDULES_CONFIG_KEY];
        if section["enabled"] != serde_json::Value::Bool(true) {
            return Ok(Self::default());
        }
        let secs = match &section["tick_interval_secs"] {
            serde_json::Value::Null => DEFAULT_SCHEDULE_TICK_SECS,
            v => v
                .as_u64()
                .filter(|n| (MIN_SCHEDULE_TICK_SECS..=MAX_SCHEDULE_TICK_SECS).contains(n))
                .ok_or_else(|| {
                    crate::storage::invalid(format!(
                        "{SCHEDULES_CONFIG_KEY}.tick_interval_secs must be an integer in \
                         {MIN_SCHEDULE_TICK_SECS}..={MAX_SCHEDULE_TICK_SECS}"
                    ))
                })?,
        };
        Ok(Self {
            enabled: true,
            tick_interval: Duration::from_secs(secs),
        })
    }
}
