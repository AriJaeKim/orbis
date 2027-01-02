//! Typed 4-state sensor envelope for dark-cockpit telemetry (`FRESH` / `STALE` / `UNCERTAIN` / `UNKNOWN`).
//!
//! Honesty contract: missing or expired readings produce `SensorState::Unknown` with `value: None`
//! (never `0.0`); malformed readings (`NaN`, `Inf`, out-of-range) and probe errors produce
//! `SensorState::Uncertain` with `value: None`.
#![forbid(unsafe_code)]

use serde::Serialize;
use std::time::Duration;

/// Named freshness TTL for host CPU and RAM utilization readings (seconds).
pub(crate) const CPU_RAM_TTL_SECS: u64 = 15;
/// Named freshness TTL for host primary disk utilization readings (seconds).
pub(crate) const DISK_TTL_SECS: u64 = 60;
/// Named freshness TTL for host GPU utilization readings (seconds).
pub(crate) const GPU_TTL_SECS: u64 = 30;
/// Named freshness TTL for daemon process telemetry readings (seconds).
pub(crate) const PROCESS_TTL_SECS: u64 = 15;
/// Multiplier past `ttl_ms` during which a prior valid reading remains `Stale` before decaying to `Unknown`.
pub(crate) const STALE_WINDOW_MULTIPLIER: u64 = 4;

const MILLIS_PER_SEC: u64 = 1_000;

/// Four-state dark-cockpit validity classification for one telemetry sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum SensorState {
    /// Observed within the sensor's freshness TTL with a validated reading.
    Fresh,
    /// Last valid observation is older than the freshness TTL but still within the stale retention window.
    Stale,
    /// Probe reported an error or produced an invalid/non-finite/out-of-range value.
    Uncertain,
    /// No observation exists or the last observation exceeded the stale retention window.
    Unknown,
}

#[cfg(test)]
impl SensorState {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Fresh => "fresh",
            Self::Stale => "stale",
            Self::Uncertain => "uncertain",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) const fn is_actionable(self) -> bool {
        matches!(self, Self::Fresh)
    }
}

/// Typed wrapper pairing a sensor reading with its validity state, timestamp, age, and TTL.
///
/// Constructors guarantee that `value` is always `None` when `state` is `Unknown` or `Uncertain`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct SensorEnvelope<T> {
    pub(crate) state: SensorState,
    pub(crate) value: Option<T>,
    pub(crate) observed_at_ms: Option<u64>,
    pub(crate) age_ms: Option<u64>,
    pub(crate) ttl_ms: u64,
}

impl<T> SensorEnvelope<T> {
    pub(crate) const fn unknown(ttl_secs: u64) -> Self {
        Self {
            state: SensorState::Unknown,
            value: None,
            observed_at_ms: None,
            age_ms: None,
            ttl_ms: ttl_secs.saturating_mul(MILLIS_PER_SEC),
        }
    }

    pub(crate) const fn uncertain(
        observed_at_ms: Option<u64>,
        age_ms: Option<u64>,
        ttl_secs: u64,
    ) -> Self {
        Self {
            state: SensorState::Uncertain,
            value: None,
            observed_at_ms,
            age_ms,
            ttl_ms: ttl_secs.saturating_mul(MILLIS_PER_SEC),
        }
    }

    /// Classifies an optional sample using an already-measured elapsed age.
    pub(crate) fn from_age(
        value: Option<T>,
        age: Option<Duration>,
        observed_at_ms: Option<u64>,
        ttl_secs: u64,
        probe_error: bool,
        is_valid: impl FnOnce(&T) -> bool,
    ) -> Self {
        let ttl_ms = ttl_secs.saturating_mul(MILLIS_PER_SEC);
        let age_ms = age.map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        if probe_error {
            return Self::uncertain(observed_at_ms, age_ms, ttl_secs);
        }
        let Some(v) = value else {
            return match (observed_at_ms, age_ms) {
                (None, None) => Self::unknown(ttl_secs),
                _ => Self::uncertain(observed_at_ms, age_ms, ttl_secs),
            };
        };
        if !is_valid(&v) {
            return Self::uncertain(observed_at_ms, age_ms, ttl_secs);
        }
        let Some(elapsed_ms) = age_ms else {
            return Self::uncertain(observed_at_ms, None, ttl_secs);
        };
        let stale_limit_ms = ttl_ms.saturating_mul(STALE_WINDOW_MULTIPLIER);
        if elapsed_ms < ttl_ms {
            Self {
                state: SensorState::Fresh,
                value: Some(v),
                observed_at_ms,
                age_ms: Some(elapsed_ms),
                ttl_ms,
            }
        } else if elapsed_ms < stale_limit_ms {
            Self {
                state: SensorState::Stale,
                value: Some(v),
                observed_at_ms,
                age_ms: Some(elapsed_ms),
                ttl_ms,
            }
        } else {
            Self {
                state: SensorState::Unknown,
                value: None,
                observed_at_ms,
                age_ms: Some(elapsed_ms),
                ttl_ms,
            }
        }
    }

