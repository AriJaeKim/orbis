//! Pure pacing, rounding, timestamp parsing, and saved-view calculation.
//!
//! Preserves Python numeric semantics (ties-to-even rounding, finite-number checks,
//! 60-second window start slack, 99% reserve ceiling).

use crate::strict_json::casefold;
use jiff::Timestamp;
use serde_json::Value;
use std::collections::HashMap;

pub const PROVIDERS: [&str; 4] = ["anthropic", "openai", "gemini", "antigravity_claude"];
pub use fw_core::pacing::quota::WINDOWS;
pub const MIN_EPOCH_S: f64 = -62_135_596_800.0;
pub const MAX_EPOCH_S: f64 = 253_402_300_799.0;
pub use fw_core::pacing::{
    elapsed_percent, projected_meter_pace as meter_pace, MeterPace, PACE_START_SLACK_S, PACE_UNDER_BY,
};
pub const RESERVE_CEILING: f64 = 99.0;
pub const SPEND_SHARE: f64 = 0.10;
pub const SPEND_FLOOR_PP: f64 = 1.0;

/// Round a finite float to `digits` decimal places using round-half-to-even (Python `round()`).
pub fn round_ties_even(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    let scaled = value * factor;
    let rounded = scaled.round_ties_even();
    let res = rounded / factor;
    if res == 0.0 {
        0.0
    } else {
        res
    }
}

/// Extract a finite `f64` from a JSON number (never bools, strings, or non-finite values).
pub fn json_finite(value: Option<&Value>) -> Option<f64> {
    let v = value?.as_f64()?;
    if v.is_finite() {
        Some(v)
    } else {
        None
    }
}

/// Extract a finite `f64` within optional `[low, high]` bounds.
pub fn json_num_in(value: Option<&Value>, low: Option<f64>, high: Option<f64>) -> Option<f64> {
    let v = json_finite(value)?;
    if let Some(lo) = low {
        if v < lo {
            return None;
        }
    }
    if let Some(hi) = high {
        if v > hi {
            return None;
        }
    }
    Some(v)
}

