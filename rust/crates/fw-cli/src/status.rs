//! `fleet-watch status [--json] [--check-health] [--skill-dir DIR] [--now ISO]`
//!
//! Reads `<skill-dir>/daemon/status.json` (and `<skill-dir>/daemon/claude_meter.json`)
//! without Python, Tkinter, or T3 Code, enforcing strict JSON and fail-closed health checks.

use std::path::Path;

use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use fw_core::pacing::quota::{codex_five_hour, quota_window, CodexFiveHour};
use serde_json::{json, Map, Value};

use crate::json_strict::{self, finite_f64};
use crate::path_safety::{self, ReadErrorKind};
use crate::redact;

pub const DASHBOARD_SCHEMA: u32 = 1;
pub const MAX_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MIN_SAVED_EPOCH: f64 = -62_135_596_800.0;
const MAX_SAVED_EPOCH: f64 = 253_402_300_799.0;
const CLAUDE_MAX_AGE_S: f64 = 1800.0;
const CONTAINER_MIN_AGE_S: f64 = 600.0;
const POLL_MIN_INTERVAL_S: f64 = 60.0;
const GEMINI_POLL_MIN_INTERVAL_S: f64 = 600.0;
const DEFAULT_INTERVAL_S: f64 = 120.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HealthState {
    Healthy,
    Degraded,
    Stale,
    Unknown,
}

impl HealthState {
    pub fn as_str(self) -> &'static str {
        match self {
            HealthState::Healthy => "healthy",
            HealthState::Degraded => "degraded",
            HealthState::Stale => "stale",
            HealthState::Unknown => "unknown",
        }
    }
}

pub struct StatusOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

pub fn parse_zoned_iso(raw: &str) -> Option<DateTime<FixedOffset>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let normalized = if let Some(prefix) = trimmed.strip_suffix('Z') {
        format!("{prefix}+00:00")
    } else if let Some(prefix) = trimmed.strip_suffix('z') {
        format!("{prefix}+00:00")
    } else {
        trimmed.to_owned()
    };
    DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .or_else(|| DateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S%.f%:z").ok())
        .or_else(|| DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%:z").ok())
        .or_else(|| DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M%:z").ok())
}

pub fn parse_flexible_iso(raw: &str) -> Option<DateTime<Utc>> {
    if let Some(dt) = parse_zoned_iso(raw) {
        return Some(dt.with_timezone(&Utc));
    }
    let trimmed = raw.trim();
    NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S%.f"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S"))
        .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S"))
        .ok()
        .map(|naive| Utc.from_utc_datetime(&naive))
}

pub(crate) fn epoch_from_value(v: &Value, require_zone: bool) -> Option<f64> {
    if let Some(x) = finite_f64(v) {
        let sec = if x.abs() > 1e11 { x / 1000.0 } else { x };
        return sec.is_finite().then_some(sec);
    }
    if let Value::String(s) = v {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(x) = trimmed.parse::<f64>() {
            if x.is_finite() {
                let sec = if x.abs() > 1e11 { x / 1000.0 } else { x };
                return sec.is_finite().then_some(sec);
            }
        }
        let dt_utc = if require_zone {
            parse_zoned_iso(trimmed).map(|d| d.with_timezone(&Utc))
        } else {
            parse_flexible_iso(trimmed)
        }?;
        let sec = dt_utc.timestamp() as f64 + (dt_utc.timestamp_subsec_nanos() as f64 / 1e9);
        return sec.is_finite().then_some(sec);
    }
    None
}

fn format_epoch_iso(epoch: Option<f64>) -> Option<String> {
    let ep = epoch?;
    if !(MIN_SAVED_EPOCH..=MAX_SAVED_EPOCH).contains(&ep) || !ep.is_finite() {
        return None;
    }
    let secs = ep.trunc() as i64;
    let nanos = ((ep - ep.trunc()) * 1e9).round() as i64;
    let (adj_secs, adj_nanos) = if nanos < 0 {
        (secs - 1, (nanos + 1_000_000_000) as u32)
    } else if nanos >= 1_000_000_000 {
        (secs + 1, (nanos - 1_000_000_000) as u32)
    } else {
        (secs, nanos as u32)
    };
    let dt = Utc.timestamp_opt(adj_secs, adj_nanos).single()?;
    if adj_nanos == 0 {
        Some(dt.format("%Y-%m-%dT%H:%M:%S+00:00").to_string())
    } else {
        Some(dt.to_rfc3339())
    }
}

