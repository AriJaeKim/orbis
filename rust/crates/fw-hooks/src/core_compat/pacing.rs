//! Pacing math, Unicode case folding, and epoch/ISO timestamp parsing matching `fw-core::pacing`.

use crate::core_compat::json::{finite_number, parse_number_lenient, round_ties_even};
use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const MIN_EPOCH_S: f64 = -62_135_596_800.0;
pub const MAX_EPOCH_S: f64 = 253_402_300_799.0;
pub const PACE_UNDER_BY: f64 = 10.0;
pub const PACE_START_SLACK_S: f64 = 60.0;

/// Full Unicode case folding (matches Python `str.casefold()`).
pub fn casefold(s: &str) -> String {
    caseless::default_case_fold_str(s)
}

#[derive(Debug, Clone)]
pub struct MeterReading {
    pub provider: String,
    pub account: String,
    pub meter: String,
    pub window: String,
    pub window_minutes: Option<f64>,
    pub usage_percent: Option<f64>,
    pub usage_state: String,
    pub freshness: String,
    pub observed_at: Option<f64>,
    pub reset_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeterIdentity {
    pub provider: String,
    pub account: String,
    pub meter: String,
    pub window: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeterPacingResult {
    pub identity: Option<MeterIdentity>,
    pub level: String,
    pub reason: Option<String>,
    pub remaining_to_reserve_pct: Option<f64>,
    pub reset_at: Option<f64>,
    pub hours_to_reset: Option<f64>,
    pub allowance_pct_per_hour: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PacingResult {
    pub level: String,
    pub meters: Vec<MeterPacingResult>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeterPace {
    pub elapsed_pct: Option<f64>,
    pub gap_pts: Option<f64>,
    pub level: String,
}

fn identity_tuple(r: &MeterReading) -> Option<(String, String, String, String)> {
    let fields = [&r.provider, &r.account, &r.meter, &r.window];
    if fields.iter().any(|s| s.is_empty() || *s != s.trim()) {
        return None;
    }
    Some((
        casefold(&r.provider),
        casefold(&r.account),
        casefold(&r.meter),
        casefold(&r.window),
    ))
}

fn required_tuple(id: &MeterIdentity) -> Option<(String, String, String, String)> {
    let fields = [&id.provider, &id.account, &id.meter, &id.window];
    if fields.iter().any(|s| s.is_empty() || *s != s.trim()) {
        return None;
    }
    Some((
        casefold(&id.provider),
        casefold(&id.account),
        casefold(&id.meter),
        casefold(&id.window),
    ))
}

/// Exact parity with `usage_pacing_policy.pacing()`.
pub fn pacing(
    readings: &[MeterReading],
    now: f64,
    max_age_s: f64,
    required: Option<&[MeterIdentity]>,
) -> PacingResult {
    if !now.is_finite() || !max_age_s.is_finite() || max_age_s < 0.0 || readings.is_empty() {
        return PacingResult {
            level: "unknown".to_owned(),
            meters: Vec::new(),
            reason: Some("invalid_input_or_no_required_meters".to_owned()),
        };
    }

    let mut counts: HashMap<(String, String, String, String), usize> = HashMap::new();
    for r in readings {
        if let Some(id) = identity_tuple(r) {
            *counts.entry(id).or_insert(0) += 1;
        }
    }

    if let Some(req) = required {
        let mut req_set = HashSet::new();
        for item in req {
            let Some(t) = required_tuple(item) else {
                return PacingResult {
                    level: "unknown".to_owned(),
                    meters: Vec::new(),
                    reason: Some("invalid_required_meters".to_owned()),
                };
            };
            req_set.insert(t);
        }
        if req_set.is_empty() || req_set.len() != req.len() {
            return PacingResult {
                level: "unknown".to_owned(),
                meters: Vec::new(),
                reason: Some("invalid_required_meters".to_owned()),
            };
        }
    }

    let mut results = Vec::with_capacity(readings.len());
    for r in readings {
        let Some(id_key) = identity_tuple(r) else {
            results.push(MeterPacingResult {
                identity: None,
                level: "unknown".to_owned(),
                reason: Some("invalid_or_duplicate_identity".to_owned()),
                remaining_to_reserve_pct: None,
                reset_at: None,
                hours_to_reset: None,
                allowance_pct_per_hour: None,
            });
            continue;
        };
        if counts.get(&id_key).copied().unwrap_or(0) > 1 {
            results.push(MeterPacingResult {
                identity: None,
                level: "unknown".to_owned(),
                reason: Some("invalid_or_duplicate_identity".to_owned()),
                remaining_to_reserve_pct: None,
                reset_at: None,
                hours_to_reset: None,
                allowance_pct_per_hour: None,
            });
            continue;
        }

        let identity = MeterIdentity {
            provider: r.provider.clone(),
            account: r.account.clone(),
            meter: r.meter.clone(),
            window: r.window.clone(),
        };
        let mut res = MeterPacingResult {
            identity: Some(identity),
            level: "unknown".to_owned(),
            reason: None,
            remaining_to_reserve_pct: None,
            reset_at: None,
            hours_to_reset: None,
            allowance_pct_per_hour: None,
        };

        let pct = r.usage_percent.filter(|x| x.is_finite());
        let observed = r.observed_at.filter(|x| x.is_finite());
        let reset = r.reset_at.filter(|x| x.is_finite());
        let window = r.window_minutes.filter(|x| x.is_finite());
        let duration = window.map(|w| w * 60.0).filter(|x| x.is_finite());
        let seconds_left = reset.map(|rst| rst - now).filter(|x| x.is_finite());

        let invalid = r.usage_state != "known"
            || r.freshness != "fresh"
            || pct.is_none_or(|p| !(0.0..=100.0).contains(&p))
            || observed.is_none_or(|o| o > now || now - o > max_age_s)
            || seconds_left.is_none_or(|s| s <= 0.0)
            || duration.is_none_or(|d| d <= 0.0)
            || match (seconds_left, duration) {
                (Some(s), Some(d)) => s > d + 60.0,
                _ => true,
            };

        if invalid {
            res.reason = Some("invalid_stale_missing_or_expired_reading".to_owned());
        } else {
            let pct = pct.unwrap();
            let reset = reset.unwrap();
            let seconds_left = seconds_left.unwrap();
            let hours = seconds_left / 3600.0;
            let remaining = (99.0 - pct).max(0.0);
            let rate = if hours != 0.0 {
                let rate = remaining / hours;
                rate.is_finite().then_some(rate)
            } else {
                None
            };
            match rate {
                None => res.reason = Some("unrepresentable_rate".to_owned()),
                Some(rate) => {
                    res.level = if pct >= 99.0 {
                        "hold".to_owned()
                    } else {
                        "normal".to_owned()
                    };
                    res.reset_at = Some(reset);
                    res.hours_to_reset = Some(hours);
                    res.remaining_to_reserve_pct = Some(remaining);
                    res.allowance_pct_per_hour = Some(rate);
                }
            }
        }
        results.push(res);
    }

    if let Some(req) = required {
        for item in req {
            if let Some(t) = required_tuple(item) {
                if !counts.contains_key(&t) {
                    results.push(MeterPacingResult {
                        identity: Some(item.clone()),
                        level: "unknown".to_owned(),
                        reason: Some("missing_required_meter".to_owned()),
                        remaining_to_reserve_pct: None,
                        reset_at: None,
                        hours_to_reset: None,
                        allowance_pct_per_hour: None,
                    });
                }
            }
        }
    }

    let level = if results.iter().any(|r| r.level == "hold") {
        "hold"
    } else if results.iter().any(|r| r.level == "unknown") {
        "unknown"
    } else {
        "normal"
    };

    PacingResult {
        level: level.to_owned(),
        meters: results,
        reason: None,
    }
}

/// Exact parity with `usage_mcp.elapsed_percent()`.
pub fn elapsed_percent(
    used: Option<f64>,
    observed_at: Option<f64>,
    reset_at: Option<f64>,
    window_minutes: Option<f64>,
    now: f64,
) -> Option<f64> {
    let used = used.filter(|x| x.is_finite())?;
    let seen = observed_at.filter(|x| x.is_finite())?;
    let reset = reset_at.filter(|x| x.is_finite())?;
    let minutes = window_minutes.filter(|x| x.is_finite())?;
    if !now.is_finite() || !(0.0..=100.0).contains(&used) || minutes <= 0.0 {
        return None;
    }
    let length = minutes * 60.0;
    let opened = reset - length;
    if seen > now || reset <= seen || reset <= now || seen < opened - PACE_START_SLACK_S {
        return None;
    }
    let pct = (100.0 * (seen - opened) / length).clamp(0.0, 100.0);
    pct.is_finite().then_some(pct)
}

/// Exact parity with `usage_mcp.pace()` / `fw-core::pacing::meter_pace()`.
pub fn meter_pace(
    used: Option<f64>,
    observed_at: Option<f64>,
    reset_at: Option<f64>,
    window_minutes: Option<f64>,
    now: f64,
) -> MeterPace {
    let Some(elapsed) = elapsed_percent(used, observed_at, reset_at, window_minutes, now) else {
        return MeterPace {
            elapsed_pct: None,
            gap_pts: None,
            level: "unknown".to_owned(),
        };
    };
    let used = used.unwrap();
    let elapsed = round_ties_even(elapsed, 1);
    let gap = round_ties_even(used - elapsed, 1);
    let level = if gap > 0.0 {
        "over"
    } else if gap < -PACE_UNDER_BY {
        "under"
    } else {
        "on"
    };
    MeterPace {
        elapsed_pct: Some(elapsed),
        gap_pts: Some(gap),
        level: level.to_owned(),
    }
}

/// Parse an ISO-8601 string with optional offset (matching Python `datetime.fromisoformat`).
/// Returns `(unix_seconds_f64, hh_mm_string_in_parsed_or_local_tz)`.
/// If `naive_as_local` is true, naive timestamps use system local timezone (like `usage_hook.py`);
/// if false and `naive_as_utc` is true, naive timestamps use UTC (like `usage_meters._epoch`);
/// if both are false, naive timestamps return `None` (like `usage_observations._epoch`).
pub fn parse_iso_timestamp(
    raw: &str,
    naive_as_local: bool,
    naive_as_utc: bool,
) -> Option<(f64, String)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let normalized = if let Some(prefix) = s.strip_suffix('Z').or_else(|| s.strip_suffix('z')) {
        format!("{prefix}+00:00")
    } else {
        s.to_owned()
    };

    // Try RFC 3339 / explicit offset formats first.
    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        let secs = dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64) * 1e-9;
        return Some((secs, dt.format("%H:%M").to_string()));
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%:z",
        "%Y-%m-%d %H:%M:%S%.f%:z",
        "%Y-%m-%dT%H:%M%:z",
        "%Y-%m-%d %H:%M%:z",
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%d %H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M%z",
        "%Y-%m-%d %H:%M%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&normalized, fmt) {
            let secs = dt.timestamp() as f64 + (dt.timestamp_subsec_nanos() as f64) * 1e-9;
            return Some((secs, dt.format("%H:%M").to_string()));
        }
    }

