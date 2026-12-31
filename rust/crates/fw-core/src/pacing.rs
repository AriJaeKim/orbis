#![forbid(unsafe_code)]

pub mod burn_plan;
pub mod quota;
pub mod team_gate;

use caseless::Caseless;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub const DEFAULT_PRE_RESET_BURN_WINDOW_MINS: u64 = 30;
pub const MIN_PRE_RESET_BURN_WINDOW_MINS: u64 = 0;
pub const MAX_PRE_RESET_BURN_WINDOW_MINS: u64 = 180;
pub const QUOTA_EXHAUSTED_PCT: f64 = 100.0;
const SECONDS_PER_MINUTE: u64 = 60;

/// The legacy top-level usage fields only cover Claude. This specific error
/// leaves independent provider readings available in an otherwise valid poll.
pub const NO_CLAUDE_USAGE: &str = "no current Claude usage reading";

pub fn poll_has_usable_meters(status: &Map<String, Value>) -> bool {
    status.get("stale").is_none_or(|v| v.is_null() || v == false)
        && status.get("error").is_none_or(|v| v.is_null() || v == NO_CLAUDE_USAGE)
}

/// The original observation and the decision must share the advertised window.
#[must_use]
pub fn observation_in_window(observed_s: f64, now_s: f64, reset_s: f64, duration_s: f64) -> bool {
    let open_s = reset_s - duration_s;
    [open_s, observed_s, now_s, reset_s, duration_s].into_iter().all(f64::is_finite)
        && open_s <= observed_s
        && observed_s <= now_s
        && now_s < reset_s
}

/// A heartbeat or a failed check can disprove freshness after a clock rollback.
/// Neither can replace the original observation or extend its lifetime.
pub fn meter_observation_s(
    status: &Map<String, Value>,
    meter: &Map<String, Value>,
    provider: &str,
    now_s: f64,
    parse: impl Fn(&Value) -> Option<f64>,
) -> Option<f64> {
    if !poll_has_usable_meters(status)
        || (matches!(provider, "claude" | "anthropic")
            && status.get("error").is_some_and(|v| !v.is_null()))
    {
        return None;
    }
    for stamp in [
        status.get("updated_at"),
        status.get("snapshot_at"),
        meter.get("checked_at"),
        meter.get("last_error").and_then(|error| error.get("checked_at")),
    ]
    .into_iter()
    .flatten()
    .filter(|v| !v.is_null())
    {
        if parse(stamp)? > now_s {
            return None;
        }
    }
    let observed_s = parse(meter.get("as_of")?)?;
    let age_s = now_s - observed_s;
    if !age_s.is_finite() || age_s < 0.0 {
        return None;
    }
    // age_min is rounded to tenths of a minute when the snapshot is taken.
    if let Some(raw) = meter.get("age_min").filter(|v| !v.is_null()) {
        const AGE_ROUNDING_S: f64 = SECONDS_PER_MINUTE as f64 * 0.05;
        let reported_s = raw.as_f64()? * SECONDS_PER_MINUTE as f64;
        if reported_s < 0.0 || reported_s > age_s + AGE_ROUNDING_S {
            return None;
        }
    }
    Some(observed_s)
}

/// Resolve the saved setting for a provider, accepting the meter and dashboard aliases.
pub fn provider_pre_reset_burn_window_mins(profiles: &Value, provider: &str) -> u64 {
    let names = match provider {
        "claude" | "anthropic" => ["claude", "anthropic"],
        "codex" | "openai" => ["codex", "openai"],
        "antigravity" | "gemini" => ["antigravity", "gemini"],
        _ => return MIN_PRE_RESET_BURN_WINDOW_MINS,
    };
    for name in names {
        let profile = &profiles[name];
        if profile["mode"] == "hold" {
            return MIN_PRE_RESET_BURN_WINDOW_MINS;
        }
    }
    for name in names {
        let value = &profiles[name]["pre_reset_burn_window_mins"];
        if !value.is_null() {
            return value
                .as_u64()
                .filter(|&mins| mins <= MAX_PRE_RESET_BURN_WINDOW_MINS)
                .unwrap_or(MIN_PRE_RESET_BURN_WINDOW_MINS);
        }
    }
    if names[0] == "claude" {
        DEFAULT_PRE_RESET_BURN_WINDOW_MINS
    } else {
        MIN_PRE_RESET_BURN_WINDOW_MINS
    }
}