    /// Classifies an optional sample using wall-clock timestamps (`saturating_sub` on clock rollback).
    pub(crate) fn from_sample_at_ms(
        value: Option<T>,
        observed_at_ms: Option<u64>,
        now_ms: u64,
        ttl_secs: u64,
        probe_error: bool,
        is_valid: impl FnOnce(&T) -> bool,
    ) -> Self {
        let age = observed_at_ms.map(|ts| Duration::from_millis(now_ms.saturating_sub(ts)));
        Self::from_age(value, age, observed_at_ms, ttl_secs, probe_error, is_valid)
    }
}

/// Classifies a host utilization percentage (`0.0..=100.0`, finite) from a monotonic age.
pub(crate) fn from_pct_age(
    value: Option<f64>,
    age: Option<Duration>,
    observed_at_ms: Option<u64>,
    ttl_secs: u64,
    probe_error: bool,
) -> SensorEnvelope<f64> {
    SensorEnvelope::from_age(value, age, observed_at_ms, ttl_secs, probe_error, |pct| {
        fw_core::resource_scaling::valid_utilization_pct(*pct)
    })
}

/// Snapshot of typed host sensor envelopes and the active `wave_inhibit` alert-suppression flag.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub(crate) struct HostSensorEnvelopes {
    pub(crate) cpu: SensorEnvelope<f64>,
    pub(crate) ram: SensorEnvelope<f64>,
    pub(crate) disk: SensorEnvelope<f64>,
    pub(crate) gpu: SensorEnvelope<f64>,
    pub(crate) wave_inhibit: bool,
}

