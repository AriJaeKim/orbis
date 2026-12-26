//! `usage_status` MCP tool: allowlisted read-only saved provider usage view.

use crate::pacing::{
    evaluate_pacing, json_finite, json_num_in, meter_pace, parse_epoch, round_ties_even,
    window_minutes, PacingMeterInput, PACE_UNDER_BY, PROVIDERS, WINDOWS,
};
use crate::sources::{snapshot_daemon_sources, SourceState};
use crate::tools::team_gate::{burn_providers, load_config};
use crate::tools::{parse_fields, project_payload, read_only_annotations, BadArguments, ToolOutput};
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::path::Path;

const LABEL_SCOPE: &str = "local-scope";
const NOT_APPLICABLE: &str = "not_applicable";
const BRIEF_FIELDS: [&str; 1] = ["windows"];
const ALLOWED_GEMINI_REASONS: [&str; 13] = [
    "ok",
    "account_not_configured",
    "rpc_failed",
    "language_server_unavailable",
    "account_mismatch",
    "discovery_failed",
    "missing_buckets",
    "cli_not_slash_command",
    "no_account_quota",
    "cli_timeout",
    "cli_failed",
    "cli_output_overflow",
    "cli_pending",
];

pub fn descriptor() -> Value {
    json!({
        "name": "usage_status",
        "description": "Saved Claude, Codex, Gemini, and Antigravity Claude usage by window with reset, freshness, and advisory pace (elapsed_pct, gap_pts, level). Unknown is null or \"unknown\", never 0.",
        "annotations": read_only_annotations(),
        "inputSchema": {
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "provider": {
                    "type": "string",
                    "enum": ["anthropic", "openai", "gemini", "antigravity_claude", "all"]
                },
                "window": {
                    "type": "string",
                    "enum": ["five_hour", "weekly", "all"]
                },
                "fields": {
                    "type": "string",
                    "maxLength": 1024,
                    "description": "Top-level keys; available and reason are included."
                },
                "brief": {
                    "type": "boolean",
                    "description": "Use brief keys; excludes fields."
                },
                "verbose": {"type": "boolean", "description": "Full window details."},
                "compact": {
                    "type": "boolean",
                    "description": "1-line/window summary."
                }
            }
        }
    })
}

fn status_age_limit(status: &Map<String, Value>) -> Option<f64> {
    let raw = json_finite(status.get("interval_s"));
    let interval = match raw {
        Some(v) if v > 0.0 => v,
        _ => 120.0,
    };
    let tripled = 3.0 * interval;
    if !tripled.is_finite() {
        return None;
    }
    Some(600.0f64.max(tripled))
}

fn heartbeat(status: Option<&Map<String, Value>>, now: f64) -> &'static str {
    let Some(st) = status else {
        return "unknown";
    };
    let Some(limit) = status_age_limit(st) else {
        return "unknown";
    };
    let Some(updated) = parse_epoch(st.get("updated_at")) else {
        return "unknown";
    };
    if updated > now {
        "future_dated"
    } else if now - updated <= limit {
        "fresh"
    } else {
        "stale"
    }
}

fn is_fresh(value: Option<f64>, now: f64, limit: f64) -> bool {
    match value {
        Some(t) => t.is_finite() && (now - t) >= 0.0 && (now - t) <= limit,
        None => false,
    }
}

fn meter_current(
    entry: Option<&Map<String, Value>>,
    status: &Map<String, Value>,
    provider: &str,
    now: f64,
    limit: f64,
    container_limit: f64,
) -> bool {
    let Some(e) = entry else {
        return false;
    };
    let ok = e.get("ok").and_then(Value::as_bool) == Some(true);
    let stale = e.get("stale").and_then(Value::as_bool) == Some(false);
    let stamp = fw_core::pacing::meter_observation_s(status, e, provider, now, |v| parse_epoch(Some(v)));
    let checked = parse_epoch(e.get("checked_at"));
    let container = parse_epoch(status.get("updated_at"));
    match (stamp, checked, container) {
        (Some(s), Some(c), Some(k)) => {
            ok && stale
                && is_fresh(Some(s), now, limit)
                && is_fresh(Some(c), now, container_limit)
                && is_fresh(Some(k), now, container_limit)
                && s <= c
                && c <= k
        }
        _ => false,
    }
}