pub fn fmt_age(seconds: Option<f64>) -> String {
    let Some(secs) = seconds else {
        return "?".to_owned();
    };
    if !secs.is_finite() {
        return "?".to_owned();
    }
    let s = secs.max(0.0) as u64;
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min", s / 60)
    } else {
        let total_min = s / 60;
        let h = total_min / 60;
        let m = total_min % 60;
        if m > 0 {
            format!("{h} h {m} min")
        } else {
            format!("{h} h")
        }
    }
}

fn status_age_s(status: &Map<String, Value>, now_utc: DateTime<Utc>) -> Option<f64> {
    let raw = status.get("updated_at")?.as_str()?;
    let dt = parse_flexible_iso(raw)?;
    let diff = now_utc.signed_duration_since(dt);
    let secs = diff.num_seconds() as f64 + (diff.subsec_nanos() as f64 / 1e9);
    secs.is_finite().then_some(secs)
}

pub fn snapshot_age_s(status: &Map<String, Value>, now_utc: DateTime<Utc>) -> Option<f64> {
    let raw = match status.get("snapshot_at") {
        Some(v) if !v.is_null() => v.as_str()?,
        _ => status.get("updated_at")?.as_str()?,
    };
    let dt = parse_flexible_iso(raw)?;
    let diff = now_utc.signed_duration_since(dt);
    let secs = diff.num_seconds() as f64 + (diff.subsec_nanos() as f64 / 1e9);
    secs.is_finite().then_some(secs)
}

pub fn watcher_state(status: Option<&Map<String, Value>>, now_utc: DateTime<Utc>) -> &'static str {
    let Some(st) = status else {
        return "unknown";
    };
    let Some(age) = status_age_s(st, now_utc) else {
        return "unknown";
    };
    if age < 0.0 {
        return "unknown";
    }
    let interval = st
        .get("interval_s")
        .and_then(finite_f64)
        .filter(|v| *v > 0.0)
        .unwrap_or(DEFAULT_INTERVAL_S);
    let limit = (3.0 * interval.min(600.0)).clamp(600.0, 1800.0);
    if age < limit {
        "running"
    } else {
        "not running"
    }
}

fn level_advice(level: &str) -> Option<&'static str> {
    match level {
        "OK" => Some("Plenty left."),
        "SLOW" => Some("Legacy status. Refresh the watcher."),
        "HOLD" => Some("Pause big tasks until the reset."),
        "STOP" => Some("You're at the limit. Wait for the reset."),
        _ => None,
    }
}

fn snapshot_text_and_advice(
    status: &Map<String, Value>,
    watcher: &str,
    snap_age: Option<f64>,
) -> (String, String) {
    let age_text = match snap_age {
        Some(age) if watcher != "unknown" && age >= 0.0 => {
            let formatted = fmt_age(Some(age));
            if watcher == "running" {
                format!("Watcher snapshot updated {formatted} ago")
            } else {
                format!("Older watcher snapshot · updated {formatted} ago")
            }
        }
        _ => "Watcher snapshot time unknown".to_owned(),
    };
    let adv = status
        .get("level")
        .and_then(Value::as_str)
        .and_then(level_advice);
    let advice = match adv {
        Some(text) if watcher == "running" => format!("Watcher alert level: {text}"),
        Some(text) => format!("Last recorded watcher advice (not current): {text}"),
        None => "Waiting for the watcher...".to_owned(),
    };
    (age_text, advice)
}

pub fn neutral_provider_display_name(source: &str) -> String {
    match source.to_ascii_lowercase().as_str() {
        "claude" | "anthropic" => "Claude".to_owned(),
        "codex" | "openai" => "Codex".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "antigravity_claude" => "Antigravity Claude".to_owned(),
        "openrouter" => "OpenRouter".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Provider".to_owned(),
            }
        }
    }
}

