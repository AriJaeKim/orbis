//! Layer 1: zero-token passive telemetry.
//!
//! Each `(provider, model, task_kind)` keeps exponentially weighted moving
//! averages of signals the daemon already observes for every turn. Nothing
//! here spends an LLM token. A metric that has never been observed stays
//! `None`; it is never reported as zero.

use super::{
    DriftError,
    config::{
        EWMA_BASELINE_ALPHA, EWMA_DECAY_HALF_LIFE_SECS, EWMA_FAST_ALPHA, LATENCY_SPIKE_RATIO,
        MAX_TOKENS_PER_SEC, MAX_TTFT_MS, MIN_SAMPLES_PER_METRIC, PENALTY_LATENCY, PENALTY_QUALITY,
        PENALTY_SERVER_ERROR_WEIGHT, PENALTY_TOOL_PARSE, PENALTY_TRUNCATION, QUALITY_DROP_DELTA,
        RETRY_SURGE_DELTA, SERVER_ERROR_RATE_LIMIT, THROUGHPUT_DROP_RATIO,
        TOOL_PARSE_ERROR_RATE_LIMIT, TRUNCATION_RATE_LIMIT,
    },
};
use serde::{Deserialize, Serialize};

const MS_PER_SEC: f64 = 1000.0;
const HTTP_TOO_MANY_REQUESTS: u16 = 429;
const HTTP_SERVER_ERROR_MIN: u16 = 500;
const HTTP_STATUS_MIN: u16 = 100;
const HTTP_STATUS_MAX: u16 = 599;

/// Largest timestamp accepted from persisted state or a caller (year 9999).
pub const MAX_TIMESTAMP_MS: i64 = 253_402_300_799_999;

/// Whether `ms` is a usable UNIX millisecond timestamp (never negative).
#[must_use]
pub fn valid_timestamp_ms(ms: i64) -> bool {
    (0..=MAX_TIMESTAMP_MS).contains(&ms)
}

/// One exponentially weighted moving average with idle decay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ewma {
    pub value: Option<f64>,
    pub samples: u32,
    pub last_ms: Option<i64>,
}

impl Ewma {
    /// Fold `x` in. A long idle gap raises the effective alpha toward 1 so a
    /// stale average cannot hide a present-day change.
    pub fn update(&mut self, x: f64, alpha: f64, now_ms: i64) {
        let gap_secs = self.last_ms.map_or(0.0, |last| {
            (now_ms.saturating_sub(last).max(0) as f64) / MS_PER_SEC
        });
        let decay_alpha = 1.0 - 0.5_f64.powf(gap_secs / EWMA_DECAY_HALF_LIFE_SECS);
        let a = alpha.max(decay_alpha).clamp(0.0, 1.0);
        self.value = Some(self.value.map_or(x, |v| v + a * (x - v)));
        self.samples = self.samples.saturating_add(1);
        self.last_ms = Some(now_ms);
    }

    /// Reject a corrupt persisted average: non-finite value or an unusable timestamp.
    pub fn validate(&self) -> Result<(), DriftError> {
        let ts_ok = self.last_ms.is_none_or(valid_timestamp_ms);
        if self.value.is_some_and(|v| !v.is_finite()) || !ts_ok {
            return Err(DriftError::StoreUnavailable);
        }
        Ok(())
    }

    /// The value once it has enough samples to be trusted for drift.
    #[must_use]
    pub fn mature(&self) -> Option<f64> {
        self.value
            .filter(|_| self.samples >= MIN_SAMPLES_PER_METRIC)
    }
}

/// A fast live EWMA paired with a slow rolling baseline of the same signal.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tracked {
    pub live: Ewma,
    pub baseline: Ewma,
}

impl Tracked {
    /// Update the live value; the baseline is frozen while the model is
    /// already known to be unhealthy, so it never learns a degraded normal.
    /// An unseen baseline stays `None` until a healthy observation arrives.
    pub fn update(&mut self, x: f64, now_ms: i64, freeze_baseline: bool) {
        self.live.update(x, EWMA_FAST_ALPHA, now_ms);
        if !freeze_baseline {
            self.baseline.update(x, EWMA_BASELINE_ALPHA, now_ms);
        }
    }