fn claude_observations(
    claude: Option<&Map<String, Value>>,
    now: f64,
    max_age: f64,
    claude_current: bool,
) -> Vec<PacingMeterInput> {
    let limits = claude
        .and_then(|c| c.get("rate_limits"))
        .and_then(Value::as_object);
    let observed = parse_epoch(claude.and_then(|c| c.get("observed_at")));
    let received = parse_epoch(claude.and_then(|c| c.get("written_at")));

    [("five_hour", "five_hour", 300.0), ("seven_day", "weekly", 10080.0)]
        .into_iter()
        .map(|(raw_key, window, duration)| {
            let raw = limits.and_then(|l| l.get(raw_key)).and_then(Value::as_object);
            let pct = json_num_in(raw.and_then(|r| r.get("used_percentage")), Some(0.0), Some(100.0));
            let reset_val = raw.and_then(|r| r.get("resets_at"));
            let reset = parse_epoch(reset_val);
            let bad_reset = reset_val.is_some() && !reset_val.unwrap().is_null() && reset.is_none();

            let mut freshness = match (observed, received) {
                (Some(obs), Some(rec)) if obs <= rec && rec <= now && !bad_reset => {
                    if reset.is_some_and(|r| r <= now) {
                        "expired"
                    } else if now - obs > max_age {
                        "stale"
                    } else {
                        "fresh"
                    }
                }
                _ => "unknown",
            };
            if !claude_current {
                freshness = "unknown";
            }

            PacingMeterInput {
                provider: "anthropic".to_owned(),
                account: LABEL_SCOPE.to_owned(),
                meter: "claude".to_owned(),
                window: window.to_owned(),
                usage_state: if pct.is_some() { "known" } else { "unknown" }.to_owned(),
                freshness: freshness.to_owned(),
                usage_percent: pct,
                observed_at: observed,
                reset_at: reset,
                window_minutes: Some(duration),
            }
        })
        .collect()
}

fn quota_rows(
    entry: Option<&Map<String, Value>>,
    now: f64,
    current: bool,
    provider: &str,
    meter: &str,
) -> Vec<PacingMeterInput> {
    let observed = parse_epoch(entry.and_then(|e| e.get("as_of")));
    WINDOWS
        .into_iter()
        .map(|(window, duration)| {
            let candidates: Vec<&Map<String, Value>> = ["primary", "secondary"]
                .into_iter()
                .filter_map(|k| entry.and_then(|e| e.get(k)).and_then(Value::as_object))
                .filter(|obj| json_finite(obj.get("window_min")) == Some(duration))
                .collect();
            let raw = if candidates.len() == 1 {
                Some(candidates[0])
            } else {
                None
            };
            let pct = json_num_in(raw.and_then(|r| r.get("pct")), Some(0.0), Some(100.0));
            let reset_val = raw.and_then(|r| {
                r.get("resets_at_epoch")
                    .filter(|v| !v.is_null())
                    .or_else(|| r.get("resets_at"))
            });
            let reset = parse_epoch(reset_val);
            let reset_passed_val = raw.and_then(|r| r.get("reset_passed"));
            let (reset_passed, reset_passed_bad) = match reset_passed_val {
                None => (false, false),
                Some(Value::Bool(b)) => (*b, false),
                Some(_) => (false, true),
            };
            let expired = reset_passed || reset.is_some_and(|r| r <= now);
            let mut malformed = reset_passed_bad
                || (reset_val.is_some() && !reset_val.unwrap().is_null() && reset.is_none());
            if provider == "gemini" || provider == "antigravity_claude" {
                malformed = malformed
                    || match (reset, observed) {
                        (Some(r), Some(o)) => (r - o) > duration * 60.0 + 60.0,
                        _ => true,
                    };
            }
            // An absent window alone is never evidence of a weekly-only plan.
            let says_not_applicable = provider == "openai"
                && window == "five_hour"
                && entry.is_some_and(|e| e.get("five_hour_applicable") == Some(&Value::Bool(false)));
            let contradictory_not_applicable = says_not_applicable
                && (!candidates.is_empty()
                    || entry.is_some_and(|e| !e.get("five_hour").is_none_or(Value::is_null)));
            let weekly_only = current && says_not_applicable && !contradictory_not_applicable;
            let (pct, observed, reset) = if contradictory_not_applicable {
                (None, None, None)
            } else {
                (pct, observed, reset)
            };
            let freshness = if weekly_only {
                NOT_APPLICABLE
            } else if current && !expired && !malformed && !contradictory_not_applicable {
                "fresh"
            } else {
                "unknown"
            };
            PacingMeterInput {
                provider: provider.to_owned(),
                account: LABEL_SCOPE.to_owned(),
                meter: meter.to_owned(),
                window: window.to_owned(),
                usage_state: if pct.is_some() { "known" } else { "unknown" }.to_owned(),
                freshness: freshness.to_owned(),
                usage_percent: pct,
                observed_at: observed,
                reset_at: reset,
                window_minutes: Some(duration),
            }
        })
        .collect()
}

