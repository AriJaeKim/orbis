//! `pace_status` MCP tool: compact one-line-per-provider pacing check with commercial-neutral labels.

use crate::pacing::{
    evaluate_pacing, format_one_decimal_trimmed, format_span, json_finite, round_ties_even,
    PacingMeterInput, RESERVE_CEILING, SPEND_FLOOR_PP, SPEND_SHARE, WINDOWS,
};
use crate::sources::{read_json_object, resolve_skill_root, SourceState};
use crate::tools::team_gate::{burn_providers, load_config};
use crate::tools::{read_only_annotations, BadArguments, ToolOutput};
use jiff::Timestamp;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

const FILE_NAME: &str = "balance_input.json";
const MAX_AGE_CAP_S: f64 = 1800.0;
const DEFAULT_AGE_S: f64 = 1800.0;
const FUTURE_SLACK_S: f64 = 60.0;

struct ProviderRowSpec {
    label: &'static str,
    provider: &'static str,
    candidate_keys: &'static [&'static str],
}

const PRIMARY_ROWS: [ProviderRowSpec; 3] = [
    ProviderRowSpec {
        label: "claude",
        provider: "anthropic",
        candidate_keys: &["claude", "Claude", "anthropic"],
    },
    ProviderRowSpec {
        label: "gemini",
        provider: "gemini",
        candidate_keys: &["gemini", "Gemini"],
    },
    ProviderRowSpec {
        label: "codex",
        provider: "openai",
        candidate_keys: &["codex", "Codex", "openai"],
    },
];

const OPTIONAL_ROWS: [ProviderRowSpec; 1] = [ProviderRowSpec {
    label: "antigravity_claude",
    provider: "antigravity_claude",
    candidate_keys: &["antigravity_claude", "Antigravity Claude"],
}];

pub fn descriptor() -> Value {
    json!({
        "name": "pace_status",
        "description": "One line per provider with weekly usage, even-pace line, gap, reset, and data age. Stale or incomplete data is shown as unknown, never 0.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }
    })
}

fn plan_windows(
    provider: &str,
    plan: &str,
    five_hour: Option<bool>,
) -> Option<&'static [(&'static str, f64)]> {
    const WEEKLY_ONLY: &[(&str, f64)] = &[("weekly", fw_core::maximize_usage::WEEKLY_WINDOW_MINUTES)];
    match (provider, plan) {
        ("openai", "pro" | "prolite") if five_hour == Some(false) => Some(WEEKLY_ONLY),
        ("openai", _) if five_hour == Some(false) => None,
        ("openai", "prolite") if five_hour.is_none() => Some(WEEKLY_ONLY),
        ("anthropic", "pro" | "team-premium")
        | ("openai", "plus" | "pro")
        | ("gemini" | "antigravity_claude", "antigravity") => Some(&WINDOWS),
        _ => None,
    }
}

