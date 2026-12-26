//! Native saved usage projection matching `usage_observations.py`, `usage_saved_view.py`,
//! `usage_mcp.py::project_saved_status`, and `mcp_usage_tools.py::server_status`.

use crate::core_compat::json::finite_number;
use crate::core_compat::pacing::{
    epoch_observations, meter_pace, pacing, saved_view_time, MeterPace, MeterReading,
};
use crate::core_compat::storage::{abspath, snapshot_sources};
use fw_core::pacing::quota::{codex_five_hour, quota_window, CodexFiveHour, NOT_APPLICABLE};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::io;
use std::path::Path;

pub use fw_core::pacing::quota::WINDOWS;
pub const LABEL: &str = "local-scope";

#[derive(Debug, Clone, PartialEq)]
pub struct SavedWindowRow {
    pub provider: String,
    pub source: String,
    pub window: String,
    pub freshness: String,
    pub observed_at: Option<f64>,
    pub reading_at: Option<f64>,
    pub usage_percent: Option<f64>,
    pub reset_at: Option<f64>,
    pub pacing: String,
    pub pacing_reason: String,
    pub allowance_pct_per_hour: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectedWindow {
    pub provider: String,
    pub window: String,
    pub freshness: String,
    pub usage_percent: Option<f64>,
    pub observed_at: Option<f64>,
    pub reset_at: Option<f64>,
    pub pacing: String,
    pub allowance_pct_per_hour: Option<f64>,
    pub pace: MeterPace,
}

fn fresh(value: Option<f64>, now: f64, limit: f64) -> bool {
    value.is_some_and(|v| {
        let age = now - v;
        age >= 0.0 && age <= limit
    })
}

fn entry<'a>(status: &'a Map<String, Value>, name: &str) -> &'a Map<String, Value> {
    static EMPTY: std::sync::OnceLock<Map<String, Value>> = std::sync::OnceLock::new();
    status
        .get("meters")
        .and_then(Value::as_object)
        .and_then(|m| m.get(name))
        .and_then(Value::as_object)
        .unwrap_or_else(|| EMPTY.get_or_init(Map::new))
}

fn is_current(
    ent: &Map<String, Value>,
    status: &Map<String, Value>,
    provider: &str,
    now: f64,
    limit: f64,
    container_limit: f64,
) -> bool {
    let stamp = fw_core::pacing::meter_observation_s(status, ent, provider, now, saved_view_time);
    let checked = ent.get("checked_at").and_then(saved_view_time);
    let container = status.get("updated_at").and_then(saved_view_time);
    ent.get("ok") == Some(&Value::Bool(true))
        && ent.get("stale") == Some(&Value::Bool(false))
        && fresh(stamp, now, limit)
        && fresh(checked, now, container_limit)
        && fresh(container, now, container_limit)
        && match (stamp, checked, container) {
            (Some(s), Some(ch), Some(co)) => s <= ch && ch <= co,
            _ => false,
        }
}