    fn pair(&self) -> Option<(f64, f64)> {
        Some((self.live.mature()?, self.baseline.mature()?))
    }
}

impl Tracked {
    fn validate(&self) -> Result<(), DriftError> {
        self.live.validate()?;
        self.baseline.validate()
    }
}

/// Passive per-turn outcome reported by the provider path or the HTTP API.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnOutcome {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub task_kind: Option<String>,
    #[serde(default)]
    pub ttft_ms: Option<f64>,
    #[serde(default)]
    pub tokens_per_sec: Option<f64>,
    #[serde(default)]
    pub tool_parse_error: Option<bool>,
    #[serde(default)]
    pub truncated_or_empty: Option<bool>,
    #[serde(default)]
    pub http_status: Option<u16>,
    #[serde(default)]
    pub first_try_verify_pass: Option<bool>,
    #[serde(default)]
    pub blind_review_accept: Option<bool>,
    #[serde(default)]
    pub user_retry: Option<bool>,
}

impl TurnOutcome {
    /// Reject out-of-range numbers and outcomes that carry no signal at all.
    pub fn validate_signals(&self) -> Result<(), DriftError> {
        let in_range =
            |v: Option<f64>, max: f64| v.is_none_or(|x| x.is_finite() && (0.0..=max).contains(&x));
        if !in_range(self.ttft_ms, MAX_TTFT_MS) {
            return Err(DriftError::InvalidInput("invalid_ttft_ms"));
        }
        if !in_range(self.tokens_per_sec, MAX_TOKENS_PER_SEC) {
            return Err(DriftError::InvalidInput("invalid_tokens_per_sec"));
        }
        if self
            .http_status
            .is_some_and(|s| !(HTTP_STATUS_MIN..=HTTP_STATUS_MAX).contains(&s))
        {
            return Err(DriftError::InvalidInput("invalid_http_status"));
        }
        let any = self.ttft_ms.is_some()
            || self.tokens_per_sec.is_some()
            || self.tool_parse_error.is_some()
            || self.truncated_or_empty.is_some()
            || self.http_status.is_some()
            || self.first_try_verify_pass.is_some()
            || self.blind_review_accept.is_some()
            || self.user_retry.is_some();
        if any {
            Ok(())
        } else {
            Err(DriftError::InvalidInput("no_signal"))
        }
    }
}

/// Why a model is considered drifted. Serialized for `GET /v1/models/drift`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftReason {
    LatencySpike,
    ThroughputDrop,
    ToolParseErrors,
    TruncationSurge,
    ServerErrors,
    QualityDrop,
    RetrySurge,
    CanaryFailed,
}

/// Passive EWMA state for one `(provider, model, task_kind)`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTelemetry {
    pub samples: u32,
    pub ttft_ms: Tracked,
    pub tokens_per_sec: Tracked,
    pub tool_parse_error_rate: Ewma,
    pub truncation_or_empty_rate: Ewma,
    pub http_429_5xx_rate: Ewma,
    pub first_try_verify_pass_rate: Tracked,
    pub blind_review_accept_rate: Tracked,
    pub user_retry_rate: Tracked,
}

impl ModelTelemetry {
    /// Validate every persisted EWMA; corrupt state is `StoreUnavailable`.
    pub fn validate(&self) -> Result<(), DriftError> {
        for t in [
            &self.ttft_ms,
            &self.tokens_per_sec,
            &self.first_try_verify_pass_rate,
            &self.blind_review_accept_rate,
            &self.user_retry_rate,
        ] {
            t.validate()?;
        }
        for e in [
            &self.tool_parse_error_rate,
            &self.truncation_or_empty_rate,
            &self.http_429_5xx_rate,
        ] {
            e.validate()?;
        }
        Ok(())
    }
}

/// Result of scoring the passive telemetry.
#[derive(Debug, Clone, PartialEq)]
pub struct Assessment {
    /// 0..=1 health; `None` until any metric is mature.
    pub health: Option<f64>,
    /// Live 429/5xx rate when mature.
    pub server_error_rate: Option<f64>,
    pub reasons: Vec<DriftReason>,
}

fn flag(b: bool) -> f64 {
    if b { 1.0 } else { 0.0 }
}