impl HostSensorEnvelopes {
    pub(crate) const fn unknown() -> Self {
        Self {
            cpu: SensorEnvelope::unknown(CPU_RAM_TTL_SECS),
            ram: SensorEnvelope::unknown(CPU_RAM_TTL_SECS),
            disk: SensorEnvelope::unknown(DISK_TTL_SECS),
            gpu: SensorEnvelope::unknown(GPU_TTL_SECS),
            wave_inhibit: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_ram_ttl_matches_host_sample_max_age() {
        assert_eq!(CPU_RAM_TTL_SECS, crate::host::CPU_SAMPLE_MAX_AGE.as_secs());
        assert_eq!(DISK_TTL_SECS, 60);
        assert_eq!(GPU_TTL_SECS, 30);
        assert_eq!(PROCESS_TTL_SECS, 15);
    }

    #[test]
    fn fresh_transitions_to_stale_then_unknown_without_zero_fabrication() {
        let ttl_ms = CPU_RAM_TTL_SECS * MILLIS_PER_SEC;
        let fresh = from_pct_age(
            Some(42.5),
            Some(Duration::from_millis(ttl_ms - 1)),
            Some(1_000),
            CPU_RAM_TTL_SECS,
            false,
        );
        assert_eq!(fresh.state, SensorState::Fresh);
        assert_eq!(fresh.state.as_str(), "fresh");
        assert!(fresh.state.is_actionable());
        assert_eq!(fresh.value, Some(42.5));
        assert_eq!(fresh.observed_at_ms, Some(1_000));
        assert_eq!(fresh.age_ms, Some(ttl_ms - 1));
        assert_eq!(fresh.ttl_ms, ttl_ms);

        let stale = from_pct_age(
            Some(42.5),
            Some(Duration::from_millis(ttl_ms)),
            Some(1_000),
            CPU_RAM_TTL_SECS,
            false,
        );
        assert_eq!(stale.state, SensorState::Stale);
        assert_eq!(stale.state.as_str(), "stale");
        assert!(!stale.state.is_actionable());
        assert_eq!(stale.value, Some(42.5));
        assert_eq!(stale.age_ms, Some(ttl_ms));

        let stale_edge = from_pct_age(
            Some(42.5),
            Some(Duration::from_millis(ttl_ms * STALE_WINDOW_MULTIPLIER - 1)),
            Some(1_000),
            CPU_RAM_TTL_SECS,
            false,
        );
        assert_eq!(stale_edge.state, SensorState::Stale);
        assert_eq!(stale_edge.value, Some(42.5));

        let expired = from_pct_age(
            Some(42.5),
            Some(Duration::from_millis(ttl_ms * STALE_WINDOW_MULTIPLIER)),
            Some(1_000),
            CPU_RAM_TTL_SECS,
            false,
        );
        assert_eq!(expired.state, SensorState::Unknown);
        assert_eq!(expired.state.as_str(), "unknown");
        assert!(!expired.state.is_actionable());
        assert_eq!(expired.value, None);
        assert_eq!(expired.observed_at_ms, Some(1_000));
        assert_eq!(expired.age_ms, Some(ttl_ms * STALE_WINDOW_MULTIPLIER));
    }

    #[test]
    fn missing_probe_is_unknown_and_never_zero() {
        let missing = from_pct_age(None, None, None, DISK_TTL_SECS, false);
        assert_eq!(missing.state, SensorState::Unknown);
        assert_eq!(missing.value, None);
        assert_eq!(missing.observed_at_ms, None);
        assert_eq!(missing.age_ms, None);
        assert_eq!(missing.ttl_ms, DISK_TTL_SECS * MILLIS_PER_SEC);

        let all_unknown = HostSensorEnvelopes::unknown();
        assert!(!all_unknown.wave_inhibit);
        assert_eq!(all_unknown.cpu.value, None);
        assert_eq!(all_unknown.ram.value, None);
        assert_eq!(all_unknown.disk.value, None);
        assert_eq!(all_unknown.gpu.value, None);
        assert_eq!(all_unknown.disk.ttl_ms, 60_000);
        assert_eq!(all_unknown.gpu.ttl_ms, 30_000);

        // Legitimate 0.0% reading stays Fresh with Some(0.0).
        let idle = from_pct_age(Some(0.0), Some(Duration::ZERO), Some(500), GPU_TTL_SECS, false);
        assert_eq!(idle.state, SensorState::Fresh);
        assert_eq!(idle.value, Some(0.0));
    }

    #[test]
    fn non_finite_out_of_range_and_probe_errors_are_uncertain() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.1, 100.1] {
            let env = from_pct_age(
                Some(bad),
                Some(Duration::from_secs(1)),
                Some(2_000),
                CPU_RAM_TTL_SECS,
                false,
            );
            assert_eq!(env.state, SensorState::Uncertain, "value={bad}");
            assert_eq!(env.value, None);
            assert!(!env.state.is_actionable());
        }

        let probe_err = from_pct_age(
            Some(33.0),
            Some(Duration::from_secs(1)),
            Some(2_000),
            CPU_RAM_TTL_SECS,
            true,
        );
        assert_eq!(probe_err.state, SensorState::Uncertain);
        assert_eq!(probe_err.value, None);
        assert_eq!(probe_err.observed_at_ms, Some(2_000));
        assert_eq!(probe_err.age_ms, Some(1_000));

        let missing_age = from_pct_age(Some(33.0), None, Some(2_000), CPU_RAM_TTL_SECS, false);
        assert_eq!(missing_age.state, SensorState::Uncertain);
        assert_eq!(missing_age.value, None);

        let error_without_value = from_pct_age(None, Some(Duration::ZERO), Some(2_000), CPU_RAM_TTL_SECS, false);
        assert_eq!(error_without_value.state, SensorState::Uncertain);
        assert_eq!(error_without_value.value, None);
    }

    #[test]
    fn sample_at_ms_handles_clock_rollback_and_expiry() {
        let env = SensorEnvelope::from_sample_at_ms(
            Some(12.5),
            Some(5_000),
            1_000,
            PROCESS_TTL_SECS,
            false,
            |pct| fw_core::resource_scaling::valid_utilization_pct(*pct),
        );
        assert_eq!(env.state, SensorState::Fresh);
        assert_eq!(env.age_ms, Some(0));
        assert_eq!(env.value, Some(12.5));
        let json = serde_json::to_value(&env).unwrap();
        assert_eq!(json["state"], "fresh");
        assert_eq!(json["ttl_ms"], 15_000);
    }
}
