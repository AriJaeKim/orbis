//! Opt-in compact output for `status` and `pace` (`--compact` or `FW_COMPACT_CLI=1`).
//!
//! Default output is untouched: compact rendering is a pure function over the same
//! JSON document the default renderers use, so it inherits their redaction and
//! fail-closed semantics. Unknown values render as `?` / `unknown(...)`, never `0`.
//!
//! - JSON: the identical document, sorted keys, no insignificant whitespace, one line.
//! - Text: one line; fields are space-separated, meters/providers joined by ` | `.

use serde_json::Value;

use crate::json_strict::{self, finite_f64};
use crate::pace::{fmt_age_short, fmt_one_decimal_trimmed, fmt_span};

/// Environment switch; only the exact value `1` (surrounding whitespace ignored) opts in.
pub const COMPACT_ENV: &str = "FW_COMPACT_CLI";
/// CLI flag accepted by `status` and `pace`.
pub const COMPACT_FLAG: &str = "--compact";
const UNKNOWN: &str = "?";
const FIELD_SEP: &str = " | ";

/// True when compact output was requested by flag or by `FW_COMPACT_CLI=1`.
pub fn requested(flag: bool) -> bool {
    flag || env_enabled()
}

fn env_enabled() -> bool {
    std::env::var(COMPACT_ENV).is_ok_and(|v| v.trim() == "1")
}

/// Single-line pure-ASCII JSON with sorted keys; parses to exactly the default document.
pub fn json_line(value: &Value) -> String {
    json_strict::to_compact_sorted_ascii_json(value).unwrap_or_default()
}

fn num(v: &Value) -> String {
    finite_f64(v).map_or_else(|| UNKNOWN.to_owned(), fmt_one_decimal_trimmed)
}

fn pct(v: &Value) -> String {
    finite_f64(v).map_or_else(
        || UNKNOWN.to_owned(),
        |n| format!("{}%", fmt_one_decimal_trimmed(n)),
    )
}

fn millions(v: &Value) -> String {
    finite_f64(v).map_or_else(|| UNKNOWN.to_owned(), |n| format!("{n:.1}M"))
}

fn text(v: &Value) -> &str {
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN)
}

fn age(v: &Value) -> String {
    finite_f64(v)
        .filter(|a| *a >= 0.0)
        .map_or_else(|| UNKNOWN.to_owned(), fmt_age_short)
}

