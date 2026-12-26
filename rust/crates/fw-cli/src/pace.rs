//! `fleet-watch pace [--json] [--skill-dir DIR] [--now ISO]`
//!
//! Pure advisory pacing calculation over daemon balance input, falling back to saved live meters only when absent.
//! Implements `usage_pacing_policy.pacing` + `usage_balance_reminder.pace_reading`
//! with strictly commercial-neutral provider labels and fail-closed validation.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use caseless::default_case_fold_str;
use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use fw_core::pacing::quota::{
    codex_five_hour, has_valid_plan_windows, quota_window, CodexFiveHour, WINDOWS,
};
use serde_json::{json, Map, Value};

use crate::json_strict::{self, finite_f64};
use crate::path_safety::{self, ReadErrorKind};
use crate::status::{self, neutral_provider_display_name};

pub const PACE_SCHEMA_VERSION: u32 = 1;
const MAX_BALANCE_BYTES: usize = 64 * 1024;
const MAX_CONFIG_BYTES: usize = 4 * 1024 * 1024;
const MAX_AGE_CAP_S: f64 = 1800.0;
const DEFAULT_AGE_S: f64 = 1800.0;
const FUTURE_SLACK_S: f64 = 60.0;
const RESERVE_CEILING: f64 = 99.0;
const SPEND_SHARE: f64 = 0.10;
const SPEND_FLOOR_PP: f64 = 1.0;

pub struct PaceOutcome {
    pub exit_code: i32,
    pub json_output: Value,
    pub text_output: String,
}

#[derive(Debug, Clone)]
pub struct MeterEvaluation {
    pub level: &'static str,
    pub reset_at: Option<f64>,
    pub hours_to_reset: Option<f64>,
    pub remaining_to_reserve_pct: Option<f64>,
    pub allowance_pct_per_hour: Option<f64>,
    pub reason: Option<&'static str>,
}

fn identity_tuple(reading: &Map<String, Value>) -> Option<(String, String, String, String)> {
    let mut parts = Vec::with_capacity(4);
    for key in ["provider", "account", "meter", "window"] {
        let s = reading.get(key)?.as_str()?;
        if s.is_empty() || s != s.trim() {
            return None;
        }
        parts.push(default_case_fold_str(s));
    }
    Some((
        parts.remove(0),
        parts.remove(0),
        parts.remove(0),
        parts.remove(0),
    ))
}

/// Evaluate required meter observations per `usage_pacing_policy.pacing`.
pub fn evaluate_pacing(
    readings: &[Value],
    now: f64,
    max_age_seconds: f64,
) -> (&'static str, Vec<MeterEvaluation>) {
    if !now.is_finite() || !max_age_seconds.is_finite() || max_age_seconds < 0.0 || readings.is_empty() {
        return ("unknown", Vec::new());
    }
    let mut counts: HashMap<(String, String, String, String), usize> = HashMap::new();
    for r in readings {
        if let Some(obj) = r.as_object() {
            if let Some(id) = identity_tuple(obj) {
                *counts.entry(id).or_insert(0) += 1;
            }
        }
    }

    let mut results = Vec::with_capacity(readings.len());
    for r in readings {
        let Some(obj) = r.as_object() else {
            results.push(MeterEvaluation {
                level: "unknown",
                reset_at: None,
                hours_to_reset: None,
                remaining_to_reserve_pct: None,
                allowance_pct_per_hour: None,
                reason: Some("missing_meter"),
            });
            continue;
        };
        let id = identity_tuple(obj);
        if id.as_ref().is_none_or(|k| counts.get(k).copied().unwrap_or(0) > 1) {
            results.push(MeterEvaluation {
                level: "unknown",
                reset_at: None,
                hours_to_reset: None,
                remaining_to_reserve_pct: None,
                allowance_pct_per_hour: None,
                reason: Some("invalid_or_duplicate_identity"),
            });
            continue;
        }
        let pct = obj.get("usage_percent").and_then(finite_f64);
        let observed = obj.get("observed_at").and_then(finite_f64);
        let reset = obj.get("reset_at").and_then(finite_f64);
        let window = obj.get("window_minutes").and_then(finite_f64);
        let duration = window.map(|w| w * 60.0).filter(|d| d.is_finite());
        let seconds_left = reset.map(|res| res - now).filter(|s| s.is_finite());

        let state_ok = obj.get("usage_state").and_then(Value::as_str) == Some("known");
        let fresh_ok = obj.get("freshness").and_then(Value::as_str) == Some("fresh");

        let valid = state_ok
            && fresh_ok
            && pct.is_some_and(|p| (0.0..=100.0).contains(&p))
            && observed.is_some_and(|o| o <= now && (now - o) <= max_age_seconds)
            && seconds_left.is_some_and(|s| s > 0.0)
            && duration.is_some_and(|d| d > 0.0)
            && seconds_left.zip(duration).is_some_and(|(s, d)| s <= d + 60.0);

        if !valid {
            results.push(MeterEvaluation {
                level: "unknown",
                reset_at: None,
                hours_to_reset: None,
                remaining_to_reserve_pct: None,
                allowance_pct_per_hour: None,
                reason: Some("invalid_stale_missing_or_expired_reading"),
            });
            continue;
        }

        let p = pct.unwrap();
        let res = reset.unwrap();
        let secs = seconds_left.unwrap();
        let hours = secs / 3600.0;
        let remaining = (RESERVE_CEILING - p).max(0.0);
        let rate = if hours > 0.0 { remaining / hours } else { f64::NAN };
        if !rate.is_finite() {
            results.push(MeterEvaluation {
                level: "unknown",
                reset_at: None,
                hours_to_reset: None,
                remaining_to_reserve_pct: None,
                allowance_pct_per_hour: None,
                reason: Some("unrepresentable_rate"),
            });
        } else {
            results.push(MeterEvaluation {
                level: if p >= RESERVE_CEILING { "hold" } else { "normal" },
                reset_at: Some(res),
                hours_to_reset: Some(hours),
                remaining_to_reserve_pct: Some(remaining),
                allowance_pct_per_hour: Some(rate),
                reason: None,
            });
        }
    }

    let aggregate = if results.iter().any(|r| r.level == "hold") {
        "hold"
    } else if results.iter().any(|r| r.level == "unknown") {
        "unknown"
    } else {
        "normal"
    };
    (aggregate, results)
}