fn map_source_label(label: &str) -> &'static str {
    match label {
        "saved Antigravity quota" => "local_antigravity_quota",
        "saved Antigravity Claude quota" => "local_antigravity_claude_quota",
        "saved Claude statusline" => "local_saved_claude_statusline",
        "saved Claude get_usage" => "local_saved_claude_get_usage",
        "saved Claude meter" => "local_saved_claude_meter",
        "saved host Codex meter" => "local_saved_host_codex",
        _ => "unknown",
    }
}

fn work_days_pace(status: Option<&Map<String, Value>>, now: f64) -> Value {
    let unknown = json!({
        "usage_percent": null,
        "elapsed_pct": null,
        "gap_pts": null,
        "level": "unknown",
        "daemon_level": "unknown"
    });
    let Some(st) = status else {
        return unknown;
    };
    if st.get("error").is_some_and(|v| !v.is_null()) {
        return unknown;
    }
    let written = parse_epoch(st.get("updated_at"));
    let seen = parse_epoch(st.get("snapshot_at").or_else(|| st.get("updated_at")));
    let limit = status_age_limit(st);
    let (Some(seen), Some(written), Some(limit)) = (seen, written, limit) else {
        return unknown;
    };
    if !(seen <= written && written <= now) || (now - seen) > limit {
        return unknown;
    }
    let Some(used) = json_num_in(st.get("weekly_pct"), Some(0.0), Some(100.0)) else {
        return unknown;
    };
    let Some(elapsed) = json_num_in(st.get("weekly_elapsed_pct"), Some(0.0), Some(100.0)) else {
        return unknown;
    };
    let reset = parse_epoch(st.get("reset"));
    let check = meter_pace(Some(used), Some(seen), reset, window_minutes("weekly"), now);
    if check.level == "unknown" {
        return unknown;
    }
    let gap = round_ties_even(used - elapsed, 1);
    let level = if gap > 0.0 {
        "over"
    } else if gap < -PACE_UNDER_BY {
        "under"
    } else {
        "on"
    };
    let daemon_level = match st.get("level").and_then(Value::as_str) {
        Some("OK") => "OK",
        Some("HOLD") => "HOLD",
        Some("STOP") => "STOP",
        _ => "unknown",
    };
    json!({
        "usage_percent": used,
        "elapsed_pct": elapsed,
        "gap_pts": gap,
        "level": level,
        "daemon_level": daemon_level
    })
}

fn provider_summary(rows: &[Value], provider: &str) -> Value {
    let mut levels: [(&str, &str); 2] = [("five_hour", "unknown"), ("weekly", "unknown")];
    for (idx, (window, _)) in WINDOWS.iter().enumerate() {
        let matches: Vec<&Value> = rows
            .iter()
            .filter(|r| {
                r.get("provider").and_then(Value::as_str) == Some(provider)
                    && r.get("window").and_then(Value::as_str) == Some(*window)
            })
            .collect();
        let lvl = if matches.len() == 1 {
            match matches[0].get("pacing").and_then(Value::as_str) {
                Some("normal") => "normal",
                Some("slow") => "slow",
                Some("hold") => "hold",
                Some(NOT_APPLICABLE) => NOT_APPLICABLE,
                _ => "unknown",
            }
        } else {
            "unknown"
        };
        levels[idx] = (*window, lvl);
    }
    let agg = ["hold", "unknown", "slow", "normal"]
        .into_iter()
        .find(|cand| levels.iter().any(|(_, l)| l == cand))
        .unwrap_or("unknown");
    let limiting: Vec<Value> = levels
        .iter()
        .filter(|(_, l)| *l == agg && (agg == "slow" || agg == "hold"))
        .map(|(w, _)| Value::String((*w).to_owned()))
        .collect();
    let unknown_windows: Vec<Value> = levels
        .iter()
        .filter(|(_, l)| *l == "unknown")
        .map(|(w, _)| Value::String((*w).to_owned()))
        .collect();
    json!({
        "provider": provider,
        "pacing": agg,
        "limiting_windows": limiting,
        "unknown_windows": unknown_windows
    })
}