/// Exact parity with `usage_observations.from_claude_statusline()`.
pub fn from_claude_statusline(
    claude: &Map<String, Value>,
    account: &str,
    now: f64,
    max_age: f64,
) -> Vec<MeterReading> {
    let limits = claude.get("rate_limits").and_then(Value::as_object);
    let observed = claude.get("observed_at").and_then(epoch_observations);
    let received = claude.get("written_at").and_then(epoch_observations);

    let specs = [
        ("five_hour", "five_hour", 300.0),
        ("seven_day", "weekly", 10080.0),
    ];

    specs
        .into_iter()
        .map(|(key, window_name, duration)| {
            let raw = limits.and_then(|m| m.get(key)).and_then(Value::as_object);
            let pct = raw
                .and_then(|r| r.get("used_percentage"))
                .and_then(finite_number)
                .filter(|p| (0.0..=100.0).contains(p));
            let reset_raw = raw.and_then(|r| r.get("resets_at"));
            let reset = reset_raw.and_then(epoch_observations);
            let reset_raw_non_null = reset_raw.is_some_and(|v| !v.is_null());

            let freshness = match (observed, received) {
                (Some(obs), Some(rec))
                    if obs <= rec && rec <= now && !(reset_raw_non_null && reset.is_none()) =>
                {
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

            MeterReading {
                provider: "anthropic".to_owned(),
                account: account.to_owned(),
                meter: "claude".to_owned(),
                window: window_name.to_owned(),
                window_minutes: Some(duration),
                usage_percent: pct,
                usage_state: if pct.is_some() {
                    "known".to_owned()
                } else {
                    "unknown".to_owned()
                },
                freshness: freshness.to_owned(),
                observed_at: observed,
                reset_at: reset,
            }
        })
        .collect()
}

fn quota_rows(
    ent: &Map<String, Value>,
    now: f64,
    current: bool,
    provider: &str,
    meter: &str,
) -> Vec<MeterReading> {
    let mut rows = Vec::with_capacity(WINDOWS.len());
    for (window, duration) in WINDOWS {
        let five_hour = (provider == "openai" && window == "five_hour")
            .then(|| codex_five_hour(ent));
        let conflicting = five_hour == Some(CodexFiveHour::Conflicting);
        let raw = quota_window(ent, duration).filter(|_| !conflicting);
        let pct = raw
            .and_then(|r| r.get("pct"))
            .and_then(finite_number)
            .filter(|p| (0.0..=100.0).contains(p));

        let reset_val = raw.and_then(|r| {
            let epoch_v = r.get("resets_at_epoch");
            if epoch_v.is_some_and(|v| !v.is_null()) {
                epoch_v
            } else {
                r.get("resets_at")
            }
        });
        let reset = reset_val.and_then(saved_view_time);
        let reset_val_non_null = reset_val.is_some_and(|v| !v.is_null());

        let (reset_passed_true, reset_passed_valid) = match raw.and_then(|r| r.get("reset_passed"))
        {
            None => (false, true),
            Some(Value::Bool(b)) => (*b, true),
            Some(_) => (false, false),
        };

        let expired = reset_passed_true || reset.is_some_and(|r| r <= now);
        let mut malformed = !reset_passed_valid || (reset_val_non_null && reset.is_none());
        let observed = ent.get("as_of").and_then(saved_view_time).filter(|_| !conflicting);
        if provider == "gemini" || provider == "antigravity_claude" {
            malformed = malformed
                || reset.is_none()
                || observed.is_none()
                || (reset.unwrap() - observed.unwrap()) > duration * 60.0 + 60.0;
        }

        rows.push(MeterReading {
            provider: provider.to_owned(),
            account: LABEL.to_owned(),
            meter: meter.to_owned(),
            window: window.to_owned(),
            window_minutes: Some(duration),
            usage_percent: pct,
            usage_state: if pct.is_some() {
                "known".to_owned()
            } else {
                "unknown".to_owned()
            },
            freshness: if current && five_hour == Some(CodexFiveHour::NotApplicable) {
                NOT_APPLICABLE.to_owned()
            } else if current && !expired && !malformed && !conflicting {
                "fresh".to_owned()
            } else {
                "unknown".to_owned()
            },
            observed_at: observed,
            reset_at: reset,
        });
    }
    rows
}

/// Pure saved-usage projection matching `usage_saved_view.view()`.
pub fn view(
    claude: Option<&Map<String, Value>>,
    status: Option<&Map<String, Value>>,
    now: f64,
) -> Result<(Vec<SavedWindowRow>, Vec<String>), io::Error> {
    if !now.is_finite() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "now must be finite",
        ));
    }
    let empty = Map::new();
    let claude = claude.unwrap_or(&empty);
    let status = status.unwrap_or(&empty);

    let mut interval = status
        .get("interval_s")
        .and_then(finite_number)
        .filter(|x| *x > 0.0)
        .unwrap_or(120.0);
    let invalid_interval = !(interval * 3.0).is_finite();
    if invalid_interval {
        interval = 0.0;
    }
    let container_limit = 600.0_f64.max(3.0 * interval);
    let codex_limit = 3.0 * interval.max(60.0);

    let claude_entry = entry(status, "claude");
    let codex_entry = entry(status, "codex");
    let claude_current =
        !invalid_interval && is_current(claude_entry, status, "claude", now, 1800.0, container_limit);
    let codex_current =
        !invalid_interval && is_current(codex_entry, status, "codex", now, codex_limit, container_limit);

    let mut cr = from_claude_statusline(claude, LABEL, now, 1800.0);
    let limits = claude.get("rate_limits").and_then(Value::as_object);
    for (reading, source_window) in cr.iter_mut().zip(["five_hour", "seven_day"]) {
        if !claude_current {
            reading.freshness = "unknown".to_owned();
        }
        // The envelope is timestamped even when the provider returned only the other window.
        if !limits.is_some_and(|m| m.get(source_window).is_some_and(Value::is_object)) {
            reading.observed_at = None;
        }
    }
    let claude_label = match claude.get("source").and_then(Value::as_str) {
        Some("statusline") => "saved Claude statusline",
        Some("get_usage") => "saved Claude get_usage",
        _ => "saved Claude meter",
    };

    let mut sources: Vec<(Vec<MeterReading>, f64, &'static str)> = vec![
        (cr, 1800.0, claude_label),
        (
            quota_rows(codex_entry, now, codex_current, "openai", "codex"),
            codex_limit,
            "saved host Codex meter",
        ),
    ];
    let mut providers: Vec<String> = vec!["anthropic".to_owned(), "openai".to_owned()];

    if let Some(gemini) = status.get("gemini_meter").and_then(Value::as_object) {
        providers.push("gemini".to_owned());
        let gemini_limit = if gemini.get("source").and_then(Value::as_str) == Some("agy_cli") {
            1800.0
        } else {
            codex_limit
        };
        let base_current =
            !invalid_interval && is_current(gemini, status, "gemini", now, gemini_limit, container_limit);
        let gemini_current =
            gemini.get("reason").and_then(Value::as_str) == Some("ok") && base_current;
        sources.push((
            quota_rows(gemini, now, gemini_current, "gemini", "antigravity"),
            gemini_limit,
            if gemini_current {
                "saved Antigravity quota"
            } else {
                "unknown"
            },
        ));

        if let Some(ag_claude) = gemini.get("antigravity_claude").and_then(Value::as_object) {
            providers.push("antigravity_claude".to_owned());
            let ag_has_as_of = ag_claude.contains_key("as_of");
            let ag_as_of = if ag_has_as_of {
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
                let parent_as_of = gemini.get("as_of").and_then(saved_view_time);
                let checked = gemini.get("checked_at").and_then(saved_view_time);
                let ag_stamp = ag_as_of
                    .and_then(finite_number)
                    .and_then(|_| ag_as_of.and_then(saved_view_time));
                let mut ag_check = gemini.clone();
                if let Some(st) = ag_stamp {
                    ag_check.insert("as_of".to_owned(), serde_json::json!(st));
                } else {
                    ag_check.insert("as_of".to_owned(), Value::Null);
                }
                !invalid_interval
                    && match (parent_as_of, checked, ag_stamp) {
                        (Some(p), Some(ch), Some(ag)) => ag <= p && p <= ch,
                        _ => false,
                    }
                    && is_current(&ag_check, status, "gemini", now, ag_limit, container_limit)
            } else {
                base_current
            };
            let ag_current = matches!(
                gemini.get("reason").and_then(Value::as_str),
                Some("ok" | "missing_buckets")
            ) && ag_base;
            let mut ag_entry = Map::new();
            if let Some(p) = ag_claude.get("primary") {
                ag_entry.insert("primary".to_owned(), p.clone());
            }
            if let Some(s) = ag_claude.get("secondary") {
                ag_entry.insert("secondary".to_owned(), s.clone());
            }
            if let Some(a) = ag_as_of {
                ag_entry.insert("as_of".to_owned(), a.clone());
            }
            sources.push((
                quota_rows(
                    &ag_entry,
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

    let mut rows = Vec::new();
    for (readings, limit, source) in sources {
        let evaluated = pacing(&readings, now, limit, None).meters;
        for (reading, res) in readings.into_iter().zip(evaluated) {
            let pct = reading.usage_percent.filter(|x| x.is_finite());
            let valid = reading.freshness == "fresh"
                && reading.usage_state == "known"
                && pct.is_some_and(|p| (0.0..=100.0).contains(&p));
            let inapplicable = reading.freshness == NOT_APPLICABLE;
            let level = if inapplicable { NOT_APPLICABLE.to_owned() } else { res.level };
            let seen = reading.observed_at.filter(|x| x.is_finite());
            rows.push(SavedWindowRow {
                provider: reading.provider,
                source: source.to_owned(),
                window: reading.window,
                freshness: if inapplicable {
                    NOT_APPLICABLE.to_owned()
                } else if valid {
                    "fresh".to_owned()
                } else {
                    "unknown".to_owned()
                },
                observed_at: if valid { reading.observed_at } else { None },
                reading_at: seen.filter(|&s| s >= 0.0 && s <= now),
                usage_percent: if valid { pct } else { None },
                reset_at: if valid { reading.reset_at } else { None },
                pacing_reason: if inapplicable {
                    NOT_APPLICABLE.to_owned()
                } else if level != "unknown" {
                    "available".to_owned()
                } else {
                    "unknown".to_owned()
                },
                allowance_pct_per_hour: if level != "unknown" {
                    res.allowance_pct_per_hour
                } else {
                    None
                },
                pacing: level,
            });
        }
    }

    Ok((rows, providers))
}

/// Wire projection matching `usage_mcp.project_saved_status()`.
pub fn project_saved_windows(
    claude: Option<&Map<String, Value>>,
    status: Option<&Map<String, Value>>,
    now: f64,
) -> Vec<ProjectedWindow> {
    let (raw_rows, present_providers) = view(claude, status, now).unwrap_or_default();

    let mut windows: Vec<ProjectedWindow> = raw_rows
        .into_iter()
        .map(|row| {
            let freshness = row.freshness;
            let usage_percent = row
                .usage_percent
                .filter(|x| x.is_finite() && (0.0..=100.0).contains(x));
            let observed_at = row.observed_at.filter(|x| x.is_finite() && *x >= 0.0);
            let reset_at = row.reset_at.filter(|x| x.is_finite() && *x >= 0.0);
            let allowance = row
                .allowance_pct_per_hour
                .filter(|x| x.is_finite() && *x >= 0.0);
            let win_minutes = WINDOWS
                .iter()
                .find(|(w, _)| *w == row.window.as_str())
                .map(|(_, m)| *m);
            let fresh_row = freshness == "fresh";
            let mut pace = meter_pace(
                if fresh_row { usage_percent } else { None },
                observed_at,
                reset_at,
                win_minutes,
                now,
            );
            if freshness == NOT_APPLICABLE {
                pace.level = NOT_APPLICABLE.to_owned();
            }
            ProjectedWindow {
                provider: row.provider,
                window: row.window,
                freshness,
                usage_percent,
                observed_at,
                reset_at,
                pacing: row.pacing,
                allowance_pct_per_hour: allowance,
                pace,
            }
        })
        .collect();

    let present: HashSet<String> = present_providers.into_iter().collect();
    for opt_provider in ["gemini", "antigravity_claude"] {
        if present.contains(opt_provider) {
            continue;
        }
        for (window, duration) in WINDOWS {
            windows.push(ProjectedWindow {
                provider: opt_provider.to_owned(),
                window: window.to_owned(),
                freshness: "unknown".to_owned(),
                usage_percent: None,
                observed_at: None,
                reset_at: None,
                pacing: "unknown".to_owned(),
                allowance_pct_per_hour: None,
                pace: meter_pace(None, None, None, Some(duration), now),
            });
        }
    }

    windows
}

/// Snapshot `<skill>/daemon/{claude_meter.json, status.json}` and project windows (`usage_mcp.usage_status`).
pub fn usage_status_windows(skill: &Path, now: f64) -> io::Result<Vec<ProjectedWindow>> {
    if !now.is_finite() || now < 0.0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid server clock",
        ));
    }
    let abs = abspath(skill);
    let snap = snapshot_sources(&abs)?;
    let claude_map = snap.claude.as_ref().and_then(Value::as_object);
    let status_map = snap.status.as_ref().and_then(Value::as_object);
    Ok(project_saved_windows(claude_map, status_map, now))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team_gate::meter_state;
    use serde_json::json;

    const NOW: f64 = 1_800_000_000.0;

    fn codex(entry: Value) -> Vec<ProjectedWindow> {
        let status = json!({"updated_at": NOW, "meters": {"codex": entry}});
        project_saved_windows(None, status.as_object(), NOW)
            .into_iter()
            .filter(|w| w.provider == "openai")
            .collect()
    }

    #[test]
    fn gate_uses_decimal_pace_at_the_observation_time() {
        for (pct, expected) in [(2.55, "open"), (2.56, "hold")] {
            let rows = codex(json!({
                "ok": true, "stale": false, "as_of": NOW, "checked_at": NOW,
                "primary": {"window_min": 300, "pct": pct, "resets_at_epoch": NOW + 17541.0}
            }));
            assert_eq!(rows[0].pace.elapsed_pct, Some(2.5));
            assert_eq!(meter_state(Some(&rows[0]), 99.0, false).state, expected);
        }
    }

    #[test]
    fn codex_applicability_holds_the_pool_on_malformed_flags() {
        use crate::team_gate;

        let config = json!({"dispatch_gate": {"enabled": true, "pools": {
            "workers": {"agents": ["Worker"], "meters": ["openai/five_hour", "openai/weekly"]}
        }}});
        let config = config.as_object().unwrap();
        let (settings, settings_errors) = team_gate::settings(config);
        let (pools, pool_errors) = team_gate::load_pools(config);
        assert!(settings_errors.is_empty() && pool_errors.is_empty());
        let decide = |entry: &Value| {
            team_gate::decide(&codex(entry.clone()), &pools, &settings, NOW, None, &[])
        };
        let mut entry = json!({
            "ok": true, "stale": false, "as_of": NOW, "checked_at": NOW,
            "primary": {"window_min": 300, "pct": 10, "resets_at_epoch": NOW + 9000.0},
            "secondary": {"window_min": 10080, "pct": 20, "resets_at_epoch": NOW + 302400.0}
        });
        assert_eq!(decide(&entry).pools["workers"].state, "open");
        entry["five_hour_applicable"] = json!(true);
        assert_eq!(decide(&entry).pools["workers"].state, "open");
        for flag in [json!("false"), json!(0), Value::Null] {
            entry["five_hour_applicable"] = flag;
            let gate = decide(&entry);
            let pool = &gate.pools["workers"];
            assert_eq!(pool.state, "hold");
            assert_eq!(pool.reason, "unknown");
            assert_eq!(pool.meter.as_deref(), Some("openai/five_hour"));
        }
    }

    #[test]
    fn explicit_current_weekly_only_codex_preserves_the_weekly_reading() {
        let mut entry = json!({
            "ok": true, "stale": false, "as_of": NOW, "checked_at": NOW,
            "five_hour_applicable": false,
            "primary": {"window_min": 10080, "pct": 37, "resets_at_epoch": NOW + 86400.0}
        });
        let rows = codex(entry.clone());
        assert_eq!(rows[0].freshness, NOT_APPLICABLE);
        assert_eq!(rows[0].pacing, NOT_APPLICABLE);
        assert_eq!(rows[0].pace.level, NOT_APPLICABLE);
        assert_eq!(rows[0].usage_percent, None);
        assert_eq!(rows[0].pace.gap_pts, None);
        assert_eq!(meter_state(Some(&rows[0]), 99.0, false).state, "hold");
        assert_eq!(rows[1].usage_percent, Some(37.0));
        assert_eq!(meter_state(Some(&rows[1]), 99.0, false).state, "open");

        for (key, value) in [
            ("stale", json!(true)),
            ("plan_type", json!("plus")),
            ("five_hour_applicable", json!("false")),
            ("five_hour", json!({"pct": 1})),
            ("secondary", json!({"window_min": 300, "pct": 1})),
            ("secondary", json!({"window_min": 2880, "pct": 1})),
            ("secondary", json!({"window_min": 10080, "pct": 1})),
            ("advertised_min", json!([300, 10080])),
        ] {
            let mut bad = entry.clone();
            bad[key] = value;
            let rows = codex(bad);
            assert_eq!(rows[0].freshness, "unknown", "{key}");
            assert_eq!(rows[0].usage_percent, None);
        }
        entry.as_object_mut().unwrap().remove("five_hour_applicable");
        assert_eq!(codex(entry)[0].pace.level, "unknown");
    }
}
