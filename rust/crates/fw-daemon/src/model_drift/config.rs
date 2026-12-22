//! Named tuning constants and the user-editable drift configuration.
//!
//! Every threshold the engine uses lives here as a named constant so nothing in
//! the detector, state machine or canary gate is a magic number.

use super::DriftError;
use serde::{Deserialize, Serialize};

// ---- Layer 1: passive EWMA telemetry ----------------------------------------

/// Smoothing factor of the fast ("live") EWMA for every passive metric.
pub const EWMA_FAST_ALPHA: f64 = 0.30;
/// Smoothing factor of the slow rolling baseline the live value is compared to.
pub const EWMA_BASELINE_ALPHA: f64 = 0.05;
/// Idle half-life: after this long without samples, a new sample weighs half
/// of the remaining history, so stale baselines adapt quickly.
pub const EWMA_DECAY_HALF_LIFE_SECS: f64 = 6.0 * 3600.0;
/// Samples needed before a `(provider, model, task_kind)` leaves `Unknown`.
pub const MIN_SAMPLES_FOR_STATE: u32 = 8;
/// Samples a single metric needs before it may raise a drift reason.
pub const MIN_SAMPLES_PER_METRIC: u32 = 4;
/// Largest accepted time-to-first-token sample (10 minutes).
pub const MAX_TTFT_MS: f64 = 600_000.0;
/// Largest accepted throughput sample.
pub const MAX_TOKENS_PER_SEC: f64 = 100_000.0;

// ---- Drift detection ---------------------------------------------------------

/// Live / baseline TTFT ratio counted as a latency spike (">2x").
pub const LATENCY_SPIKE_RATIO: f64 = 2.0;
/// Live / baseline throughput ratio counted as a throughput collapse.
pub const THROUGHPUT_DROP_RATIO: f64 = 0.5;
/// Baseline minus live quality rate counted as a quality drop.
pub const QUALITY_DROP_DELTA: f64 = 0.25;
/// Live minus baseline user retry rate counted as a retry surge.
pub const RETRY_SURGE_DELTA: f64 = 0.25;
/// Tool-call parse error rate counted as drift.
pub const TOOL_PARSE_ERROR_RATE_LIMIT: f64 = 0.20;
/// 429/5xx rate reported as a `server_errors` drift reason.
pub const SERVER_ERROR_RATE_LIMIT: f64 = 0.20;
/// Truncated / empty response rate counted as drift.
pub const TRUNCATION_RATE_LIMIT: f64 = 0.20;

/// Health penalty for a latency spike or throughput collapse.
pub const PENALTY_LATENCY: f64 = 0.40;
/// Health penalty for a tool parse error surge.
pub const PENALTY_TOOL_PARSE: f64 = 0.30;
/// Health penalty for a truncation surge.
pub const PENALTY_TRUNCATION: f64 = 0.25;
/// Health penalty for a quality drop or retry surge.
pub const PENALTY_QUALITY: f64 = 0.30;
/// Health penalty weight applied to the raw 429/5xx rate.
pub const PENALTY_SERVER_ERROR_WEIGHT: f64 = 1.0;

// ---- Layer 2: micro-canaries ---------------------------------------------------

/// Hard ceiling on tokens a single micro-canary may spend.
pub const MAX_CANARY_TOKENS: u32 = 160;
/// Floor on the cooldown between two canaries for the same model (30 min).
pub const MIN_CANARY_COOLDOWN_SECS: u64 = 1800;
/// Ceiling on canaries for one model in one UTC day.
pub const MAX_CANARIES_PER_DAY_PER_MODEL: u32 = 12;
/// Largest cooldown a user may configure (7 days).
pub const MAX_CANARY_COOLDOWN_SECS: u64 = 7 * 24 * 3600;
/// Milliseconds in a UTC day, the per-day canary budget bucket.
pub const MS_PER_DAY: i64 = 24 * 3600 * 1000;

// ---- Layer 3: hysteresis -------------------------------------------------------