/// Pure wire projection from raw `claude_meter.json` + `status.json` snapshots.
pub fn project_saved_status(
    claude: Option<&Value>,
    status: Option<&Value>,
    claude_state: SourceState,
    status_state: SourceState,
    now: f64,
    burning: &HashSet<String>,
) -> Value {
    let claude_map = claude.and_then(Value::as_object);
    let status_map = status.and_then(Value::as_object);
    let empty_map = Map::new();
    let st = status_map.unwrap_or(&empty_map);

    let raw_interval = json_finite(st.get("interval_s"));
    let interval = match raw_interval {
        Some(v) if v > 0.0 => v,
        _ => 120.0,
    };
    let invalid_interval = !(interval * 3.0).is_finite();
    let eff_interval = if invalid_interval { 0.0 } else { interval };
    let container_limit = 600.0f64.max(3.0 * eff_interval);
    let codex_limit = 3.0 * eff_interval.max(60.0);

    let meters_obj = st.get("meters").and_then(Value::as_object);
    let claude_entry = meters_obj.and_then(|m| m.get("claude")).and_then(Value::as_object);
    let codex_entry = meters_obj.and_then(|m| m.get("codex")).and_then(Value::as_object);

    let claude_current = !invalid_interval && meter_current(claude_entry, st, "claude", now, 1800.0, container_limit);
    let codex_current = !invalid_interval && meter_current(codex_entry, st, "codex", now, codex_limit, container_limit);

    let claude_label = match claude_map.and_then(|c| c.get("source")).and_then(Value::as_str) {
        Some("statusline") => "saved Claude statusline",
        Some("get_usage") => "saved Claude get_usage",
        _ => "saved Claude meter",
    };

    let mut source_groups: Vec<(Vec<PacingMeterInput>, f64, &'static str)> = vec![
        (
            claude_observations(claude_map, now, 1800.0, claude_current),
            1800.0,
            claude_label,
        ),
        (
            quota_rows(codex_entry, now, codex_current, "openai", "codex"),
            codex_limit,
            "saved host Codex meter",
        ),
    ];

    let mut seen_providers = vec!["anthropic", "openai"];
    let gemini_obj = st.get("gemini_meter").and_then(Value::as_object);
    if let Some(gemini) = gemini_obj {
        seen_providers.push("gemini");
        let gemini_limit = if gemini.get("source").and_then(Value::as_str) == Some("agy_cli") {
            1800.0
        } else {
            codex_limit
        };
        let base_current = !invalid_interval
            && meter_current(Some(gemini), st, "gemini", now, gemini_limit, container_limit);
        let gemini_current = gemini.get("reason").and_then(Value::as_str) == Some("ok") && base_current;
        source_groups.push((
            quota_rows(Some(gemini), now, gemini_current, "gemini", "antigravity"),
            gemini_limit,
            if gemini_current {
                "saved Antigravity quota"
            } else {
                "unknown"
            },
        ));

        if let Some(ag_claude) = gemini.get("antigravity_claude").and_then(Value::as_object) {
            seen_providers.push("antigravity_claude");
            let ag_has_as_of = ag_claude.contains_key("as_of");
            let ag_as_of_val = if ag_has_as_of {
                ag_claude.get("as_of")
            } else {
                gemini.get("as_of")
            };
            let ag_limit = if ag_has_as_of
                && ag_claude.get("source").and_then(Value::as_str) == Some("agy_cli")
            {
                1800.0
            } else {
                gemini_limit
            };
            let ag_base = if ag_has_as_of {
                let parent_as_of = parse_epoch(gemini.get("as_of"));
                let checked = parse_epoch(gemini.get("checked_at"));
                let ag_stamp = if json_finite(ag_as_of_val).is_some() {
                    parse_epoch(ag_as_of_val)
                } else {
                    None
                };
                match (parent_as_of, checked, ag_stamp) {
                    (Some(p), Some(c), Some(a)) if !invalid_interval && a <= p && p <= c => {
                        let mut check_map = gemini.clone();
                        check_map.insert("as_of".to_owned(), json!(a));
                        meter_current(Some(&check_map), st, "gemini", now, ag_limit, container_limit)
                    }
                    _ => false,
                }
            } else {
                base_current
            };
            let ag_reason_ok = matches!(
                gemini.get("reason").and_then(Value::as_str),
                Some("ok") | Some("missing_buckets")
            );
            let ag_current = ag_reason_ok && ag_base;
            let mut ag_entry = Map::new();
            if let Some(p) = ag_claude.get("primary") {
                ag_entry.insert("primary".to_owned(), p.clone());
            }
            if let Some(s) = ag_claude.get("secondary") {
                ag_entry.insert("secondary".to_owned(), s.clone());
            }
            if let Some(a) = ag_as_of_val {
                ag_entry.insert("as_of".to_owned(), a.clone());
            }
            source_groups.push((
                quota_rows(
                    Some(&ag_entry),
                    now,
                    ag_current,
                    "antigravity_claude",
                    "antigravity",
                ),
                ag_limit,
                if ag_current {
                    "saved Antigravity Claude quota"
                } else {
                    "unknown"
                },
            ));
        }
    }

    let mut windows_out: Vec<Value> = Vec::new();
    for (readings, limit, raw_source) in source_groups {
        let evaluated = evaluate_pacing(&readings, now, limit);
        for (reading, res) in readings.iter().zip(evaluated.meters.iter()) {
            let valid = reading.freshness == "fresh"
                && reading.usage_state == "known"
                && reading.usage_percent.is_some_and(|p| (0.0..=100.0).contains(&p));
            let inapplicable = reading.freshness == NOT_APPLICABLE;
            let freshness = if inapplicable {
                NOT_APPLICABLE
            } else if valid {
                "fresh"
            } else {
                "unknown"
            };
            let usage_pct = if valid { reading.usage_percent } else { None };
            let observed_at = if valid {
                reading.observed_at.filter(|t| *t >= 0.0)
            } else {
                None
            };
            let reset_at = if valid {
                reading.reset_at.filter(|t| *t >= 0.0)
            } else {
                None
            };
            let reading_at = reading.observed_at.filter(|t| *t >= 0.0 && *t <= now);
            let age_s = reading_at.map(|t| round_ties_even(now - t, 3));
            let mp = meter_pace(
                if valid { usage_pct } else { None },
                observed_at,
                reset_at,
                window_minutes(&reading.window),
                now,
            );
            let allowance = if res.level != "unknown" {
                res.allowance_pct_per_hour.filter(|a| *a >= 0.0)
            } else {
                None
            };

            let mut row = Map::new();
            row.insert("provider".to_owned(), json!(reading.provider));
            row.insert("window".to_owned(), json!(reading.window));
            row.insert("freshness".to_owned(), json!(freshness));
            row.insert("usage_percent".to_owned(), json!(usage_pct));
            row.insert("reset_at".to_owned(), json!(reset_at));
            row.insert("observed_at".to_owned(), json!(observed_at));
            let pacing = if inapplicable { NOT_APPLICABLE } else { res.level };
            row.insert("pacing".to_owned(), json!(pacing));
            if inapplicable {
                row.insert("five_hour_applicable".to_owned(), Value::Bool(false));
            }
            row.insert("allowance_pct_per_hour".to_owned(), json!(allowance));
            row.insert("source".to_owned(), json!(map_source_label(raw_source)));
            row.insert("age_s".to_owned(), json!(age_s));
            row.insert(
                "pace".to_owned(),
                json!({
                    "elapsed_pct": mp.elapsed_pct,
                    "gap_pts": mp.gap_pts,
                    "level": if inapplicable { NOT_APPLICABLE } else { mp.level }
                }),
            );
            if reading.provider == "anthropic" && reading.window == "weekly" {
                row.insert("work_days_pace".to_owned(), work_days_pace(status_map, now));
            }
            if burning.contains(&reading.provider) {
                row.insert("burn_mode".to_owned(), Value::Bool(true));
            }
            windows_out.push(Value::Object(row));
        }
    }

    let mut providers_out: Vec<Value> = seen_providers
        .iter()
        .map(|p| {
            let mut summary = provider_summary(&windows_out, p);
            if burning.contains(*p) {
                if let Some(obj) = summary.as_object_mut() {
                    obj.insert("burn_mode".to_owned(), Value::Bool(true));
                }
            }
            summary
        })
        .collect();

    for opt_provider in ["gemini", "antigravity_claude"] {
        if seen_providers.contains(&opt_provider) {
            continue;
        }
        for (window, _) in WINDOWS {
            let mut row = Map::new();
            row.insert("provider".to_owned(), json!(opt_provider));
            row.insert("window".to_owned(), json!(window));
            row.insert("freshness".to_owned(), json!("unknown"));
            row.insert("usage_percent".to_owned(), Value::Null);
            row.insert("reset_at".to_owned(), Value::Null);
            row.insert("observed_at".to_owned(), Value::Null);
            row.insert("pacing".to_owned(), json!("unknown"));
            row.insert("allowance_pct_per_hour".to_owned(), Value::Null);
            row.insert("source".to_owned(), json!("unknown"));
            row.insert("age_s".to_owned(), Value::Null);
            row.insert(
                "pace".to_owned(),
                json!({ "elapsed_pct": null, "gap_pts": null, "level": "unknown" }),
            );
            if burning.contains(opt_provider) {
                row.insert("burn_mode".to_owned(), Value::Bool(true));
            }
            windows_out.push(Value::Object(row));
        }
        let mut prov = json!({
            "provider": opt_provider,
            "pacing": "unknown",
            "limiting_windows": [],
            "unknown_windows": ["five_hour", "weekly"]
        });
        if burning.contains(opt_provider) {
            if let Some(obj) = prov.as_object_mut() {
                obj.insert("burn_mode".to_owned(), Value::Bool(true));
            }
        }
        providers_out.push(prov);
    }

    let base_reason = gemini_obj
        .and_then(|g| g.get("reason"))
        .and_then(Value::as_str)
        .filter(|r| ALLOWED_GEMINI_REASONS.contains(r))
        .unwrap_or("missing");

    let gemini_fresh = windows_out.iter().any(|r| {
        r.get("provider").and_then(Value::as_str) == Some("gemini")
            && r.get("freshness").and_then(Value::as_str) == Some("fresh")
    });
    let ag_claude_fresh = windows_out.iter().any(|r| {
        r.get("provider").and_then(Value::as_str) == Some("antigravity_claude")
            && r.get("freshness").and_then(Value::as_str) == Some("fresh")
    });
    let gemini_reason = if base_reason == "ok" && !gemini_fresh {
        "no_current_reading"
    } else {
        base_reason
    };
    let has_ag_claude = gemini_obj
        .and_then(|g| g.get("antigravity_claude"))
        .and_then(Value::as_object)
        .is_some();
    let ag_claude_reason = if ag_claude_fresh {
        "ok"
    } else if base_reason == "ok" {
        if has_ag_claude {
            "no_current_reading"
        } else {
            "missing_buckets"
        }
    } else if base_reason == "missing_buckets" && has_ag_claude {
        "no_current_reading"
    } else {
        base_reason
    };

    let fresh = windows_out
        .iter()
        .any(|r| r.get("freshness").and_then(Value::as_str) == Some("fresh"));

    json!({
        "snapshot_at": if now >= 0.0 { json!(now) } else { Value::Null },
        "windows": windows_out,
        "providers": providers_out,
        "policy": "advisory: hold at 99%, 1% reserve",
        "scope": {
            "readings": "advisory_saved_local",
            "account_identity": "unverified",
            "cloud_dot": "unknown"
        },
        "available": fresh,
        "reason": if fresh { "current" } else { "no_current_reading" },
        "sources": {
            "claude_meter": claude_state.as_str(),
            "daemon_status": status_state.as_str(),
            "gemini_meter": gemini_reason,
            "antigravity_claude_meter": ag_claude_reason
        },
        "daemon_heartbeat": heartbeat(status_map, now)
    })
}