/// A wall-clock step must not move a cached observation into the burn window.
/// Require a fresh observation already inside it, and a countdown that has only
/// decreased since then. An impossible window makes the whole decision unknown.
pub fn pre_reset_burn_window_state(
    reset_in_s: f64,
    age_s: f64,
    duration_mins: f64,
    window_mins: u64,
) -> Option<bool> {
    let observed_left_s = reset_in_s + age_s;
    if !(0.0..=crate::maximize_usage::DEFAULT_MAX_TELEMETRY_AGE_S).contains(&age_s)
        || !reset_in_s.is_finite()
        || reset_in_s <= 0.0
        || !duration_mins.is_finite()
        || observed_left_s > duration_mins * SECONDS_PER_MINUTE as f64
    {
        return None;
    }
    Some(in_pre_reset_burn_window(observed_left_s, window_mins))
}

/// Both standard gate meters must supply fresh (usage, observation, reset) readings.
pub fn gate_pre_reset_burn_active(
    profiles: &Value,
    provider: &str,
    mut fresh_meter: impl FnMut(&str) -> Option<(f64, f64, f64)>,
    now_s: f64,
) -> bool {
    let window_mins = provider_pre_reset_burn_window_mins(profiles, provider);
    if window_mins == MIN_PRE_RESET_BURN_WINDOW_MINS {
        return false;
    }
    let mut in_window = false;
    use crate::maximize_usage::{FIVE_HOUR_WINDOW_MINUTES, WEEKLY_WINDOW_MINUTES};
    for (window, minutes) in [
        ("five_hour", FIVE_HOUR_WINDOW_MINUTES),
        ("weekly", WEEKLY_WINDOW_MINUTES),
    ] {
        let Some((used_pct, observed_s, reset_s)) = fresh_meter(window) else {
            return false;
        };
        if !(0.0..QUOTA_EXHAUSTED_PCT).contains(&used_pct) {
            return false;
        }
        let Some(active) =
            pre_reset_burn_window_state(reset_s - now_s, now_s - observed_s, minutes, window_mins)
        else {
            return false;
        };
        in_window |= active;
    }
    in_window
}

/// Check the configured window against a trusted, future reset countdown.
pub fn in_pre_reset_burn_window(reset_in_s: f64, window_mins: u64) -> bool {
    window_mins <= MAX_PRE_RESET_BURN_WINDOW_MINS
        && reset_in_s > 0.0
        && reset_in_s <= (window_mins * SECONDS_PER_MINUTE) as f64
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BurnModelPolicy {
    #[default]
    TaskAligned,
    HigherEffort,
    Highest,
}

#[derive(Debug, Serialize)]
pub struct PacingResult {
    pub level: &'static str,
    pub meters: Vec<Value>,
    pub reason: Option<&'static str>,
}
impl PacingResult {
    fn unknown(reason: &'static str) -> Self {
        Self {
            level: "unknown",
            meters: vec![],
            reason: Some(reason),
        }
    }
}

const KEYS: [&str; 4] = ["provider", "account", "meter", "window"];
fn identity(row: &Value) -> Option<Vec<String>> {
    KEYS.iter()
        .map(|key| {
            let s = row[key].as_str()?;
            (!s.is_empty()
                && s.trim_matches(|c: char| {
                    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
                }) == s)
                .then(|| s.chars().default_case_fold().collect())
        })
        .collect()
}
fn labels(row: &Value) -> Value {
    Value::Object(KEYS.iter().map(|&k| (k.into(), row[k].clone())).collect())
}
fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|f| f.is_finite())
}