fn format_age(seconds: f64) -> String {
    let secs = seconds.max(0.0).floor() as u64;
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

fn has_valid_plan_windows(candidate: &Map<String, Value>, required_provider: &str) -> bool {
    if candidate.get("provider").and_then(Value::as_str) != Some(required_provider) {
        return false;
    }
    let Some(plan) = candidate.get("plan").and_then(Value::as_str) else {
        return false;
    };
    let five_hour = candidate.get("five_hour_applicable").and_then(Value::as_bool);
    let Some(expected) = plan_windows(required_provider, plan, five_hour) else {
        return false;
    };
    let Some(meters) = candidate.get("meters").and_then(Value::as_array) else {
        return false;
    };
    if meters.len() != expected.len() {
        return false;
    }
    let mut remaining: Vec<(&str, f64)> = expected.to_vec();
    for m in meters {
        let Some(obj) = m.as_object() else {
            return false;
        };
        if obj.get("provider").and_then(Value::as_str) != Some(required_provider) {
            return false;
        }
        if obj.get("window_is_fixed").and_then(Value::as_bool) != Some(true) {
            return false;
        }
        let Some(win) = obj.get("window").and_then(Value::as_str) else {
            return false;
        };
        let Some(mins) = json_finite(obj.get("window_minutes")) else {
            return false;
        };
        if let Some(pos) = remaining
            .iter()
            .position(|(w, d)| *w == win && (*d - mins).abs() < 1e-9)
        {
            remaining.remove(pos);
        } else {
            return false;
        }
    }
    remaining.is_empty()
}

struct PaceReading {
    state: &'static str,
    used: f64,
    even: f64,
    reset_in: f64,
    threshold: f64,
}

fn evaluate_pace_reading(
    candidate: &Map<String, Value>,
    now: f64,
    max_age_s: f64,
) -> Option<PaceReading> {
    if candidate.get("scope_complete").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let meters = candidate.get("meters").and_then(Value::as_array)?;
    if meters.is_empty() {
        return None;
    }

    let mut inputs = Vec::with_capacity(meters.len());
    for m in meters {
        let obj = m.as_object()?;
        inputs.push(PacingMeterInput {
            provider: obj.get("provider")?.as_str()?.to_owned(),
            account: obj.get("account")?.as_str()?.to_owned(),
            meter: obj.get("meter")?.as_str()?.to_owned(),
            window: obj.get("window")?.as_str()?.to_owned(),
            usage_state: obj.get("usage_state")?.as_str()?.to_owned(),
            freshness: obj.get("freshness")?.as_str()?.to_owned(),
            usage_percent: json_finite(obj.get("usage_percent")),
            observed_at: json_finite(obj.get("observed_at")),
            reset_at: json_finite(obj.get("reset_at")),
            window_minutes: json_finite(obj.get("window_minutes")),
        });
    }

    let evaluated = evaluate_pacing(&inputs, now, max_age_s);
    if evaluated.level == "unknown"
        || evaluated.meters.len() != meters.len()
        || evaluated.meters.iter().any(|r| r.level == "unknown")
    {
        return None;
    }

    let deadline_offset = json_finite(candidate.get("deadline_offset_s"))
        .filter(|v| *v >= 0.0)
        .unwrap_or(0.0);

    struct RowCalc {
        used: f64,
        upper: f64,
        minutes: f64,
        even: f64,
        reset_in: f64,
    }

    let mut calcs = Vec::with_capacity(meters.len());
    for (m, res) in meters.iter().zip(evaluated.meters.iter()) {
        let obj = m.as_object()?;
        let used = json_finite(obj.get("usage_percent"))?;
        let upper = json_finite(obj.get("usage_upper_pct"))?;
        let cost = json_finite(obj.get("task_cost_upper_pct"))?;
        let minutes = json_finite(obj.get("window_minutes"))?;
        if !(0.0 <= used && used <= upper && upper <= 100.0 && cost > 0.0 && cost <= 100.0) {
            return None;
        }
        if obj.get("window_is_fixed").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let duration = minutes * 60.0;
        if duration <= deadline_offset {
            return None;
        }
        let reset_at = res.reset_at?;
        let seconds_left = reset_at - now;
        let elapsed = ((duration - seconds_left) / (duration - deadline_offset)).clamp(0.0, 1.0);
        let even = RESERVE_CEILING * elapsed;
        calcs.push(RowCalc {
            used,
            upper,
            minutes,
            even,
            reset_in: seconds_left.max(0.0),
        });
    }

    let main = calcs
        .iter()
        .max_by(|a, b| a.minutes.total_cmp(&b.minutes))?;
    let left = (RESERVE_CEILING - main.even).max(0.0);
    let threshold = SPEND_FLOOR_PP.max(SPEND_SHARE * left);
    let under = main.even - main.upper;
    let over = main.used - main.even;
    let state = if under >= threshold {
        "under"
    } else if over > threshold {
        "over"
    } else {
        "even"
    };

    Some(PaceReading {
        state,
        used: main.used,
        even: main.even,
        reset_in: main.reset_in,
        threshold,
    })
}

fn format_reset_utc(reset_epoch: f64) -> Option<String> {
    if !reset_epoch.is_finite() {
        return None;
    }
    let whole = reset_epoch.trunc() as i64;
    let ts = Timestamp::from_second(whole).ok()?;
    let dt = jiff::tz::Offset::UTC.to_datetime(ts);
    Some(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}Z",
        dt.year(),
        dt.month(),
        dt.day(),
        dt.hour(),
        dt.minute()
    ))
}