fn fmt_num(v: &Value) -> String {
    match v.as_f64() {
        Some(f) if f.is_finite() && f.fract() == 0.0 => format!("{}", f as i64),
        Some(f) if f.is_finite() => format!("{f}"),
        _ => "unknown".to_owned(),
    }
}

fn compact_window_line(row: &Value) -> String {
    let provider = row.get("provider").and_then(Value::as_str).unwrap_or("unknown");
    let window = row.get("window").and_then(Value::as_str).unwrap_or("unknown");
    if row["pacing"] == NOT_APPLICABLE {
        return format!("{provider}/{window}: {NOT_APPLICABLE}");
    }
    let used = match row.get("usage_percent") {
        Some(v) if !v.is_null() => format!("{}%", fmt_num(v)),
        _ => "unknown".to_owned(),
    };
    let raw_fresh = row.get("freshness").and_then(Value::as_str).unwrap_or("unknown");
    let fresh = if raw_fresh == "fresh" {
        "fresh".to_owned()
    } else {
        format!("fresh={raw_fresh}")
    };
    let age = match row.get("age_s") {
        Some(v) if !v.is_null() => format!(" age={}s", fmt_num(v)),
        _ => String::new(),
    };
    let pacing = row.get("pacing").and_then(Value::as_str).unwrap_or("unknown");
    let pace_str = match row.get("pace").and_then(Value::as_object) {
        Some(p)
            if p.get("level").and_then(Value::as_str) != Some("unknown")
                && p.get("gap_pts").and_then(Value::as_f64).is_some() =>
        {
            format!(
                "{}({:+.1})",
                p.get("level").and_then(Value::as_str).unwrap_or("unknown"),
                p.get("gap_pts").and_then(Value::as_f64).unwrap()
            )
        }
        _ => "unknown".to_owned(),
    };
    let reset = match row.get("reset_at") {
        Some(v) if !v.is_null() => fmt_num(v),
        _ => "unknown".to_owned(),
    };
    let mut parts = vec![format!(
        "{provider}/{window}: {used} {fresh}{age} pacing={pacing} pace={pace_str}"
    )];
    if let Some(wd) = row.get("work_days_pace").and_then(Value::as_object) {
        if wd.get("level").and_then(Value::as_str) != Some("unknown")
            && wd.get("gap_pts").and_then(Value::as_f64).is_some()
        {
            parts.push(format!(
                "wd={}({:+.1},{})",
                wd.get("level").and_then(Value::as_str).unwrap_or("unknown"),
                wd.get("gap_pts").and_then(Value::as_f64).unwrap(),
                wd.get("daemon_level").and_then(Value::as_str).unwrap_or("unknown")
            ));
        } else {
            parts.push("wd=unknown".to_owned());
        }
    }
    parts.push(format!("reset={reset}"));
    if row.get("burn_mode").and_then(Value::as_bool) == Some(true) {
        parts.push("burn".to_owned());
    }
    parts.join(" ")
}

