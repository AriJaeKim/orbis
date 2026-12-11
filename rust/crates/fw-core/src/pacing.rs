use caseless::Caseless;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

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

#[derive(Debug, Serialize, PartialEq)]
pub struct MeterPace {
    pub elapsed_pct: Option<f64>,
    pub gap_pts: Option<f64>,
    pub level: &'static str,
}

// Formatting rounds the exact binary value to decimal, ties to even. Scaling
// by 10 first can introduce a second rounding (e.g. Python round(2.55, 1)).
pub(crate) fn round_decimal(x: f64, places: usize) -> f64 {
    format!("{x:.places$}")
        .parse()
        .expect("formatted finite float")
}
/// Display pace is measured at observation time and expires at reset.
pub fn meter_pace(
    used: f64,
    observed_at: f64,
    reset_at: f64,
    window_minutes: f64,
    now: f64,
) -> MeterPace {
    let length = window_minutes * 60.;
    let opened = reset_at - length;
    if ![used, observed_at, reset_at, length, now]
        .iter()
        .all(|v| v.is_finite())
        || !(0.0..=100.).contains(&used)
        || length <= 0.
        || observed_at > now
        || reset_at <= now
        || observed_at < opened - 60.
    {
        return MeterPace {
            elapsed_pct: None,
            gap_pts: None,
            level: "unknown",
        };
    }
    let elapsed = round_decimal((100. * (observed_at - opened) / length).clamp(0., 100.), 1);
    let gap = round_decimal(used - elapsed, 1);
    MeterPace {
        elapsed_pct: Some(elapsed),
        gap_pts: Some(gap),
        level: if gap > 0. {
            "over"
        } else if gap < -10. {
            "under"
        } else {
            "on"
        },
    }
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