pub(crate) fn meter_fresh(
    entry: &Map<String, Value>,
    status: &Map<String, Value>,
    source: &str,
    now_epoch: f64,
) -> bool {
    if !now_epoch.is_finite() {
        return false;
    }
    let interval = status
        .get("interval_s")
        .and_then(finite_f64)
        .filter(|v| *v > 0.0)
        .unwrap_or(DEFAULT_INTERVAL_S);
    let tripled = interval * 3.0;
    if !tripled.is_finite() {
        return false;
    }
    let container_limit = CONTAINER_MIN_AGE_S.max(tripled);
    let limit = match source {
        "claude" => CLAUDE_MAX_AGE_S,
        "gemini" => 3.0 * interval.max(GEMINI_POLL_MIN_INTERVAL_S),
        _ => 3.0 * interval.max(POLL_MIN_INTERVAL_S),
    };
    let check_limit = if source == "gemini" {
        container_limit.max(limit)
    } else {
        container_limit
    };
    let ok = entry.get("ok").and_then(Value::as_bool) == Some(true);
    let stale = entry.get("stale").and_then(Value::as_bool) == Some(false);
    if !(ok && stale) {
        return false;
    }
    let stamp = entry.get("as_of").and_then(|v| epoch_from_value(v, false));
    let checked = entry.get("checked_at").and_then(|v| epoch_from_value(v, false));
    let container = status.get("updated_at").and_then(|v| epoch_from_value(v, false));
    let (Some(s), Some(c), Some(u)) = (stamp, checked, container) else {
        return false;
    };
    let within = |t: f64, lim: f64| {
        let d = now_epoch - t;
        d >= 0.0 && d <= lim
    };
    within(s, limit) && within(c, check_limit) && within(u, container_limit) && s <= c && c <= u
}

pub(crate) fn window_reset(win: &Map<String, Value>) -> Option<f64> {
    match win.get("resets_at_epoch") {
        Some(v) if !v.is_null() => epoch_from_value(v, false),
        _ => win.get("resets_at").and_then(|v| epoch_from_value(v, false)),
    }
}

pub(crate) fn window_value(win: &Map<String, Value>, now_epoch: f64) -> Option<f64> {
    if !now_epoch.is_finite() {
        return None;
    }
    let pct = win.get("pct").and_then(finite_f64)?;
    if !(0.0..=100.0).contains(&pct) {
        return None;
    }
    match win.get("reset_passed") {
        None | Some(Value::Bool(false)) => {}
        _ => return None,
    }
    let raw = match win.get("resets_at_epoch") {
        Some(v) if !v.is_null() => Some(v),
        _ => win.get("resets_at").filter(|v| !v.is_null()),
    };
    if let Some(r) = raw {
        let reset = epoch_from_value(r, false)?;
        if !(MIN_SAVED_EPOCH..=MAX_SAVED_EPOCH).contains(&reset) || reset <= now_epoch {
            return None;
        }
    }
    Some(pct)
}

fn first_window<'a>(entry: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    for key in keys {
        if let Some(Value::Object(win)) = entry.get(*key) {
            return Some(win);
        }
    }
    None
}

struct ClaudeWin {
    pct: Option<f64>,
    value: Option<f64>,
    reset: Option<f64>,
}

fn claude_windows(record: &Map<String, Value>, now_epoch: f64) -> (bool, ClaudeWin, ClaudeWin) {
    let observed = record.get("observed_at").and_then(|v| epoch_from_value(v, true));
    let written = record.get("written_at").and_then(|v| epoch_from_value(v, true));
    let current = match (observed, written) {
        (Some(o), Some(w)) => {
            now_epoch.is_finite() && o <= w && w <= now_epoch && (now_epoch - o) <= CLAUDE_MAX_AGE_S
        }
        _ => false,
    };
    let limits = record.get("rate_limits").and_then(Value::as_object);
    let eval = |key: &str| -> ClaudeWin {
        let raw = limits.and_then(|m| m.get(key)).and_then(Value::as_object);
        let Some(obj) = raw else {
            return ClaudeWin {
                pct: None,
                value: None,
                reset: None,
            };
        };
        let pct = obj.get("used_percentage").and_then(finite_f64);
        let raw_reset = obj.get("resets_at").filter(|v| !v.is_null());
        let mut reset = raw_reset.and_then(|v| epoch_from_value(v, true));
        if let Some(r) = reset {
            if !(MIN_SAVED_EPOCH..=MAX_SAVED_EPOCH).contains(&r) {
                reset = None;
            }
        }
        let usable = now_epoch.is_finite()
            && pct.is_some_and(|p| (0.0..=100.0).contains(&p))
            && !(raw_reset.is_some() && reset.is_none())
            && !reset.is_some_and(|r| r <= now_epoch);
        ClaudeWin {
            pct,
            value: if usable { pct } else { None },
            reset,
        }
    };
    (current, eval("five_hour"), eval("seven_day"))
}