fn compact_usage_status(result: &Value) -> Value {
    let mut providers = Map::new();
    if let Some(arr) = result.get("providers").and_then(Value::as_array) {
        for p in arr {
            if let (Some(name), Some(pacing)) = (
                p.get("provider").and_then(Value::as_str),
                p.get("pacing").and_then(Value::as_str),
            ) {
                providers.insert(name.to_owned(), Value::String(pacing.to_owned()));
            }
        }
    }
    let lines: Vec<Value> = result
        .get("windows")
        .and_then(Value::as_array)
        .map(|rows| rows.iter().map(|r| Value::String(compact_window_line(r))).collect())
        .unwrap_or_default();

    let mut out = Map::new();
    out.insert("available".to_owned(), result.get("available").cloned().unwrap_or(json!(false)));
    out.insert("reason".to_owned(), result.get("reason").cloned().unwrap_or(json!("no_current_reading")));
    out.insert("snapshot_at".to_owned(), result.get("snapshot_at").cloned().unwrap_or(Value::Null));
    out.insert(
        "daemon_heartbeat".to_owned(),
        result.get("daemon_heartbeat").cloned().unwrap_or(json!("unknown")),
    );
    out.insert("providers".to_owned(), Value::Object(providers));
    out.insert("lines".to_owned(), Value::Array(lines));

    if let Some(sources) = result.get("sources").and_then(Value::as_object) {
        let mut bad = Map::new();
        for (k, v) in sources {
            if v.as_str() != Some("ok") {
                bad.insert(k.clone(), v.clone());
            }
        }
        if !bad.is_empty() {
            out.insert("bad_sources".to_owned(), Value::Object(bad));
        }
    }
    Value::Object(out)
}