    if !naive_as_local && !naive_as_utc {
        return None;
    }

    // Naive datetime / date (Python 3.11+ `fromisoformat` accepts YYYY-MM-DD, YYYY-MM-DDTHH:MM, etc.)
    let naive = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ]
    .iter()
    .find_map(|fmt| NaiveDateTime::parse_from_str(s, fmt).ok())
    .or_else(|| {
        NaiveDate::parse_from_str(s, "%Y-%m-%d")
            .ok()
            .and_then(|d| d.and_hms_opt(0, 0, 0))
    })?;

    if naive_as_local {
        let local_dt = Local
            .from_local_datetime(&naive)
            .earliest()
            .or_else(|| Local.from_local_datetime(&naive).latest())?;
        let secs = local_dt.timestamp() as f64 + (local_dt.timestamp_subsec_nanos() as f64) * 1e-9;
        Some((secs, local_dt.format("%H:%M").to_string()))
    } else {
        let utc_dt = Utc.from_utc_datetime(&naive);
        let secs = utc_dt.timestamp() as f64 + (utc_dt.timestamp_subsec_nanos() as f64) * 1e-9;
        Some((secs, utc_dt.format("%H:%M").to_string()))
    }
}

/// Exact parity with `usage_meters._epoch()` (ms auto-scale; naive ISO assumes UTC).
pub fn epoch_meters(value: &Value) -> Option<f64> {
    if let Some(x) = parse_number_lenient(value) {
        return Some(if x.abs() > 1e11 { x / 1000.0 } else { x });
    }
    if let Some(s) = value.as_str() {
        return parse_iso_timestamp(s, false, true).map(|(secs, _)| secs);
    }
    None
}