impl ModelTelemetry {
    /// Fold one passive outcome in. Absent signals leave their metric as-is.
    pub fn observe(&mut self, o: &TurnOutcome, now_ms: i64, freeze_baseline: bool) {
        self.samples = self.samples.saturating_add(1);
        if let Some(v) = o.ttft_ms {
            self.ttft_ms.update(v, now_ms, freeze_baseline);
        }
        if let Some(v) = o.tokens_per_sec {
            self.tokens_per_sec.update(v, now_ms, freeze_baseline);
        }
        if let Some(b) = o.tool_parse_error {
            self.tool_parse_error_rate
                .update(flag(b), EWMA_FAST_ALPHA, now_ms);
        }
        if let Some(b) = o.truncated_or_empty {
            self.truncation_or_empty_rate
                .update(flag(b), EWMA_FAST_ALPHA, now_ms);
        }
        if let Some(s) = o.http_status {
            let bad = s == HTTP_TOO_MANY_REQUESTS || s >= HTTP_SERVER_ERROR_MIN;
            self.http_429_5xx_rate
                .update(flag(bad), EWMA_FAST_ALPHA, now_ms);
        }
        if let Some(b) = o.first_try_verify_pass {
            self.first_try_verify_pass_rate
                .update(flag(b), now_ms, freeze_baseline);
        }
        if let Some(b) = o.blind_review_accept {
            self.blind_review_accept_rate
                .update(flag(b), now_ms, freeze_baseline);
        }
        if let Some(b) = o.user_retry {
            self.user_retry_rate
                .update(flag(b), now_ms, freeze_baseline);
        }
    }

    /// Score the live EWMAs against their own baselines and fixed limits.
    #[must_use]
    pub fn assess(&self) -> Assessment {
        let mut reasons = Vec::new();
        let mut penalty = 0.0;
        let mut any_mature = false;

        if let Some((live, base)) = self.ttft_ms.pair() {
            any_mature = true;
            if base > 0.0 && live / base >= LATENCY_SPIKE_RATIO {
                reasons.push(DriftReason::LatencySpike);
                penalty += PENALTY_LATENCY;
            }
        }
        if let Some((live, base)) = self.tokens_per_sec.pair() {
            any_mature = true;
            if base > 0.0 && live / base <= THROUGHPUT_DROP_RATIO {
                reasons.push(DriftReason::ThroughputDrop);
                if !reasons.contains(&DriftReason::LatencySpike) {
                    penalty += PENALTY_LATENCY;
                }
            }
        }
        if let Some(rate) = self.tool_parse_error_rate.mature() {
            any_mature = true;
            if rate >= TOOL_PARSE_ERROR_RATE_LIMIT {
                reasons.push(DriftReason::ToolParseErrors);
                penalty += PENALTY_TOOL_PARSE;
            }
        }
        if let Some(rate) = self.truncation_or_empty_rate.mature() {
            any_mature = true;
            if rate >= TRUNCATION_RATE_LIMIT {
                reasons.push(DriftReason::TruncationSurge);
                penalty += PENALTY_TRUNCATION;
            }
        }
        let server_error_rate = self.http_429_5xx_rate.mature();
        if let Some(rate) = server_error_rate {
            any_mature = true;
            if rate >= SERVER_ERROR_RATE_LIMIT {
                reasons.push(DriftReason::ServerErrors);
            }
            penalty += rate * PENALTY_SERVER_ERROR_WEIGHT;
        }
        let mut quality_dropped = false;
        for metric in [
            &self.first_try_verify_pass_rate,
            &self.blind_review_accept_rate,
        ] {
            if let Some((live, base)) = metric.pair() {
                any_mature = true;
                quality_dropped |= base - live >= QUALITY_DROP_DELTA;
            }
        }
        if quality_dropped {
            reasons.push(DriftReason::QualityDrop);
            penalty += PENALTY_QUALITY;
        }
        if let Some((live, base)) = self.user_retry_rate.pair() {
            any_mature = true;
            if live - base >= RETRY_SURGE_DELTA {
                reasons.push(DriftReason::RetrySurge);
                if !quality_dropped {
                    penalty += PENALTY_QUALITY;
                }
            }
        }
        Assessment {
            health: any_mature.then(|| (1.0 - penalty).clamp(0.0, 1.0)),
            server_error_rate,
            reasons,
        }
    }
}