fn evaluate(row: &Value, now: f64, max_age: f64) -> Value {
    let mut result = json!({"identity":labels(row),"level":"unknown","reason":"invalid_stale_missing_or_expired_reading",
        "remaining_to_reserve_pct":null,"reset_at":null,"hours_to_reset":null,"allowance_pct_per_hour":null});
    let (Some(pct), Some(seen), Some(reset), Some(minutes)) = (
        finite(&row["usage_percent"]),
        finite(&row["observed_at"]),
        finite(&row["reset_at"]),
        finite(&row["window_minutes"]),
    ) else {
        return result;
    };
    let seconds = reset - now;
    let duration = minutes * 60.;
    if row["usage_state"] != "known"
        || row["freshness"] != "fresh"
        || !(0.0..=100.).contains(&pct)
        || seen > now
        || now - seen > max_age
        || !seconds.is_finite()
        || seconds <= 0.
        || !duration.is_finite()
        || duration <= 0.
        || seconds > duration + 60.
    {
        return result;
    }
    let hours = seconds / 3600.;
    let remaining = (99. - pct).max(0.);
    let rate = remaining / hours;
    if !rate.is_finite() {
        result["reason"] = "unrepresentable_rate".into();
        return result;
    }
    result["level"] = if pct >= 99. { "hold" } else { "normal" }.into();
    result["reason"] = Value::Null;
    result["reset_at"] = row["reset_at"].clone();
    result["hours_to_reset"] = hours.into();
    result["remaining_to_reserve_pct"] = remaining.into();
    result["allowance_pct_per_hour"] = rate.into();
    result
}
/// Evaluate normalized meter rows at an epoch in seconds. Preserve every required
/// identity, including rows with unknown freshness or usage.
pub fn pacing(
    readings: &Value,
    now: f64,
    max_age_s: f64,
    required: Option<&Value>,
) -> PacingResult {
    let Some(rows) = readings
        .as_array()
        .filter(|r| !r.is_empty() && now.is_finite() && max_age_s.is_finite() && max_age_s >= 0.)
    else {
        return PacingResult::unknown("invalid_input_or_no_required_meters");
    };
    let mut counts = HashMap::new();
    for id in rows.iter().filter_map(identity) {
        *counts.entry(id).or_insert(0usize) += 1
    }
    let mut required_rows = &[][..];
    if let Some(required) = required.filter(|v| !v.is_null()) {
        let Some(list) = required.as_array() else {
            return PacingResult::unknown("invalid_required_meters");
        };
        let mut unique = HashSet::new();
        if list.is_empty()
            || !list
                .iter()
                .all(|r| identity(r).is_some_and(|id| unique.insert(id)))
        {
            return PacingResult::unknown("invalid_required_meters");
        }
        required_rows = list;
    }
    let mut meters: Vec<_> = rows
        .iter()
        .map(|row| {
            if !row.is_object() {
                json!({"level":"unknown","reason":"missing_meter"})
            } else if identity(row).and_then(|id| counts.get(&id)) != Some(&1) {
                json!({"level":"unknown","reason":"invalid_or_duplicate_identity"})
            } else {
                evaluate(row, now, max_age_s)
            }
        })
        .collect();
    for row in required_rows {
        if !counts.contains_key(&identity(row).unwrap()) {
            meters.push(
                json!({"identity":labels(row),"level":"unknown","reason":"missing_required_meter"}),
            )
        }
    }
    let level = if meters.iter().any(|r| r["level"] == "hold") {
        "hold"
    } else if meters.iter().any(|r| r["level"] == "unknown") {
        "unknown"
    } else {
        "normal"
    };
    PacingResult {
        level,
        meters,
        reason: None,
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MeterPace {
    pub elapsed_pct: Option<f64>,
    pub gap_pts: Option<f64>,
    pub level: &'static str,
}

// Formatting rounds the exact binary value to decimal, ties to even. Scaling
// by 10 first can introduce a second rounding (e.g. Python round(2.55, 1)).
pub(crate) fn round_decimal(x: f64, places: usize) -> f64 {
    let rounded: f64 = format!("{x:.places$}")
        .parse()
        .expect("formatted finite float");
    // Keep equal gaps tied under total_cmp and consistently formatted in output.
    if rounded == 0.0 { 0.0 } else { rounded }
}
pub const PACE_START_SLACK_S: f64 = 60.0;
pub const PACE_UNDER_BY: f64 = 10.0;

/// Unrounded progress at observation time. The reading expires at reset.
pub fn elapsed_percent(
    used: Option<f64>,
    observed_at: Option<f64>,
    reset_at: Option<f64>,
    window_minutes: Option<f64>,
    now: f64,
) -> Option<f64> {
    let (used, observed_at, reset_at) = (used?, observed_at?, reset_at?);
    let length = window_minutes? * 60.;
    let opened = reset_at - length;
    if ![used, observed_at, reset_at, length, opened, now]
        .iter()
        .all(|v| v.is_finite())
        || !(0.0..=100.).contains(&used)
        || length <= 0.
        || observed_at > now
        || reset_at <= now
        || observed_at < opened - PACE_START_SLACK_S
    {
        return None;
    }
    Some((100. * (observed_at - opened) / length).clamp(0., 100.))
}

/// Both gate readers round elapsed first, then the difference from actual usage.
pub fn projected_meter_pace(
    used: Option<f64>,
    observed_at: Option<f64>,
    reset_at: Option<f64>,
    window_minutes: Option<f64>,
    now: f64,
) -> MeterPace {
    let raw = elapsed_percent(used, observed_at, reset_at, window_minutes, now);
    let (Some(used), Some(raw)) = (used, raw) else {
        return MeterPace {
            elapsed_pct: None,
            gap_pts: None,
            level: "unknown",
        };
    };
    let elapsed = round_decimal(raw, 1);
    let gap = round_decimal(used - elapsed, 1);
    MeterPace {
        elapsed_pct: Some(elapsed),
        gap_pts: Some(gap),
        level: if gap > 0. {
            "over"
        } else if gap < -PACE_UNDER_BY {
            "under"
        } else {
            "on"
        },
    }
}

pub fn meter_pace(
    used: f64,
    observed_at: f64,
    reset_at: f64,
    window_minutes: f64,
    now: f64,
) -> MeterPace {
    projected_meter_pace(Some(used), Some(observed_at), Some(reset_at), Some(window_minutes), now)
}
#[derive(Debug, Serialize, PartialEq)]
pub struct SpendGap {
    pub gap_pp: f64,
    pub left_pp: f64,
    pub reset_in_s: f64,
}
/// Return spend advice only for complete evidence. The caller supplies the
/// policy's deadline offset in seconds; among equally long windows the first wins.
pub fn spend_gap(
    candidate: &Value,
    now: f64,
    max_age_s: f64,
    deadline_offset_s: f64,
) -> Option<SpendGap> {
    let meters = &candidate["meters"];
    if candidate["scope_complete"] != true
        || !deadline_offset_s.is_finite()
        || deadline_offset_s < 0.
    {
        return None;
    }
    let result = pacing(meters, now, max_age_s, None);
    if result.meters.is_empty() || result.meters.iter().any(|m| m["level"] == "unknown") {
        return None;
    }
    let mut best = None;
    let mut longest = 0.;
    for row in meters.as_array()? {
        let minutes = finite(&row["window_minutes"])?;
        if minutes > longest {
            longest = minutes;
            best = Some(row)
        }
    }
    let row = best?;
    let duration = longest * 60.;
    let used = finite(&row["usage_upper_pct"])?;
    if duration <= deadline_offset_s || !(0.0..=100.).contains(&used) {
        return None;
    }
    let reset_in_s = finite(&row["reset_at"])? - now;
    let target = 99. * ((duration - reset_in_s) / (duration - deadline_offset_s)).clamp(0., 1.);
    Some(SpendGap {
        gap_pp: target - used,
        left_pp: (99. - target).max(0.),
        reset_in_s,
    })
}

#[cfg(test)]
mod pre_reset_tests {
    use super::*;

    #[test]
    fn w18_membership_includes_open_and_excludes_reset() {
        assert!(observation_in_window(10., 10., 20., 10.));
        assert!(observation_in_window(10., 19., 20., 10.));
        assert!(!observation_in_window(9.999, 11., 20., 10.));
        assert!(!observation_in_window(12., 11., 20., 10.));
        assert!(!observation_in_window(12., 20., 20., 10.));
        assert!(!observation_in_window(12., 12., 20., 0.));
    }

    #[test]
    fn w18_membership_requires_finite_times_including_open() {
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(!observation_in_window(bad, 11., 20., 10.));
            assert!(!observation_in_window(10., bad, 20., 10.));
            assert!(!observation_in_window(10., 11., bad, 10.));
            assert!(!observation_in_window(10., 11., 20., bad));
        }
        assert!(!observation_in_window(-f64::MAX, -f64::MAX, -1e308, f64::MAX));
    }

    #[test]
    fn queue_gate_requires_fresh_quota_for_both_windows() {
        let now = 1_000_000.0;
        let boundary = (DEFAULT_PRE_RESET_BURN_WINDOW_MINS * SECONDS_PER_MINUTE) as f64;
        let reset = now + boundary;
        let profiles = json!({});
        let meters = |week_pct, week_reset: Option<f64>| {
            move |window: &str| {
                if window == "five_hour" {
                    Some((99.5, now, reset))
                } else {
                    week_reset.map(|reset| (week_pct, now, reset))
                }
            }
        };
        assert!(gate_pre_reset_burn_active(
            &profiles,
            "anthropic",
            meters(20.0, Some(reset + 1.0)),
            now
        ));
        assert!(!gate_pre_reset_burn_active(
            &profiles,
            "anthropic",
            meters(QUOTA_EXHAUSTED_PCT, Some(reset + 1.0)),
            now
        ));
        assert!(!gate_pre_reset_burn_active(
            &profiles,
            "anthropic",
            meters(20.0, None),
            now
        ));
        let disabled =
            json!({"claude": {"pre_reset_burn_window_mins": MIN_PRE_RESET_BURN_WINDOW_MINS}});
        assert!(!gate_pre_reset_burn_active(
            &disabled,
            "anthropic",
            meters(20.0, Some(reset)),
            now
        ));
        assert!(!in_pre_reset_burn_window(
            boundary + 1.0,
            DEFAULT_PRE_RESET_BURN_WINDOW_MINS
        ));
        assert!(!in_pre_reset_burn_window(
            0.0,
            DEFAULT_PRE_RESET_BURN_WINDOW_MINS
        ));
    }

    #[test]
    fn gate_pre_reset_burn_requires_an_in_window_observation() {
        let now = 1_000_000.0;
        let reset = now + 1_800.0;
        let active = |observed, at| {
            gate_pre_reset_burn_active(&json!({}), "claude", |_| Some((50., observed, reset)), at)
        };
        assert!(!active(now - 1., now));
        assert!(!active(now + 1., now));
        assert!(active(now, now + 60.));
        assert!(!active(now, reset));
    }

    #[test]
    fn pre_reset_burn_rejects_stale_or_unbounded_countdowns() {
        use crate::maximize_usage::{DEFAULT_MAX_TELEMETRY_AGE_S, FIVE_HOUR_WINDOW_MINUTES};
        let state = |left, age| {
            pre_reset_burn_window_state(left, age, FIVE_HOUR_WINDOW_MINUTES, 60)
        };
        assert_eq!(state(60., DEFAULT_MAX_TELEMETRY_AGE_S), Some(true));
        assert_eq!(state(60., DEFAULT_MAX_TELEMETRY_AGE_S + 1.), None);
        assert_eq!(state(18_000., 1.), None);
        assert_eq!(state(f64::INFINITY, 0.), None);
        assert_eq!(state(60., f64::NAN), None);
    }

    #[test]
    fn a_window_that_opened_at_negative_infinity_has_no_pace() {
        const UNKNOWN: MeterPace = MeterPace { elapsed_pct: None, gap_pts: None, level: "unknown" };
        // Every input is finite, but reset - length is below f64::MIN.
        let window_minutes = 1.7e308_f64 / 60.;
        assert!((window_minutes * 60.).is_finite());
        assert_eq!(meter_pace(50., -1.6e308, -1e308, window_minutes, -1.5e308), UNKNOWN);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(meter_pace(50., 100., bad, 60., 200.), UNKNOWN);
            assert_eq!(meter_pace(50., 100., 300., bad, 200.), UNKNOWN);
        }
    }
}