pub(crate) fn fmt_one_decimal_trimmed(value: f64) -> String {
    let s = format!("{value:.1}");
    s.strip_suffix(".0").unwrap_or(&s).to_owned()
}

pub(crate) fn fmt_age_short(seconds: f64) -> String {
    let secs = seconds.max(0.0) as u64;
    if secs < 90 {
        format!("{secs}s")
    } else {
        let mins = secs / 60;
        if mins < 120 {
            format!("{mins}m")
        } else {
            format!("{}h{:02}m", mins / 60, mins % 60)
        }
    }
}

pub(crate) fn fmt_span(seconds: f64) -> String {
    let mins = (seconds.max(0.0) as u64) / 60;
    let days = mins / (24 * 60);
    let rest = mins % (24 * 60);
    if days > 0 {
        format!("{days}d{:02}h", rest / 60)
    } else {
        format!("{}h{:02}m", rest / 60, rest % 60)
    }
}

fn round1(v: f64) -> f64 {
    let rounded = (v * 10.0).round() / 10.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn read_burn_providers(skill_root: &Path) -> BTreeSet<String> {
    let mut burning = BTreeSet::new();
    let cfg_path = skill_root.join("config.json");
    let Ok(bytes) = path_safety::read_bytes_safe(&cfg_path, Some(skill_root), MAX_CONFIG_BYTES) else {
        return burning;
    };
    let Ok(cfg) = json_strict::parse_object_strict(&bytes) else {
        return burning;
    };
    if let Some(Value::Object(legacy)) = cfg.get("burn_mode") {
        for (k, v) in legacy {
            if v.as_bool() == Some(true) {
                burning.insert(k.to_ascii_lowercase());
            }
        }
    }
    if let Some(Value::Object(providers)) = cfg.get("providers") {
        for (pid, entry) in providers {
            if let Some(obj) = entry.as_object() {
                if let Some(b) = obj.get("burn_mode").and_then(Value::as_bool) {
                    if b {
                        burning.insert(pid.to_ascii_lowercase());
                    } else {
                        burning.remove(&pid.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    burning
}

fn evaluate_candidate_row(
    provider: &str,
    candidate: Option<&Map<String, Value>>,
    now: f64,
    max_age: f64,
    burning: bool,
    live: bool,
) -> (Value, String, bool) {
    let display = neutral_provider_display_name(provider);
    let burn_suffix = if burning { " | BURN" } else { "" };

    let meters_arr = candidate
        .and_then(|cand| cand.get("meters"))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let Some(cand) = candidate.filter(|_| !meters_arr.is_empty()) else {
        let line = format!("{display}: unknown (no data){burn_suffix}");
        let row = json!({
            "provider": provider,
            "display_name": display,
            "known": false,
            "state": "unknown",
            "level": "unknown",
            "used_pct": Value::Null,
            "upper_pct": Value::Null,
            "even_pct": Value::Null,
            "gap_pts": Value::Null,
            "band_pts": Value::Null,
            "reset_at": Value::Null,
            "reset_in_s": Value::Null,
            "age_s": Value::Null,
            "burn_mode": burning,
            "reason": "no_data",
            "line": line,
        });
        return (row, line, false);
    };

    // Compute observed age for provider-matching meters.
    let mut ages = Vec::new();
    let mut matched_count = 0usize;
    for m in meters_arr {
        if let Some(obj) = m.as_object() {
            if obj.get("provider").and_then(Value::as_str) == Some(provider) {
                matched_count += 1;
                if let Some(obs) = obj.get("observed_at").and_then(finite_f64) {
                    if obs <= now && (now - obs).is_finite() {
                        ages.push(now - obs);
                    }
                }
            }
        }
    }
    let age_s = if matched_count > 0 && ages.len() == matched_count {
        ages.into_iter().reduce(f64::max)
    } else {
        None
    };

    let scope_complete = cand.get("scope_complete").and_then(Value::as_bool) == Some(true);
    // Older live meters can omit the plan, but a supplied applicability flag must be boolean.
    let plan_valid = if live && !cand.contains_key("plan") {
        cand.get("provider").and_then(Value::as_str) == Some(provider)
            && cand.get("five_hour_applicable").is_none_or(Value::is_boolean)
    } else {
        has_valid_plan_windows(cand, provider)
    };

    let (agg_level, evaluated) = if scope_complete && plan_valid {
        evaluate_pacing(meters_arr, now, max_age)
    } else {
        ("unknown", Vec::new())
    };

    let mut validated_windows = Vec::new();
    if agg_level != "unknown" && evaluated.len() == meters_arr.len() {
        let mut all_ok = true;
        for (reading, res) in meters_arr.iter().zip(evaluated.iter()) {
            let Some(obj) = reading.as_object() else {
                all_ok = false;
                break;
            };
            let used = obj.get("usage_percent").and_then(finite_f64);
            // Live observations have no task estimate. Never relax balance-file validation.
            let upper = if live {
                used
            } else {
                obj.get("usage_upper_pct").and_then(finite_f64)
            };
            let cost_ok = live
                || obj
                    .get("task_cost_upper_pct")
                    .and_then(finite_f64)
                    .is_some_and(|cost| cost > 0.0 && cost <= 100.0);
            let mins = obj.get("window_minutes").and_then(finite_f64);
            let fixed = obj.get("window_is_fixed").and_then(Value::as_bool) == Some(true);
            let reset_at = res.reset_at;
            let prov_ok = obj.get("provider").and_then(Value::as_str) == Some(provider);
            let (Some(u), Some(up), Some(m), Some(r)) = (used, upper, mins, reset_at) else {
                all_ok = false;
                break;
            };
            if !(prov_ok && fixed && 0.0 <= u && u <= up && up <= 100.0 && cost_ok && m > 0.0) {
                all_ok = false;
                break;
            }
            let duration = m * 60.0;
            let seconds_left = r - now;
            let offset = cand.get("deadline_offset_s").and_then(finite_f64).unwrap_or(0.0);
            if !(0.0..duration).contains(&offset) {
                all_ok = false;
                break;
            }
            let elapsed = ((duration - seconds_left) / (duration - offset)).clamp(0.0, 1.0);
            let even = RESERVE_CEILING * elapsed;
            validated_windows.push((u, up, m, even, r, (r - now).max(0.0)));
        }
        if !all_ok {
            validated_windows.clear();
        }
    }

    if validated_windows.is_empty() {
        let (reason_code, reason_label) = match age_s {
            Some(a) if a > max_age => ("stale", format!("stale, age {}", fmt_age_short(a))),
            Some(a) => ("incomplete_data", format!("incomplete data, age {}", fmt_age_short(a))),
            None => ("incomplete_data", "incomplete data".to_owned()),
        };
        let line = format!("{display}: unknown ({reason_label}){burn_suffix}");
        let row = json!({
            "provider": provider,
            "display_name": display,
            "known": false,
            "state": "unknown",
            "level": "unknown",
            "used_pct": Value::Null,
            "upper_pct": Value::Null,
            "even_pct": Value::Null,
            "gap_pts": Value::Null,
            "band_pts": Value::Null,
            "reset_at": Value::Null,
            "reset_in_s": Value::Null,
            "age_s": age_s,
            "burn_mode": burning,
            "reason": reason_code,
            "line": line,
        });
        return (row, line, false);
    }

    // Select longest window; first wins ties.
    let mut main = validated_windows[0];
    for w in validated_windows.iter().skip(1) {
        if w.2 > main.2 {
            main = *w;
        }
    }
    let (used, upper, _, even, reset_at, reset_in) = main;
    let reset_dt = match Utc.timestamp_opt(reset_at.trunc() as i64, 0).single() {
        Some(dt) => dt,
        None => {
            let line = format!("{display}: unknown (unrepresentable reset){burn_suffix}");
            let row = json!({
                "provider": provider,
                "display_name": display,
                "known": false,
                "state": "unknown",
                "level": "unknown",
                "used_pct": Value::Null,
                "upper_pct": Value::Null,
                "even_pct": Value::Null,
                "gap_pts": Value::Null,
                "band_pts": Value::Null,
                "reset_at": Value::Null,
                "reset_in_s": Value::Null,
                "age_s": age_s,
                "burn_mode": burning,
                "reason": "unrepresentable_reset",
                "line": line,
            });
            return (row, line, false);
        }
    };

    let left = (RESERVE_CEILING - even).max(0.0);
    let threshold = SPEND_FLOOR_PP.max(SPEND_SHARE * left);
    let under = even - upper;
    let over = used - even;
    let state = if under >= threshold {
        "under"
    } else if over > threshold {
        "over"
    } else {
        "even"
    };
    let gap = round1(used - even);
    let reset_text = reset_dt.format("%Y-%m-%dT%H:%MZ").to_string();
    let used_fmt = fmt_one_decimal_trimmed(used);
    let upper_fmt = fmt_one_decimal_trimmed(upper);
    let used_text = if upper_fmt != used_fmt {
        format!("{used_fmt}% (max {upper_fmt}%)")
    } else {
        format!("{used_fmt}%")
    };
    let age_val = age_s.unwrap_or(0.0);
    let weekly_only =
        provider == "openai" && cand.get("five_hour_applicable") == Some(&Value::Bool(false));
    let applicability = if weekly_only {
        " | five_hour=not_applicable"
    } else {
        ""
    };
    let line = format!(
        "{display}: wk {used_text} | even {}% | gap {:+.1} | {state}, band {} | reset {reset_text} ({}) | age {}{applicability}{burn_suffix}",
        fmt_one_decimal_trimmed(even),
        gap,
        fmt_one_decimal_trimmed(threshold),
        fmt_span(reset_in),
        fmt_age_short(age_val),
    );
    let mut row = json!({
        "provider": provider,
        "display_name": display,
        "known": true,
        "state": state,
        "level": agg_level,
        "used_pct": used,
        "upper_pct": upper,
        "even_pct": round1(even),
        "gap_pts": gap,
        "band_pts": round1(threshold),
        "reset_at": reset_text,
        "reset_in_s": reset_in,
        "age_s": age_val,
        "burn_mode": burning,
        "reason": Value::Null,
        "line": line,
    });
    if weekly_only {
        row["five_hour_applicable"] = json!(false);
    }
    (row, line, true)
}

fn fail_closed_pace(error_code: &str, now_iso: &str) -> PaceOutcome {
    let val = json!({
        "schema_version": PACE_SCHEMA_VERSION,
        "ok": false,
        "available": false,
        "now": now_iso,
        "error": error_code,
        "providers": [],
        "lines": [],
    });
    PaceOutcome {
        exit_code: 1,
        json_output: val,
        text_output: format!("Pace unavailable ({error_code})"),
    }
}

fn live_candidates(doc: &Map<String, Value>, now: f64) -> Vec<Value> {
    let Some(meters) = doc.get("meters").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    for (source, provider) in [
        ("claude", "anthropic"),
        ("gemini", "gemini"),
        ("codex", "openai"),
    ] {
        let Some(entry) = meters.get(source).and_then(Value::as_object) else {
            continue;
        };
        if !status::meter_fresh(entry, doc, source, now) {
            continue;
        }
        let Some(seen) = entry
            .get("as_of")
            .and_then(|v| status::epoch_from_value(v, false))
        else {
            continue;
        };
        let five_hour = (source == "codex").then(|| codex_five_hour(entry));
        let weekly_only = five_hour == Some(CodexFiveHour::NotApplicable);
        let expected = if weekly_only { &WINDOWS[1..] } else { &WINDOWS[..] };
        let mut readings = Vec::new();
        for &(slot, minutes) in expected {
            let window = if source == "claude" {
                let key = if slot == "weekly" { "seven_day" } else { slot };
                entry.get(key).and_then(Value::as_object)
                    .filter(|w| w.get("window_min").is_none_or(|v| finite_f64(v) == Some(minutes)))
            } else {
                quota_window(entry, minutes)
            };
            let Some(window) = window else { continue };
            let (Some(used), Some(reset)) = (
                status::window_value(window, now),
                status::window_reset(window),
            ) else {
                continue;
            };
            if reset - seen > minutes * 60.0 + FUTURE_SLACK_S {
                continue;
            }
            readings.push(json!({
                "provider": provider, "account": "local", "meter": source, "window": slot,
                "usage_state": "known", "freshness": "fresh", "observed_at": seen,
                "usage_percent": used, "reset_at": reset, "window_minutes": minutes,
                "window_is_fixed": true
            }));
        }
        if !readings.is_empty() {
            let complete = readings.len() == expected.len()
                && five_hour != Some(CodexFiveHour::Conflicting);
            let mut candidate = json!({
                "provider": provider, "scope_complete": complete, "meters": readings
            });
            if let Some(plan) = entry.get("plan_type") {
                candidate["plan"] = json!(plan.as_str().map(|p| p.trim().to_ascii_lowercase()));
            }
            if let Some(flag) = entry.get("five_hour_applicable").filter(|_| source == "codex") {
                candidate["five_hour_applicable"] = json!(flag.as_bool());
            }
            candidates.push(candidate);
        }
    }
    candidates
}

pub fn run_pace(skill_dir: &Path, now_fixed: DateTime<FixedOffset>) -> PaceOutcome {
    let now_iso = now_fixed.to_rfc3339();
    let now_utc = now_fixed.with_timezone(&Utc);
    let now_epoch = now_utc.timestamp() as f64 + (now_utc.timestamp_subsec_nanos() as f64 / 1e9);

    let safe_root = match path_safety::prepare_safe_path(skill_dir, true) {
        Ok((root, true)) => root,
        Ok((_, false)) | Err(ReadErrorKind::Missing) => {
            return fail_closed_pace("skill_dir_missing", &now_iso);
        }
        Err(ReadErrorKind::UnsafePath) => {
            return fail_closed_pace("skill_dir_unsafe_path", &now_iso);
        }
        Err(_) => {
            return fail_closed_pace("skill_dir_unreadable", &now_iso);
        }
    };

    let balance_path = safe_root.join("daemon").join("balance_input.json");
    let balance = path_safety::read_bytes_safe(&balance_path, Some(&safe_root), MAX_BALANCE_BYTES);
    let live = matches!(balance, Err(ReadErrorKind::Missing));
    let input = if live {
        let path = safe_root.join("daemon/status.json");
        path_safety::read_bytes_safe(&path, Some(&safe_root), status::MAX_SOURCE_BYTES)
    } else {
        balance
    };
    let raw = match input {
        Ok(b) => b,
        Err(ReadErrorKind::Missing) => return fail_closed_pace("pace_input_missing", &now_iso),
        Err(ReadErrorKind::UnsafePath) => return fail_closed_pace("pace_input_unsafe_path", &now_iso),
        Err(ReadErrorKind::TooLarge) => return fail_closed_pace("pace_input_too_large", &now_iso),
        Err(_) => return fail_closed_pace("pace_input_unreadable", &now_iso),
    };

    let mut doc = match json_strict::parse_object_strict(&raw) {
        Ok(m) => m,
        Err(_) => return fail_closed_pace("pace_input_malformed", &now_iso),
    };

    let (candidates, max_age) = if live {
        (live_candidates(&doc, now_epoch), DEFAULT_AGE_S)
    } else {
        let Some(written_at) = doc.get("written_at").and_then(finite_f64) else {
            return fail_closed_pace("pace_input_malformed", &now_iso);
        };
        if written_at < 0.0 {
            return fail_closed_pace("pace_input_malformed", &now_iso);
        }
        if written_at > now_epoch + FUTURE_SLACK_S {
            return fail_closed_pace("pace_input_future_dated", &now_iso);
        }

        let max_age = doc
            .get("max_age_seconds")
            .and_then(finite_f64)
            .filter(|v| *v > 0.0)
            .map(|v| v.min(MAX_AGE_CAP_S))
            .unwrap_or(DEFAULT_AGE_S);

        let candidates = match doc.remove("candidates") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        };
        (candidates, max_age)
    };
    let burning = read_burn_providers(&safe_root);

    // Map provider -> Option<&Map>: duplicate provider entries mark that provider conflicting (None).
    let mut by_provider: BTreeMap<String, Option<&Map<String, Value>>> = BTreeMap::new();
    for item in &candidates {
        if let Some(obj) = item.as_object() {
            if let Some(prov) = obj.get("provider").and_then(Value::as_str) {
                let key = prov.to_ascii_lowercase();
                by_provider
                    .entry(key)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(obj));
            }
        }
    }

    // Core commercial providers always reported in deterministic order, plus any additional configured providers.
    let mut order: Vec<String> = vec![
        "anthropic".to_owned(),
        "gemini".to_owned(),
        "openai".to_owned(),
    ];
    for prov in by_provider.keys() {
        if !order.contains(prov) {
            order.push(prov.clone());
        }
    }

    let mut rows = Vec::with_capacity(order.len());
    let mut lines = Vec::with_capacity(order.len());
    let mut any_known = false;

    for prov in &order {
        let cand_opt = by_provider.get(prov).copied().flatten();
        let (row, line, known) = evaluate_candidate_row(
            prov,
            cand_opt,
            now_epoch,
            max_age,
            burning.contains(prov),
            live,
        );
        any_known = any_known || known;
        rows.push(row);
        lines.push(line);
    }

    if live && !any_known {
        return fail_closed_pace("pace_no_usable_meters", &now_iso);
    }
    let text_output = lines.join("\n");
    let json_output = json!({
        "schema_version": PACE_SCHEMA_VERSION,
        "ok": true,
        "available": any_known,
        "now": now_iso,
        "providers": rows,
        "lines": lines,
    });

    PaceOutcome {
        exit_code: 0,
        json_output,
        text_output,
    }
}

#[cfg(test)]
mod quota_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_detects_duplicate_case_folded_identities() {
        let now = 1_795_155_900.0;
        let readings = vec![
            json!({
                "provider": "Anthropic", "account": "acct1", "meter": "m1", "window": "weekly",
                "usage_percent": 40.0, "usage_state": "known", "freshness": "fresh",
                "observed_at": now - 60.0, "reset_at": now + 3600.0, "window_minutes": 10080.0
            }),
            json!({
                "provider": "anthropic", "account": "ACCT1", "meter": "M1", "window": "WEEKLY",
                "usage_percent": 45.0, "usage_state": "known", "freshness": "fresh",
                "observed_at": now - 60.0, "reset_at": now + 3600.0, "window_minutes": 10080.0
            }),
        ];
        let (lvl, res) = evaluate_pacing(&readings, now, 1800.0);
        assert_eq!(lvl, "unknown");
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].reason, Some("invalid_or_duplicate_identity"));
    }

    #[test]
    fn pacing_hold_wins_over_normal() {
        let now = 1_795_155_900.0;
        let readings = vec![
            json!({
                "provider": "anthropic", "account": "a", "meter": "m", "window": "five_hour",
                "usage_percent": 99.0, "usage_state": "known", "freshness": "fresh",
                "observed_at": now - 60.0, "reset_at": now + 3600.0, "window_minutes": 300.0
            }),
            json!({
                "provider": "anthropic", "account": "a", "meter": "m", "window": "weekly",
                "usage_percent": 20.0, "usage_state": "known", "freshness": "fresh",
                "observed_at": now - 60.0, "reset_at": now + 86400.0, "window_minutes": 10080.0
            }),
        ];
        let (lvl, res) = evaluate_pacing(&readings, now, 1800.0);
        assert_eq!(lvl, "hold");
        assert_eq!(res[0].level, "hold");
        assert_eq!(res[0].remaining_to_reserve_pct, Some(0.0));
        assert_eq!(res[1].level, "normal");
    }
}