/// Health below which `Optimal`/`Recovering` enters `Degraded`.
pub const DEFAULT_DEGRADED_ENTER_HEALTH: f64 = 0.65;
/// Health at or above which `Degraded` may exit toward `Recovering`.
pub const DEFAULT_DEGRADED_EXIT_HEALTH: f64 = 0.80;
/// 429/5xx rate at or above which a model enters `Throttled`.
pub const DEFAULT_THROTTLED_ENTER_ERROR_RATE: f64 = 0.30;
/// 429/5xx rate at or below which `Throttled` may exit toward `Recovering`.
pub const DEFAULT_THROTTLED_EXIT_ERROR_RATE: f64 = 0.10;
/// Healthy samples in a row `Recovering` needs before it is `Optimal` again.
pub const DEFAULT_RECOVERY_CONFIRM_SAMPLES: u32 = 5;
/// Minimum time in a state before an improving transition (anti-flap dwell).
pub const DEFAULT_MIN_STATE_DWELL_SECS: u64 = 300;
/// Smallest gap required between an enter and its exit threshold.
pub const MIN_HYSTERESIS_GAP: f64 = 0.05;
/// Rounding slack for the gap check: 0.70 - 0.65 is slightly below 0.05 in binary floats.
const HYSTERESIS_GAP_TOLERANCE: f64 = 1e-9;

fn gap_is_wide_enough(low: f64, high: f64) -> bool {
    high - low >= MIN_HYSTERESIS_GAP - HYSTERESIS_GAP_TOLERANCE
}
/// Largest dwell a user may configure (1 day).
pub const MAX_STATE_DWELL_SECS: u64 = 24 * 3600;
/// Largest recovery confirmation run a user may configure.
pub const MAX_RECOVERY_CONFIRM_SAMPLES: u32 = 100;

// ---- Layer 4: persistence ------------------------------------------------------

/// Upper bound on `PATCH /v1/models/drift/config` bodies.
pub const MAX_CONFIG_BODY_BYTES: usize = 2 * 1024;
/// Upper bound on `POST /v1/models/drift/outcome` bodies.
pub const MAX_OUTCOME_BODY_BYTES: usize = 2 * 1024;

/// User-editable drift configuration, persisted with the state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriftConfig {
    /// Master switch: passive telemetry and advisory scoring. Off by default.
    pub enabled: bool,
    /// Separate switch for token-spending micro-canaries. Off by default.
    pub canaries_enabled: bool,
    pub canary_cooldown_secs: u64,
    pub max_canaries_per_day: u32,
    pub degraded_enter_health: f64,
    pub degraded_exit_health: f64,
    pub throttled_enter_error_rate: f64,
    pub throttled_exit_error_rate: f64,
    pub recovery_confirm_samples: u32,
    pub min_state_dwell_secs: u64,
}

impl Default for DriftConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            canaries_enabled: false,
            canary_cooldown_secs: MIN_CANARY_COOLDOWN_SECS,
            max_canaries_per_day: MAX_CANARIES_PER_DAY_PER_MODEL,
            degraded_enter_health: DEFAULT_DEGRADED_ENTER_HEALTH,
            degraded_exit_health: DEFAULT_DEGRADED_EXIT_HEALTH,
            throttled_enter_error_rate: DEFAULT_THROTTLED_ENTER_ERROR_RATE,
            throttled_exit_error_rate: DEFAULT_THROTTLED_EXIT_ERROR_RATE,
            recovery_confirm_samples: DEFAULT_RECOVERY_CONFIRM_SAMPLES,
            min_state_dwell_secs: DEFAULT_MIN_STATE_DWELL_SECS,
        }
    }
}

/// Partial update accepted by `PATCH /v1/models/drift/config`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DriftConfigPatch {
    pub enabled: Option<bool>,
    pub canaries_enabled: Option<bool>,
    pub canary_cooldown_secs: Option<u64>,
    pub max_canaries_per_day: Option<u32>,
    pub degraded_enter_health: Option<f64>,
    pub degraded_exit_health: Option<f64>,
    pub throttled_enter_error_rate: Option<f64>,
    pub throttled_exit_error_rate: Option<f64>,
    pub recovery_confirm_samples: Option<u32>,
    pub min_state_dwell_secs: Option<u64>,
    #[serde(default)]
    pub catalog_drift_webhook_url: Option<String>,
}