/// Evaluate `usage_status` directly (reused by `team_gate`).
pub fn evaluate_usage_status(skill_dir: &Path, now: f64) -> Value {
    let snap = snapshot_daemon_sources(skill_dir);
    let (config, _) = load_config(skill_dir);
    let burning = burn_providers(&config);
    project_saved_status(
        snap.claude.as_ref(),
        snap.status.as_ref(),
        snap.claude_state,
        snap.status_state,
        now,
        &burning,
    )
}

pub fn handle_call(
    skill_dir: &Path,
    args: &Map<String, Value>,
    now: f64,
) -> Result<ToolOutput, BadArguments> {
    let allowed_keys = ["provider", "window", "fields", "brief", "compact", "verbose"];
    for key in args.keys() {
        if !allowed_keys.contains(&key.as_str()) {
            return Err(BadArguments("invalid usage_status filters".to_owned()));
        }
    }

    let brief = match args.get("brief") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "brief must be a boolean and brief=true cannot be used with fields".to_owned(),
            ))
        }
    };
    if brief && args.contains_key("fields") {
        return Err(BadArguments(
            "brief must be a boolean and brief=true cannot be used with fields".to_owned(),
        ));
    }
    let projected_fields: Option<Vec<String>> = if let Some(fields_val) = args.get("fields") {
        Some(parse_fields(fields_val)?)
    } else if brief {
        Some(BRIEF_FIELDS.iter().map(|s| (*s).to_owned()).collect())
    } else {
        None
    };

    let verbose = match args.get("verbose") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "usage_status verbose must be a boolean".to_owned(),
            ))
        }
    };
    let compact = match args.get("compact") {
        None => projected_fields.is_none(),
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err(BadArguments(
                "usage_status compact must be a boolean".to_owned(),
            ))
        }
    };
    let compact = compact && !verbose;
    if compact && brief {
        return Err(BadArguments(
            "compact=true cannot be used with brief=true".to_owned(),
        ));
    }

    let provider_filter = match args.get("provider") {
        None => "all",
        Some(Value::String(s)) if s == "all" || PROVIDERS.contains(&s.as_str()) => s.as_str(),
        Some(_) => return Err(BadArguments("invalid usage_status filters".to_owned())),
    };
    let window_filter = match args.get("window") {
        None => "all",
        Some(Value::String(s)) if matches!(s.as_str(), "all" | "five_hour" | "weekly") => {
            s.as_str()
        }
        Some(_) => return Err(BadArguments("invalid usage_status filters".to_owned())),
    };

    let mut result = evaluate_usage_status(skill_dir, now);

    if let Some(obj) = result.as_object_mut() {
        if let Some(Value::Array(windows)) = obj.get_mut("windows") {
            windows.retain(|row| {
                let p_ok = provider_filter == "all"
                    || row.get("provider").and_then(Value::as_str) == Some(provider_filter);
                let w_ok = window_filter == "all"
                    || row.get("window").and_then(Value::as_str) == Some(window_filter);
                p_ok && w_ok
            });
        }
        if let Some(Value::Array(providers)) = obj.get_mut("providers") {
            providers.retain(|row| {
                provider_filter == "all"
                    || row.get("provider").and_then(Value::as_str) == Some(provider_filter)
            });
        }
        let windows = obj.get("windows").and_then(Value::as_array);
        let available = windows.is_some_and(|rows| rows.iter().any(|r| r["freshness"] == "fresh"));
        let only_inapplicable = windows.is_some_and(|rows| {
            !rows.is_empty() && rows.iter().all(|r| r["freshness"] == NOT_APPLICABLE)
        });
        obj.insert("available".to_owned(), Value::Bool(available));
        obj.insert(
            "reason".to_owned(),
            Value::String(if available {
                "current".to_owned()
            } else if only_inapplicable {
                NOT_APPLICABLE.to_owned()
            } else {
                "no_current_reading".to_owned()
            }),
        );
    }

    let mut final_payload = if compact {
        compact_usage_status(&result)
    } else {
        result
    };

    if let Some(fields) = projected_fields {
        final_payload = project_payload(final_payload, &fields);
    }

    // usage_status returns isError=false even when no fresh readings exist (parity with usage_mcp.py).
    Ok(ToolOutput {
        payload: final_payload,
        is_error: false,
    })
}