fn limit_current(entry: &Map<String, Value>, pairs: &[(Option<f64>, Option<f64>)]) -> bool {
    if entry.get("limit_reached").and_then(Value::as_bool) != Some(true) {
        return false;
    }
    let full: Vec<Option<f64>> = pairs
        .iter()
        .filter(|(raw_pct, _)| raw_pct.unwrap_or(0.0) >= 100.0)
        .map(|(_, val)| *val)
        .collect();
    full.is_empty() || full.iter().any(Option::is_some)
}

fn meter_rows(
    status: &Map<String, Value>,
    now_epoch: f64,
    claude: Option<&Map<String, Value>>,
) -> Vec<Value> {
    let Some(Value::Object(meters)) = status.get("meters") else {
        return Vec::new();
    };
    let mut rows = Vec::with_capacity(meters.len());
    for (source, entry_val) in meters {
        let name = neutral_provider_display_name(source);
        let Some(entry) = entry_val.as_object() else {
            rows.push(json!({
                "as_of": Value::Null,
                "five_hour": Value::Null,
                "live": false,
                "name": name,
                "note": "not connected yet",
                "resets_at": Value::Null,
                "source": source,
                "week": Value::Null,
            }));
            continue;
        };

        let mut fresh = meter_fresh(entry, status, source, now_epoch);
        let five_hour = (source == "codex").then(|| codex_five_hour(entry));
        let weekly_only = fresh && five_hour == Some(CodexFiveHour::NotApplicable);
        let (five_pct, week_pct, five_raw_pct, week_raw_pct, resets_at) =
            if let (true, Some(claude_map)) = (source == "claude", claude) {
                let (current, five_w, week_w) = claude_windows(claude_map, now_epoch);
                fresh = fresh && current;
                let reset_iso = if five_w.value.is_some() {
                    format_epoch_iso(five_w.reset)
                } else {
                    None
                };
                (five_w.value, week_w.value, five_w.pct, week_w.pct, reset_iso)
            } else {
                let (five_obj, week_obj) = if source == "codex" {
                    (
                        quota_window(entry, 300.0).filter(|_| five_hour == Some(CodexFiveHour::Expected)),
                        quota_window(entry, 10080.0),
                    )
                } else {
                    (
                        first_window(entry, &["five_hour", "primary"]),
                        first_window(entry, &["seven_day", "weekly", "secondary"]),
                    )
                };
                let f_pct = five_obj.and_then(|w| window_value(w, now_epoch));
                let w_pct = week_obj.and_then(|w| window_value(w, now_epoch));
                let f_raw = five_obj.and_then(|w| w.get("pct")).and_then(finite_f64);
                let w_raw = week_obj.and_then(|w| w.get("pct")).and_then(finite_f64);
                let reset_iso = if weekly_only && w_pct.is_some() {
                    week_obj.and_then(window_reset).and_then(|e| format_epoch_iso(Some(e)))
                } else if f_pct.is_some() {
                    five_obj.and_then(window_reset).and_then(|e| format_epoch_iso(Some(e)))
                } else {
                    None
                };
                (f_pct, w_pct, f_raw, w_raw, reset_iso)
            };

        let live = fresh && (five_pct.is_some() || week_pct.is_some());
        let note = if live {
            if limit_current(entry, &[(five_raw_pct, five_pct), (week_raw_pct, week_pct)]) {
                "limit reached".to_owned()
            } else {
                String::new()
            }
        } else if fresh {
            "no current window".to_owned()
        } else {
            let last_seen = entry
                .get("last_ok")
                .and_then(Value::as_object)
                .and_then(|m| m.get("as_of"))
                .and_then(Value::as_str)
                .or_else(|| {
                    if entry.get("ok").and_then(Value::as_bool) == Some(true) {
                        entry.get("as_of").and_then(Value::as_str)
                    } else {
                        None
                    }
                })
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(seen) = last_seen {
                format!("last seen {}", redact::scrub(seen, None))
            } else {
                let err_raw = entry
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("not available");
                let scrubbed = redact::scrub(err_raw, None);
                scrubbed.chars().take(80).collect()
            }
        };

        let as_of = entry
            .get("as_of")
            .cloned()
            .filter(|v| !v.is_null())
            .map(|v| redact::scrub_json_value(&v, None))
            .unwrap_or(Value::Null);

        let mut row = json!({
            "as_of": as_of,
            "five_hour": five_pct,
            "live": live,
            "name": name,
            "note": note,
            "resets_at": resets_at,
            "source": source,
            "week": week_pct,
        });
        if weekly_only {
            row["five_hour_applicable"] = json!(false);
        }
        rows.push(row);
    }
    rows
}