fn render_line(
    spec: &ProviderRowSpec,
    candidate: Option<&Map<String, Value>>,
    now: f64,
    max_age: f64,
) -> (String, bool) {
    let head = format!("{}:", spec.label);
    let Some(cand) = candidate else {
        return (format!("{head} unknown (no data)"), false);
    };
    let meters: Vec<&Map<String, Value>> = cand
        .get("meters")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_object).collect())
        .unwrap_or_default();
    if meters.is_empty() {
        return (format!("{head} unknown (no data)"), false);
    }

    let seen: Vec<Option<f64>> = meters
        .iter()
        .filter(|m| m.get("provider").and_then(Value::as_str) == Some(spec.provider))
        .map(|m| json_finite(m.get("observed_at")))
        .collect();
    let ages: Vec<f64> = seen
        .iter()
        .filter_map(|t| (*t).filter(|v| *v <= now).map(|v| now - v))
        .filter(|a| a.is_finite())
        .collect();
    let age = if !ages.is_empty() && ages.len() == seen.len() {
        ages.into_iter().reduce(f64::max)
    } else {
        None
    };

    let got = if has_valid_plan_windows(cand, spec.provider) {
        evaluate_pace_reading(cand, now, max_age)
    } else {
        None
    };

    let Some(got) = got else {
        let Some(age_s) = age else {
            return (format!("{head} unknown (incomplete data)"), false);
        };
        let why = if age_s > max_age {
            "stale"
        } else {
            "incomplete data"
        };
        return (format!("{head} unknown ({why}, age {})", format_age(age_s)), false);
    };

    let main_meter = meters
        .iter()
        .max_by(|a, b| {
            let am = json_finite(a.get("window_minutes")).unwrap_or(0.0);
            let bm = json_finite(b.get("window_minutes")).unwrap_or(0.0);
            am.total_cmp(&bm)
        })
        .unwrap();

    let Some(reset_epoch) = json_finite(main_meter.get("reset_at")) else {
        return (format!("{head} unknown (unrepresentable reset)"), false);
    };
    let Some(reset_text) = format_reset_utc(reset_epoch) else {
        return (format!("{head} unknown (unrepresentable reset)"), false);
    };
    let Some(age_s) = age else {
        return (format!("{head} unknown (incomplete data)"), false);
    };

    let used_fmt = format_one_decimal_trimmed(got.used);
    let mut used_text = format!("{used_fmt}%");
    if let Some(upper) = json_finite(main_meter.get("usage_upper_pct")) {
        let upper_fmt = format_one_decimal_trimmed(upper);
        if upper_fmt != used_fmt {
            used_text.push_str(&format!(" (max {upper_fmt}%)"));
        }
    }

    let gap = round_ties_even(got.used - got.even, 1);
    let mut line = format!(
        "{head} wk {used_text} | even {}% | gap {:+.1} | {}, band {} | reset {reset_text} ({}) | age {}",
        format_one_decimal_trimmed(got.even),
        gap,
        got.state,
        format_one_decimal_trimmed(got.threshold),
        format_span(got.reset_in),
        format_age(age_s)
    );
    if spec.provider == "openai" && cand.get("five_hour_applicable") == Some(&Value::Bool(false)) {
        line.push_str(" | five_hour=not_applicable");
    }
    (line, true)
}

fn select_candidate<'a>(
    spec: &ProviderRowSpec,
    by_agent: &HashMap<&'a str, Option<&'a Map<String, Value>>>,
    by_provider: &HashMap<&'a str, Option<&'a Map<String, Value>>>,
) -> Option<&'a Map<String, Value>> {
    for &key in spec.candidate_keys {
        if let Some(entry) = by_agent.get(key) {
            return *entry;
        }
    }
    by_provider.get(spec.provider).copied().flatten()
}