/// Exact parity with `usage_observations._epoch()` (ms auto-scale; requires explicit tz; bounded to MIN..=MAX_EPOCH_S).
pub fn epoch_observations(value: &Value) -> Option<f64> {
    let mut num = finite_number(value);
    if num.is_none() {
        if let Some(s) = value.as_str() {
            let trimmed = s.trim();
            if let Ok(x) = trimmed.parse::<f64>() {
                if x.is_finite() {
                    num = Some(x);
                }
            } else {
                let (secs, _) = parse_iso_timestamp(trimmed, false, false)?;
                return (MIN_EPOCH_S..=MAX_EPOCH_S).contains(&secs).then_some(secs);
            }
        }
    }
    let number = num?;
    let seconds = if number.abs() > 1e11 {
        number / 1000.0
    } else {
        number
    };
    (MIN_EPOCH_S..=MAX_EPOCH_S)
        .contains(&seconds)
        .then_some(seconds)
}

/// Exact parity with `usage_saved_view._time()` (uses `epoch_meters` + MIN..=MAX_EPOCH_S bounds).
pub fn saved_view_time(value: &Value) -> Option<f64> {
    if value.is_boolean() {
        return None;
    }
    let stamp = epoch_meters(value).filter(|x| x.is_finite())?;
    (MIN_EPOCH_S..=MAX_EPOCH_S)
        .contains(&stamp)
        .then_some(stamp)
}