/// Parse Unix epoch seconds (or milliseconds when `|x| > 1e11`) or explicitly zoned ISO-8601 timestamps.
/// Never infers a local timezone for naive strings.
pub fn parse_epoch(value: Option<&Value>) -> Option<f64> {
    let v = value?;
    if let Some(num) = v.as_f64() {
        if !num.is_finite() {
            return None;
        }
        let secs = if num.abs() > 1e11 { num / 1000.0 } else { num };
        return (MIN_EPOCH_S..=MAX_EPOCH_S).contains(&secs).then_some(secs);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(num) = s.parse::<f64>() {
        if !num.is_finite() {
            return None;
        }
        let secs = if num.abs() > 1e11 { num / 1000.0 } else { num };
        return (MIN_EPOCH_S..=MAX_EPOCH_S).contains(&secs).then_some(secs);
    }
    // Explicitly zoned ISO-8601 / RFC3339 timestamp only.
    if let Ok(ts) = s.parse::<Timestamp>() {
        let secs = ts.as_second() as f64 + (ts.subsec_nanosecond() as f64 / 1_000_000_000.0);
        return (MIN_EPOCH_S..=MAX_EPOCH_S).contains(&secs).then_some(secs);
    }
    None
}

pub fn window_minutes(window: &str) -> Option<f64> {
    WINDOWS.iter().find(|(name, _)| *name == window).map(|(_, minutes)| *minutes)
}

#[derive(Debug, Clone)]
pub struct PacingMeterInput {
    pub provider: String,
    pub account: String,
    pub meter: String,
    pub window: String,
    pub usage_state: String,
    pub freshness: String,
    pub usage_percent: Option<f64>,
    pub observed_at: Option<f64>,
    pub reset_at: Option<f64>,
    pub window_minutes: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PacingMeterResult {
    pub level: &'static str,
    pub reset_at: Option<f64>,
    pub allowance_pct_per_hour: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct PacingEvaluation {
    pub level: &'static str,
    pub meters: Vec<PacingMeterResult>,
}

fn identity_key(input: &PacingMeterInput) -> Option<(String, String, String, String)> {
    for part in [
        input.provider.as_str(),
        input.account.as_str(),
        input.meter.as_str(),
        input.window.as_str(),
    ] {
        if part.is_empty() || part != part.trim() {
            return None;
        }
    }
    Some((
        casefold(&input.provider),
        casefold(&input.account),
        casefold(&input.meter),
        casefold(&input.window),
    ))
}

/// Evaluate advisory pacing for a slice of meter readings (parity with `usage_pacing_policy.pacing`).
pub fn evaluate_pacing(readings: &[PacingMeterInput], now: f64, max_age_s: f64) -> PacingEvaluation {
    if !now.is_finite() || !max_age_s.is_finite() || max_age_s < 0.0 || readings.is_empty() {
        return PacingEvaluation {
            level: "unknown",
            meters: Vec::new(),
        };
    }

    let mut counts: HashMap<(String, String, String, String), usize> = HashMap::new();
    for r in readings {
        if let Some(id) = identity_key(r) {
            *counts.entry(id).or_insert(0) += 1;
        }
    }

    let mut results = Vec::with_capacity(readings.len());
    for r in readings {
        let id = identity_key(r);
        let duplicate_or_invalid = match &id {
            None => true,
            Some(k) => counts.get(k).copied().unwrap_or(0) > 1,
        };
        if duplicate_or_invalid {
            results.push(PacingMeterResult {
                level: "unknown",
                reset_at: None,
                allowance_pct_per_hour: None,
            });
            continue;
        }

        let valid_inputs = r.usage_state == "known"
            && r.freshness == "fresh"
            && match (r.usage_percent, r.observed_at, r.reset_at, r.window_minutes) {
                (Some(pct), Some(obs), Some(reset), Some(win_min))
                    if pct.is_finite()
                        && (0.0..=100.0).contains(&pct)
                        && obs.is_finite()
                        && obs <= now
                        && (now - obs) <= max_age_s
                        && reset.is_finite()
                        && win_min.is_finite()
                        && win_min > 0.0 =>
                {
                    let duration = win_min * 60.0;
                    let seconds_left = reset - now;
                    duration.is_finite()
                        && duration > 0.0
                        && seconds_left.is_finite()
                        && seconds_left > 0.0
                        && seconds_left <= duration + 60.0
                }
                _ => false,
            };

        if !valid_inputs {
            results.push(PacingMeterResult {
                level: "unknown",
                reset_at: None,
                allowance_pct_per_hour: None,
            });
            continue;
        }

        let pct = r.usage_percent.unwrap();
        let reset = r.reset_at.unwrap();
        let hours = (reset - now) / 3600.0;
        let remaining = (RESERVE_CEILING - pct).max(0.0);
        let rate = if hours != 0.0 { remaining / hours } else { f64::NAN };
        if !rate.is_finite() {
            results.push(PacingMeterResult {
                level: "unknown",
                reset_at: None,
                allowance_pct_per_hour: None,
            });
        } else {
            results.push(PacingMeterResult {
                level: if pct >= RESERVE_CEILING { "hold" } else { "normal" },
                reset_at: Some(reset),
                allowance_pct_per_hour: Some(rate),
            });
        }
    }

    let level = if results.iter().any(|r| r.level == "hold") {
        "hold"
    } else if results.iter().any(|r| r.level == "unknown") {
        "unknown"
    } else {
        "normal"
    };

    PacingEvaluation {
        level,
        meters: results,
    }
}

/// Format a positive duration in seconds as `XdYYh` or `XhYYm`.
pub fn format_span(seconds: f64) -> String {
    let total_minutes = (seconds.max(0.0) / 60.0).floor() as u64;
    let days = total_minutes / (24 * 60);
    let rest = total_minutes % (24 * 60);
    if days > 0 {
        format!("{days}d{:02}h", rest / 60)
    } else {
        format!("{}h{:02}m", rest / 60, rest % 60)
    }
}

/// Format a percentage/point count at one decimal without trailing `.0`.
pub fn format_one_decimal_trimmed(value: f64) -> String {
    let text = format!("{:.1}", value);
    text.strip_suffix(".0").unwrap_or(&text).to_owned()
}