/// Read only the daemon's bounded, typed projection. A missing or old tick
/// cannot turn the balance file itself into a launch recommendation.
fn burn_plans(doc: &Value, now: f64) -> Value {
    use fw_core::pacing::burn_plan::BurnPlan;
    const MAX_TICK_AGE_S: f64 = 60.0;
    let current = doc["observed_at"].as_f64()
        .is_some_and(|at| (0.0..=MAX_TICK_AGE_S).contains(&(now - at)));
    let mut result = json!({});
    for key in ["codex", "claude", "antigravity"] {
        let plan = current.then_some(&doc["summary"]["burn_plan"][key])
            .and_then(|p| serde_json::from_value::<BurnPlan>(p.clone()).ok())
            .filter(|p| p.state == fw_core::pacing::burn_plan::State::Hold || p.fresh_epoch(now))
            .unwrap_or_else(|| BurnPlan::hold("no_current_plan"));
        result[key] = json!(plan);
    }
    result
}

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    if !args.is_empty() {
        return Err(BadArguments("pace_status has no arguments".to_owned()));
    }

    let mut tick = None;
    let (doc_opt, mut reason): (Option<Value>, Option<&'static str>) = match resolve_skill_root(skill_dir) {
        None => (None, Some("unreadable")),
        Some(root) => {
            let saved = read_json_object(&root.join("daemon/slot_refill.json"), Some(&root));
            if saved.state == SourceState::Ok {
                tick = saved.value;
            }
            let read = read_json_object(&root.join("daemon").join(FILE_NAME), Some(&root));
            if read.state == SourceState::Ok {
                (read.value, None)
            } else {
                (None, Some(read.state.as_str()))
            }
        }
    };

    let mut max_age = DEFAULT_AGE_S;
    let mut doc_map: Option<&Map<String, Value>> = doc_opt.as_ref().and_then(Value::as_object);
    if let Some(map) = doc_map {
        if let Some(asked) = json_finite(map.get("max_age_seconds")) {
            if asked > 0.0 {
                max_age = asked.min(MAX_AGE_CAP_S);
            }
        }
        match json_finite(map.get("written_at")) {
            None => {
                doc_map = None;
                reason = Some("malformed");
            }
            Some(w) if w < 0.0 => {
                doc_map = None;
                reason = Some("malformed");
            }
            Some(w) if w > now + FUTURE_SLACK_S => {
                doc_map = None;
                reason = Some("future_dated");
            }
            Some(_) => {}
        }
    }

    let mut by_agent: HashMap<&str, Option<&Map<String, Value>>> = HashMap::new();
    let mut by_provider: HashMap<&str, Option<&Map<String, Value>>> = HashMap::new();
    let mut present_providers: HashSet<&str> = HashSet::new();

    if let Some(cands) = doc_map
        .and_then(|d| d.get("candidates"))
        .and_then(Value::as_array)
    {
        for c in cands {
            let Some(obj) = c.as_object() else {
                continue;
            };
            if let Some(agent) = obj.get("agent").and_then(Value::as_str) {
                by_agent
                    .entry(agent)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(obj));
            }
            if let Some(prov) = obj.get("provider").and_then(Value::as_str) {
                present_providers.insert(prov);
                by_provider
                    .entry(prov)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(obj));
            }
        }
    }

    let (config, _) = load_config(skill_dir);
    let burning = burn_providers(&config);

    let mut lines = Vec::new();
    let mut known = false;

    for spec in &PRIMARY_ROWS {
        let (mut text, ok) = if let Some(why) = reason {
            let display_why = if why == "missing" { "no data" } else { why };
            (format!("{}: unknown ({display_why})", spec.label), false)
        } else {
            let cand = select_candidate(spec, &by_agent, &by_provider);
            render_line(spec, cand, now, max_age)
        };
        if burning.contains(spec.provider) {
            text.push_str(" | BURN");
        }
        lines.push(Value::String(text));
        known = known || ok;
    }

    if reason.is_none() {
        for spec in &OPTIONAL_ROWS {
            let present = spec.candidate_keys.iter().any(|k| by_agent.contains_key(k))
                || present_providers.contains(spec.provider);
            if present {
                let cand = select_candidate(spec, &by_agent, &by_provider);
                let (mut text, ok) = render_line(spec, cand, now, max_age);
                if burning.contains(spec.provider) {
                    text.push_str(" | BURN");
                }
                lines.push(Value::String(text));
                known = known || ok;
            }
        }
    }

    Ok(ToolOutput {
        payload: json!({
            "available": known,
            "burn_plan": burn_plans(tick.as_ref().unwrap_or(&Value::Null), now),
            "lines": lines
        }),
        is_error: !known,
    })
}

#[test]
fn pace_status_burn_plan_round_trip_requires_current_tick() {
    use fw_core::pacing::burn_plan::{BurnPlan, State};
    let plan = BurnPlan {
        observed_at: Some("2026-01-01T00:00:00Z".parse().unwrap()),
        effective_reset_at: Some("2026-01-01T01:00:00Z".parse().unwrap()),
        meter_reset_at: Some("2026-01-01T01:00:00Z".parse().unwrap()),
        state: State::Burn,
        new_admissions: 1,
        ..Default::default()
    };
    let now = plan.observed_at.unwrap().timestamp() as f64;
    let tick = json!({"observed_at":now,"summary":{"burn_plan":{"codex":plan}}});
    let plans = burn_plans(&tick, now);
    assert_eq!(serde_json::from_value::<BurnPlan>(plans["codex"].clone()).unwrap(), plan);
    assert_eq!(plans["claude"]["state"], "hold");
    assert_eq!(burn_plans(&tick, now + 61.0)["codex"]["state"], "hold");
}

#[test]
fn pace_status_preserves_current_hold_reasons_without_meter_timestamps() {
    use fw_core::pacing::burn_plan::BurnPlan;
    for reason in ["weekly_cap", "five_hour_cap", "deadline_passed"] {
        let plan = BurnPlan::hold(reason);
        let tick = json!({"observed_at":100.,"summary":{"burn_plan":{"codex":plan}}});
        assert_eq!(burn_plans(&tick, 101.)["codex"], json!(plan));
        assert_eq!(burn_plans(&tick, 161.)["codex"], json!(BurnPlan::hold("no_current_plan")));
    }
}