impl DriftConfigPatch {
    /// True when the patch modifies at least one base `DriftConfig` field.
    #[must_use]
    pub fn has_base_fields(&self) -> bool {
        self.enabled.is_some()
            || self.canaries_enabled.is_some()
            || self.canary_cooldown_secs.is_some()
            || self.max_canaries_per_day.is_some()
            || self.degraded_enter_health.is_some()
            || self.degraded_exit_health.is_some()
            || self.throttled_enter_error_rate.is_some()
            || self.throttled_exit_error_rate.is_some()
            || self.recovery_confirm_samples.is_some()
            || self.min_state_dwell_secs.is_some()
    }

    /// True when the patch changes nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.has_base_fields() && self.catalog_drift_webhook_url.is_none()
    }

    /// Validate and normalize any `catalog_drift_webhook_url` update in this patch.
    /// Returns `Ok(None)` when untouched, `Ok(Some(None))` when cleared, or
    /// `Ok(Some(Some(url)))` when set to a validated loopback webhook URL.
    pub(crate) fn parsed_webhook_url(&self) -> Result<Option<Option<String>>, DriftError> {
        match self.catalog_drift_webhook_url.as_deref() {
            None => Ok(None),
            Some(raw) if raw.trim().is_empty() => Ok(Some(None)),
            Some(raw) => Ok(Some(Some(super::catalog::validate_webhook_url(raw)?))),
        }
    }
}

impl DriftConfig {
    /// Apply `patch` on a copy and return it only if the result validates.
    pub fn patched(&self, patch: &DriftConfigPatch) -> Result<Self, DriftError> {
        if patch.is_empty() {
            return Err(DriftError::InvalidInput("empty_patch"));
        }
        let mut next = self.clone();
        macro_rules! take {
            ($($f:ident),*) => { $( if let Some(v) = patch.$f { next.$f = v; } )* };
        }
        take!(
            enabled,
            canaries_enabled,
            canary_cooldown_secs,
            max_canaries_per_day,
            degraded_enter_health,
            degraded_exit_health,
            throttled_enter_error_rate,
            throttled_exit_error_rate,
            recovery_confirm_samples,
            min_state_dwell_secs
        );
        next.validate()?;
        Ok(next)
    }

    /// Reject any configuration that would loosen a hard cap or flap.
    pub fn validate(&self) -> Result<(), DriftError> {
        let unit = |v: f64| v.is_finite() && (0.0..=1.0).contains(&v);
        if !(MIN_CANARY_COOLDOWN_SECS..=MAX_CANARY_COOLDOWN_SECS)
            .contains(&self.canary_cooldown_secs)
        {
            return Err(DriftError::InvalidInput("invalid_canary_cooldown_secs"));
        }
        if !(1..=MAX_CANARIES_PER_DAY_PER_MODEL).contains(&self.max_canaries_per_day) {
            return Err(DriftError::InvalidInput("invalid_max_canaries_per_day"));
        }
        if !unit(self.degraded_enter_health) || !unit(self.degraded_exit_health) {
            return Err(DriftError::InvalidInput("invalid_health_threshold"));
        }
        if !gap_is_wide_enough(self.degraded_enter_health, self.degraded_exit_health) {
            return Err(DriftError::InvalidInput("hysteresis_gap_too_small"));
        }
        if !unit(self.throttled_enter_error_rate) || !unit(self.throttled_exit_error_rate) {
            return Err(DriftError::InvalidInput("invalid_error_rate_threshold"));
        }
        if !gap_is_wide_enough(
            self.throttled_exit_error_rate,
            self.throttled_enter_error_rate,
        ) {
            return Err(DriftError::InvalidInput("hysteresis_gap_too_small"));
        }
        if !(1..=MAX_RECOVERY_CONFIRM_SAMPLES).contains(&self.recovery_confirm_samples) {
            return Err(DriftError::InvalidInput("invalid_recovery_confirm_samples"));
        }
        if self.min_state_dwell_secs > MAX_STATE_DWELL_SECS {
            return Err(DriftError::InvalidInput("invalid_min_state_dwell_secs"));
        }
        Ok(())
    }
}