/// One-line rendering of the `status` document.
pub fn status_text(doc: &Value) -> String {
    let level = doc["level"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut head = vec![
        level.map_or_else(|| format!("level={UNKNOWN}"), str::to_owned),
        format!("watcher={}", text(&doc["watcher"])),
    ];
    if let Some(health) = doc["health"].as_str() {
        head.push(format!("health={health}"));
    }
    head.push(format!("age={}", age(&doc["snapshot_age_s"])));
    head.push(format!(
        "wk={}/even{}",
        pct(&doc["weekly_pct"]),
        pct(&doc["weekly_elapsed_pct"])
    ));
    head.push(format!("left={}", millions(&doc["weekly_left_m"])));
    head.push(format!("reset={}", text(&doc["reset"])));
    head.push(format!("ses={}", pct(&doc["session_pct"])));
    head.push(format!("win={}", text(&doc["session_window"])));
    head.push(format!(
        "left={}/{}",
        millions(&doc["session_left_m"]),
        millions(&doc["session_budget_m"])
    ));
    if let Some(err) = doc["error"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        head.push(format!("err={err}"));
    }

    let mut parts = vec![head.join(" ")];
    let meters = doc["meters"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if meters.is_empty() {
        parts.push("meters=none".to_owned());
    }
    for m in meters {
        let name = m["name"].as_str().unwrap_or("Provider");
        let note = m["note"].as_str().map(str::trim).filter(|s| !s.is_empty());
        if m["live"].as_bool() != Some(true) {
            parts.push(format!("{name} off({})", note.unwrap_or(UNKNOWN)));
            continue;
        }
        let five = if m["five_hour_applicable"] == false {
            "n/a".to_owned()
        } else {
            pct(&m["five_hour"])
        };
        let mut cell = format!("{name} 5h={five} wk={}", pct(&m["week"]));
        if let Some(reset) = m["resets_at"].as_str() {
            cell.push_str(&format!(" r={reset}"));
        }
        if let Some(n) = note {
            cell.push_str(&format!(" ({n})"));
        }
        parts.push(cell);
    }
    parts.join(FIELD_SEP)
}

/// One-line rendering of the `pace` document (fail-closed documents included).
pub fn pace_text(doc: &Value) -> String {
    if doc["ok"].as_bool() != Some(true) {
        return format!("pace unavailable({})", text(&doc["error"]));
    }
    let rows = doc["providers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if rows.is_empty() {
        return "pace providers=none".to_owned();
    }
    rows.iter()
        .map(pace_row)
        .collect::<Vec<_>>()
        .join(FIELD_SEP)
}

fn pace_row(row: &Value) -> String {
    let name = row["display_name"].as_str().unwrap_or("Provider");
    let mut cell = if row["known"].as_bool() == Some(true) {
        let used = num(&row["used_pct"]);
        let upper = num(&row["upper_pct"]);
        let used_text = if used == upper {
            format!("{used}%")
        } else {
            format!("{used}/{upper}%")
        };
        let span = finite_f64(&row["reset_in_s"]).map_or_else(|| UNKNOWN.to_owned(), fmt_span);
        let gap =
            finite_f64(&row["gap_pts"]).map_or_else(|| UNKNOWN.to_owned(), |g| format!("{g:+.1}"));
        format!(
            "{name} {} wk{used_text} even{} gap{gap} band{} reset={}/{span} age={}",
            text(&row["state"]),
            pct(&row["even_pct"]),
            num(&row["band_pts"]),
            text(&row["reset_at"]),
            age(&row["age_s"]),
        )
    } else {
        let mut c = format!("{name} unknown({})", text(&row["reason"]));
        if finite_f64(&row["age_s"]).is_some() {
            c.push_str(&format!(" age={}", age(&row["age_s"])));
        }
        c
    };
    if row["five_hour_applicable"] == false {
        cell.push_str(" 5h=n/a");
    }
    if row["level"].as_str() == Some("hold") {
        cell.push_str(" HOLD");
    }
    if row["burn_mode"].as_bool() == Some(true) {
        cell.push_str(" BURN");
    }
    cell
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unknown_values_never_render_as_zero() {
        assert_eq!(pct(&Value::Null), "?");
        assert_eq!(pct(&json!("12")), "?");
        assert_eq!(millions(&Value::Null), "?");
        assert_eq!(age(&json!(-5)), "?");
        assert_eq!(pct(&json!(0)), "0%");
    }

    #[test]
    fn pace_unknown_row_without_age_omits_age() {
        let row = json!({
            "display_name": "Gemini", "known": false, "reason": "no_data",
            "level": "unknown", "age_s": null, "burn_mode": false
        });
        assert_eq!(pace_row(&row), "Gemini unknown(no_data)");
    }

    #[test]
    fn pace_hold_level_is_flagged() {
        let row = json!({
            "display_name": "Claude", "known": true, "state": "over", "level": "hold",
            "used_pct": 99.5, "upper_pct": 99.5, "even_pct": 50, "gap_pts": 49.5,
            "band_pts": 4.9, "reset_at": "2026-12-07T17:00Z", "reset_in_s": 3600,
            "age_s": 30, "burn_mode": true
        });
        assert_eq!(
            pace_row(&row),
            "Claude over wk99.5% even50% gap+49.5 band4.9 reset=2026-12-07T17:00Z/1h00m age=30s HOLD BURN"
        );
    }

    #[test]
    fn json_line_is_single_line_and_round_trips() {
        let doc = json!({"b": [1, {"z": null, "a": 2.5}], "a": "x y"});
        let line = json_line(&doc);
        assert_eq!(line, r#"{"a":"x y","b":[1,{"a":2.5,"z":null}]}"#);
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), doc);
    }

    #[test]
    fn json_line_is_pure_ascii_for_unicode_fields() {
        let doc = json!({
            "error": "Z\u{fc}rich \u{2014} fail",
            "snapshot_text": "Older \u{b7} 10m ago"
        });
        let line = json_line(&doc);
        assert!(line.is_ascii(), "non-ASCII byte in {line}");
        assert!(!line.contains('\n'));
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), doc);
    }
}