pub fn classify_health(
    watcher: &str,
    snap_age: Option<f64>,
    error_text: Option<&str>,
) -> HealthState {
    if watcher == "not running" {
        return HealthState::Stale;
    }
    if watcher != "running" {
        return HealthState::Unknown;
    }
    if snap_age.is_none_or(|a| !a.is_finite() || a < 0.0) {
        return HealthState::Unknown;
    }
    if error_text.is_some_and(|e| !e.trim().is_empty()) {
        return HealthState::Degraded;
    }
    HealthState::Healthy
}

fn fmt_pct(v: Option<f64>) -> String {
    match v {
        Some(n) => format!("{n:.0}%"),
        None => "?".to_owned(),
    }
}

fn fmt_m(v: Option<f64>) -> String {
    match v {
        Some(n) => format!("{n:.1}M"),
        None => "?".to_owned(),
    }
}

fn render_status_text(snap: &Value, health: Option<HealthState>) -> String {
    let level = snap["level"].as_str().unwrap_or("?");
    let watcher = snap["watcher"].as_str().unwrap_or("unknown");
    let mut lines = vec![format!("Level: {level} | watcher {watcher}")];
    if let Some(h) = health {
        lines.push(format!("Health: {}", h.as_str()));
    }
    if let Some(st) = snap["snapshot_text"].as_str() {
        lines.push(st.to_owned());
    }
    if let Some(adv) = snap["advice"].as_str() {
        lines.push(adv.to_owned());
    }
    lines.push(format!(
        "Weekly: {} used (even pace {}), {} left, reset {}",
        fmt_pct(finite_f64(&snap["weekly_pct"])),
        fmt_pct(finite_f64(&snap["weekly_elapsed_pct"])),
        fmt_m(finite_f64(&snap["weekly_left_m"])),
        snap["reset"].as_str().unwrap_or("?"),
    ));
    lines.push(format!(
        "Session: {} in window {}, {} left of {}",
        fmt_pct(finite_f64(&snap["session_pct"])),
        snap["session_window"].as_str().unwrap_or("?"),
        fmt_m(finite_f64(&snap["session_left_m"])),
        fmt_m(finite_f64(&snap["session_budget_m"])),
    ));
    if let Some(err) = snap["error"].as_str() {
        if !err.trim().is_empty() {
            lines.push(format!("Problem: {err}"));
        }
    }
    if let Some(pl) = snap["pace_line"].as_str() {
        if !pl.trim().is_empty() {
            lines.push(pl.to_owned());
        }
    }

    let mut table: Vec<[String; 5]> = vec![[
        "Meter".to_owned(),
        "5h".to_owned(),
        "Week".to_owned(),
        "Resets".to_owned(),
        "Note".to_owned(),
    ]];
    if let Some(meters) = snap["meters"].as_array() {
        for r in meters {
            let base_name = r["name"].as_str().unwrap_or("Provider");
            let live = r["live"].as_bool().unwrap_or(false);
            let col0 = if live {
                base_name.to_owned()
            } else {
                format!("{base_name} (off)")
            };
            table.push([
                col0,
                if r["five_hour_applicable"] == false {
                    "n/a".to_owned()
                } else {
                    fmt_pct(finite_f64(&r["five_hour"]))
                },
                fmt_pct(finite_f64(&r["week"])),
                r["resets_at"].as_str().unwrap_or("").to_owned(),
                r["note"].as_str().unwrap_or("").to_owned(),
            ]);
        }
    }
    let mut widths = [0usize; 5];
    for row in &table {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }
    for row in &table {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            line.push_str(cell);
            if i + 1 < row.len() {
                for _ in cell.len()..widths[i] {
                    line.push(' ');
                }
            }
        }
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

fn fail_closed_status(
    _error_code: &str,
    now_iso: &str,
    check_health: bool,
) -> StatusOutcome {
    let mut obj = Map::new();
    obj.insert("schema".to_owned(), json!(DASHBOARD_SCHEMA));
    if check_health {
        obj.insert("schema_version".to_owned(), json!(DASHBOARD_SCHEMA));
        obj.insert("ok".to_owned(), json!(false));
        obj.insert("error_code".to_owned(), json!(_error_code));
    }
    obj.insert("demo".to_owned(), json!(false));
    obj.insert("now".to_owned(), json!(now_iso));
    obj.insert("watcher".to_owned(), json!("unknown"));
    if check_health {
        obj.insert("health".to_owned(), json!(HealthState::Unknown.as_str()));
    }
    obj.insert("snapshot_age_s".to_owned(), Value::Null);
    obj.insert("snapshot_text".to_owned(), json!("Watcher snapshot time unknown"));
    obj.insert("advice".to_owned(), json!("Waiting for the watcher..."));
    obj.insert("level".to_owned(), Value::Null);
    obj.insert("pace_line".to_owned(), Value::Null);
    obj.insert("session_window".to_owned(), Value::Null);
    obj.insert("reset".to_owned(), Value::Null);
    obj.insert("error".to_owned(), Value::Null);
    obj.insert("weekly_pct".to_owned(), Value::Null);
    obj.insert("weekly_elapsed_pct".to_owned(), Value::Null);
    obj.insert("weekly_left_m".to_owned(), Value::Null);
    obj.insert("session_pct".to_owned(), Value::Null);
    obj.insert("session_left_m".to_owned(), Value::Null);
    obj.insert("session_budget_m".to_owned(), Value::Null);
    obj.insert("meters".to_owned(), json!([]));

    let val = Value::Object(obj);
    let text = render_status_text(&val, check_health.then_some(HealthState::Unknown));
    StatusOutcome {
        exit_code: if check_health { crate::EXIT_RUNTIME } else { 0 },
        json_output: val,
        text_output: text,
    }
}

pub fn run_status(
    skill_dir: &Path,
    now_fixed: DateTime<FixedOffset>,
    check_health: bool,
) -> StatusOutcome {
    let now_iso = now_fixed.to_rfc3339();
    let now_utc = now_fixed.with_timezone(&Utc);
    let now_epoch = now_utc.timestamp() as f64 + (now_utc.timestamp_subsec_nanos() as f64 / 1e9);

    let safe_root = match path_safety::prepare_safe_path(skill_dir, true) {
        Ok((root, true)) => root,
        Ok((_, false)) | Err(ReadErrorKind::Missing) => {
            return fail_closed_status("skill_dir_missing", &now_iso, check_health);
        }
        Err(ReadErrorKind::UnsafePath) => {
            return fail_closed_status("skill_dir_unsafe_path", &now_iso, check_health);
        }
        Err(_) => {
            return fail_closed_status("skill_dir_unreadable", &now_iso, check_health);
        }
    };

    let status_path = safe_root.join("daemon").join("status.json");
    let raw_status = match path_safety::read_bytes_safe(&status_path, Some(&safe_root), MAX_SOURCE_BYTES) {
        Ok(bytes) => bytes,
        Err(ReadErrorKind::Missing) => {
            return fail_closed_status("status_missing", &now_iso, check_health);
        }
        Err(ReadErrorKind::UnsafePath) => {
            return fail_closed_status("status_unsafe_path", &now_iso, check_health);
        }
        Err(ReadErrorKind::TooLarge) => {
            return fail_closed_status("status_too_large", &now_iso, check_health);
        }
        Err(_) => {
            return fail_closed_status("status_unreadable", &now_iso, check_health);
        }
    };

    let status_map = match json_strict::parse_object_strict(&raw_status) {
        Ok(map) => map,
        Err(_) => {
            return fail_closed_status("status_malformed", &now_iso, check_health);
        }
    };

    // Read claude_meter.json when present; missing or damaged defaults to empty object
    // (matches gui/snapshot.py read_dashboard fail-closed semantics).
    let claude_path = safe_root.join("daemon").join("claude_meter.json");
    let claude_map = match path_safety::read_bytes_safe(&claude_path, Some(&safe_root), MAX_SOURCE_BYTES) {
        Ok(bytes) => json_strict::parse_object_strict(&bytes).unwrap_or_default(),
        Err(_) => Map::new(),
    };

    let watcher = watcher_state(Some(&status_map), now_utc);
    let snap_age = snapshot_age_s(&status_map, now_utc).filter(|a| *a >= 0.0);
    let (snapshot_text, advice) = snapshot_text_and_advice(&status_map, watcher, snap_age);
    let meters = meter_rows(&status_map, now_epoch, Some(&claude_map));

    let text_field = |k: &str| -> Value {
        status_map
            .get(k)
            .and_then(Value::as_str)
            .map(|s| Value::String(redact::scrub(s, None)))
            .unwrap_or(Value::Null)
    };
    let num_field = |k: &str| -> Value {
        status_map
            .get(k)
            .and_then(finite_f64)
            .map(|n| json!(n))
            .unwrap_or(Value::Null)
    };

    let error_val = text_field("error");
    let health = classify_health(watcher, snap_age, error_val.as_str());
    let mut out = Map::new();
    out.insert("schema".to_owned(), json!(DASHBOARD_SCHEMA));
    if check_health {
        out.insert("schema_version".to_owned(), json!(DASHBOARD_SCHEMA));
        out.insert("ok".to_owned(), json!(health == HealthState::Healthy));
    }
    out.insert("demo".to_owned(), json!(false));
    out.insert("now".to_owned(), json!(now_iso));
    out.insert("watcher".to_owned(), json!(watcher));
    if check_health {
        out.insert("health".to_owned(), json!(health.as_str()));
    }
    out.insert(
        "snapshot_age_s".to_owned(),
        snap_age.map(|a| json!(a)).unwrap_or(Value::Null),
    );
    out.insert("snapshot_text".to_owned(), json!(snapshot_text));
    out.insert("advice".to_owned(), json!(advice));
    out.insert("level".to_owned(), text_field("level"));
    out.insert("pace_line".to_owned(), text_field("pace_line"));
    out.insert("session_window".to_owned(), text_field("session_window"));
    out.insert("reset".to_owned(), text_field("reset"));
    out.insert("error".to_owned(), error_val);
    out.insert("weekly_pct".to_owned(), num_field("weekly_pct"));
    out.insert("weekly_elapsed_pct".to_owned(), num_field("weekly_elapsed_pct"));
    out.insert("weekly_left_m".to_owned(), num_field("weekly_left_m"));
    out.insert("session_pct".to_owned(), num_field("session_pct"));
    out.insert("session_left_m".to_owned(), num_field("session_left_m"));
    out.insert("session_budget_m".to_owned(), num_field("session_budget_m"));
    out.insert("meters".to_owned(), Value::Array(meters));

    let val = Value::Object(out);
    let text = render_status_text(&val, check_health.then_some(health));
    let exit_code = if check_health && health != HealthState::Healthy {
        crate::EXIT_RUNTIME
    } else {
        0
    };
    StatusOutcome {
        exit_code,
        json_output: val,
        text_output: text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_classification_states() {
        assert_eq!(classify_health("running", Some(10.0), None), HealthState::Healthy);
        assert_eq!(classify_health("running", Some(10.0), Some("   ")), HealthState::Healthy);
        assert_eq!(
            classify_health("running", Some(10.0), Some("meter error")),
            HealthState::Degraded
        );
        assert_eq!(classify_health("not running", Some(900.0), None), HealthState::Stale);
        assert_eq!(classify_health("unknown", None, None), HealthState::Unknown);
        assert_eq!(classify_health("running", None, None), HealthState::Unknown);
    }

    #[test]
    fn neutral_names_never_contain_personal_labels() {
        for src in ["claude", "codex", "gemini", "openai", "anthropic", "antigravity_claude"] {
            let name = neutral_provider_display_name(src).to_ascii_lowercase();
            assert!(!name.contains("ariel"));
            assert!(!name.contains("neon"));
            assert!(!name.contains("mai"));
        }
    }
}
