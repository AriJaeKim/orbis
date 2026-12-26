//! Window identity and completeness rules for saved quota readings.

use crate::maximize_usage::{FIVE_HOUR_WINDOW_MINUTES, WEEKLY_WINDOW_MINUTES};
use serde_json::{Map, Value};

pub const WINDOWS: [(&str, f64); 2] = [
    ("five_hour", FIVE_HOUR_WINDOW_MINUTES),
    ("weekly", WEEKLY_WINDOW_MINUTES),
];
pub const NOT_APPLICABLE: &str = "not_applicable";

/// Saved quota slots may be swapped. Duplicate durations are ambiguous.
pub fn quota_window(entry: &Map<String, Value>, minutes: f64) -> Option<&Map<String, Value>> {
    let mut matches = ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| entry.get(key)?.as_object())
        .filter(|w| w.get("window_min").and_then(Value::as_f64) == Some(minutes));
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodexFiveHour {
    Expected,
    NotApplicable,
    Conflicting,
}

/// Absence alone never establishes a weekly-only account. Callers also check
/// freshness before displaying the exemption.
pub fn codex_five_hour(entry: &Map<String, Value>) -> CodexFiveHour {
    match entry.get("five_hour_applicable") {
        None | Some(Value::Bool(true)) => return CodexFiveHour::Expected,
        Some(Value::Bool(false)) => {}
        Some(_) => return CodexFiveHour::Conflicting,
    }
    // Inspect both raw slots before projection can discard an unexpected duration.
    let mut slots = ["primary", "secondary"]
        .into_iter()
        .filter_map(|key| entry.get(key))
        .filter(|w| !w.is_null());
    if let Some(window) = slots.next()
        && (window["window_min"].as_f64() != Some(WEEKLY_WINDOW_MINUTES) || slots.next().is_some())
    {
        return CodexFiveHour::Conflicting;
    }
    if entry.get("plan_type").is_some_and(|v| {
        !v.as_str().is_some_and(|plan| {
            let plan = plan.trim();
            plan.eq_ignore_ascii_case("pro") || plan.eq_ignore_ascii_case("prolite")
        })
    })
        || entry.get("five_hour").is_some_and(|v| !v.is_null())
        || entry.get("session_pct").is_some_and(|v| !v.is_null())
        || entry.get("advertised_min").is_some_and(|v| {
            !matches!(v.as_array().map(Vec::as_slice), Some([minutes]) if minutes.as_f64() == Some(WEEKLY_WINDOW_MINUTES))
        })
    {
        return CodexFiveHour::Conflicting;
    }
    CodexFiveHour::NotApplicable
}

/// Validate the actual fixed windows independently of the producer's scope flag.
pub fn has_valid_plan_windows(candidate: &Map<String, Value>, provider: &str) -> bool {
    if candidate.get("provider").and_then(Value::as_str) != Some(provider) {
        return false;
    }
    let Some(plan) = candidate.get("plan").and_then(Value::as_str) else {
        return false;
    };
    let five_hour = candidate.get("five_hour_applicable");
    let expected = match (provider, plan) {
        ("openai", "pro" | "prolite") if five_hour == Some(&Value::Bool(false)) => &WINDOWS[1..],
        ("openai", "prolite") if five_hour.is_none() => &WINDOWS[1..],
        ("openai", "plus" | "pro") if five_hour.is_none_or(|v| v == true) => &WINDOWS[..],
        ("anthropic", "pro" | "team-premium")
        | ("gemini" | "antigravity_claude", "antigravity") => &WINDOWS[..],
        _ => return false,
    };
    let Some(meters) = candidate.get("meters").and_then(Value::as_array) else {
        return false;
    };
    meters.len() == expected.len()
        && expected.iter().all(|&(window, minutes)| {
            meters.iter().any(|m| {
                m["provider"] == provider
                    && m["window_is_fixed"] == true
                    && m["window"] == window
                    && m["window_minutes"].as_f64() == Some(minutes)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_applicability_rejects_non_booleans_with_both_windows() {
        let mut entry = json!({
            "primary": {"window_min": 300, "pct": 10, "resets_at_epoch": 1800009000},
            "secondary": {"window_min": 10080, "pct": 20, "resets_at_epoch": 1800302400}
        });
        let entry = entry.as_object_mut().unwrap();
        assert_eq!(codex_five_hour(entry), CodexFiveHour::Expected);
        entry.insert("five_hour_applicable".into(), json!(true));
        assert_eq!(codex_five_hour(entry), CodexFiveHour::Expected);
        for flag in [json!("false"), json!("true"), json!(0), Value::Null, json!([]), json!({})] {
            entry.insert("five_hour_applicable".into(), flag);
            assert_eq!(codex_five_hour(entry), CodexFiveHour::Conflicting);
        }
    }

    #[test]
    fn weekly_only_codex_rejects_any_non_null_session_reading() {
        let mut entry = json!({
            "five_hour_applicable": false, "plan_type": "pro", "advertised_min": [10080],
            "five_hour": null, "session_pct": null
        });
        let entry = entry.as_object_mut().unwrap();
        assert_eq!(codex_five_hour(entry), CodexFiveHour::NotApplicable);
        for pct in [json!(100), json!(0), json!("invalid")] {
            entry.insert("session_pct".into(), pct);
            assert_eq!(codex_five_hour(entry), CodexFiveHour::Conflicting);
        }
    }
}
