use crate::{meters::epoch, storage::atomic};
use serde_json::{Value, json};
use std::{io, path::Path};

const MAX_AGE: i64 = 1800;

pub(crate) fn publish(dir: &Path, status: &Value, valid: bool) -> io::Result<()> {
    let now = epoch(&status["updated_at"]).ok_or_else(|| io::Error::other("missing tick time"))?;
    // Poll failures leave the previous meters in the heartbeat. A successful
    // poll may still have a Claude-only error, so evaluate its meters separately.
    let sample = if valid { status } else { &Value::Null };
    let doc = project(sample, now);
    atomic(
        &dir.join("balance_input.json"),
        &serde_json::to_vec(&doc)?,
        None,
    )
}

fn project(status: &Value, now: f64) -> Value {
    let meters = &status["meters"];
    let mut candidates = Vec::new();
    let raw = &status["gemini_meter"];
    let gemini = meters.get("gemini").unwrap_or(raw);
    let quota = if raw.get("antigravity_claude").is_some() {
        raw
    } else {
        gemini
    };
    for (source, provider, agent, account, meter, entry) in [
        (
            "claude",
            "anthropic",
            "C",
            "local_saved_claude",
            "claude",
            &meters["claude"],
        ),
        (
            "codex",
            "openai",
            "Mai",
            "local_saved_host_codex",
            "codex",
            &meters["codex"],
        ),
        (
            "gemini",
            "gemini",
            "N",
            "local_antigravity_quota",
            "antigravity",
            gemini,
        ),
        (
            "antigravity_claude",
            "antigravity_claude",
            "antigravity_claude",
            "local_antigravity_claude_quota",
            "antigravity",
            &quota["antigravity_claude"],
        ),
    ] {
        if !entry.is_object() {
            continue;
        }
        let nested = source == "antigravity_claude";
        let parent = if nested { quota } else { entry };
        let parent_at = epoch(&parent["as_of"]);
        let observed = entry.get("as_of").map_or(parent_at, epoch);
        let reason_ok = match parent.get("reason") {
            None => true,
            Some(reason) => reason == "ok" || (nested && reason == "missing_buckets"),
        };
        let current = reason_ok
            && parent["ok"] == true
            && parent["stale"] == false
            && entry.get("ok").is_none_or(|v| v == true)
            && entry.get("stale").is_none_or(|v| v == false)
            && observed
                .zip(parent_at)
                .is_some_and(|(at, p)| at <= p && p <= now && now - at <= MAX_AGE as f64);
        let plan = match source {
            "claude" => "team-premium",
            "codex" => entry["plan_type"].as_str().unwrap_or("").trim(),
            _ => "antigravity",
        };
        let applicable = entry["five_hour_applicable"].as_bool();
        let weekly_only = source == "codex" && applicable == Some(false);
        let mut complete = current
            && (source != "codex"
                || match (plan, applicable) {
                    ("pro" | "prolite", Some(false)) => entry["five_hour"].is_null(),
                    ("pro" | "plus", Some(true)) => true,
                    _ => false,
                });
        let slots = match source {
            "claude" => ["five_hour", "seven_day"],
            "codex" => ["five_hour", "weekly"],
            _ => ["primary", "secondary"],
        };
        let mut rows = Vec::new();
        for (slot, (window, minutes, cost)) in slots
            .into_iter()
            .zip([("five_hour", 300, 4), ("weekly", 10080, 1)])
        {
            if weekly_only && minutes == 300 {
                continue;
            }
            let w = &entry[slot];
            let used = w["pct"].as_f64().filter(|v| (0.0..=100.0).contains(v));
            let reset = epoch(&w["resets_at_epoch"]);
            let fixed = w["window_min"].as_i64() == Some(minutes)
                || (source == "claude" && w.get("window_min").is_none());
            let known = current
                && fixed
                && used.is_some()
                && w["reset_passed"] != true
                && reset
                    .zip(observed)
                    .is_some_and(|(r, at)| r > now && r - at <= minutes as f64 * 60.0 + 60.0);
            complete &= known;
            rows.push(json!({
                "observed_at": observed, "reset_at": reset, "usage_percent": used,
                "usage_upper_pct": used.map(|u| (u.ceil() + 1.0).min(100.0)),
                "task_cost_upper_pct": cost, "window_is_fixed": fixed, "window_minutes": minutes,
                "provider": provider, "account": account, "meter": meter, "window": window,
                "usage_state": if known { "known" } else { "unknown" },
                "freshness": if current { "fresh" } else { "stale" }
            }));
        }
        let mut candidate = json!({"agent":agent, "provider":provider, "plan":plan,
            "scope_complete":complete, "meters":rows, "task_fits":false, "model_fits":false});
        if source == "codex" {
            candidate["five_hour_applicable"] = json!(applicable);
            candidate["deadline_offset_s"] = json!(3600);
        }
        candidates.push(candidate);
    }
    // Advisory only. Never carry forward a retired writer's task or routing decisions.
    json!({"v":1, "written_at":now, "max_age_seconds":MAX_AGE, "candidates":candidates,
        "channel":null, "task_id":null, "owner":null, "work":{}})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn balance_input_preserves_observations_and_rejects_incomplete_windows() {
        let mut status = json!({"meters":{"claude":{
            "as_of":"2026-12-04T22:00:00Z","ok":true,"stale":false,
            "five_hour":{"pct":3.13,"resets_at_epoch":1796422000},
            "seven_day":{"pct":100,"resets_at_epoch":1796500000}
        }}});
        let now = 1796421660.0;
        let candidate = |s: &Value| project(s, now)["candidates"][0].clone();
        let row = candidate(&status);
        assert_eq!(row["scope_complete"], true);
        assert_eq!(row["meters"][0]["observed_at"], 1796421600.0);
        assert_eq!(row["meters"][0]["usage_upper_pct"], 5.0);
        assert_eq!(row["meters"][1]["usage_upper_pct"], 100.0);
        assert_eq!(row["meters"][0]["task_cost_upper_pct"], 4);
        assert_eq!(row["meters"][1]["task_cost_upper_pct"], 1);
        status["meters"]["claude"]["five_hour"]["pct"] = Value::Null;
        assert_eq!(candidate(&status)["scope_complete"], false);
        assert!(candidate(&status)["meters"][0]["usage_percent"].is_null());
    }

    #[test]
    fn balance_input_requires_positive_weekly_only_evidence() {
        let mut status = json!({"meters":{"codex":{
            "as_of":9900,"ok":true,"stale":false,"plan_type":"pro",
            "weekly":{"pct":37,"window_min":10080,"resets_at_epoch":20000}
        }}});
        let candidate = |s: &Value| project(s, 10000.0)["candidates"][0].clone();
        assert_eq!(candidate(&status)["scope_complete"], false);
        status["meters"]["codex"]["five_hour_applicable"] = json!(false);
        let row = candidate(&status);
        assert_eq!(row["scope_complete"], true);
        assert_eq!(row["deadline_offset_s"], 3600);
        assert_eq!(row["meters"].as_array().unwrap().len(), 1);
        status["meters"]["codex"]["five_hour_applicable"] = json!(true);
        assert_eq!(candidate(&status)["scope_complete"], false);
        status["meters"]["codex"]["five_hour"] =
            json!({"pct":20,"window_min":300,"resets_at_epoch":11000});
        assert_eq!(candidate(&status)["scope_complete"], true);
        status["meters"]["codex"]["weekly"]["resets_at_epoch"] = json!(9999);
        assert_eq!(candidate(&status)["scope_complete"], false);
    }

    #[test]
    fn balance_input_nested_quota_ages_independently() {
        let mut status = json!({"gemini_meter":{"as_of":9900,"ok":true,"stale":false,"reason":"ok",
            "antigravity_claude":{"as_of":9800,
                "primary":{"pct":20,"window_min":300,"resets_at_epoch":11000},
                "secondary":{"pct":30,"window_min":10080,"resets_at_epoch":20000}}
        }});
        let doc = project(&status, 10000.0);
        let row = &doc["candidates"][1];
        assert_eq!(row["provider"], "antigravity_claude");
        assert_eq!(row["scope_complete"], true);
        assert_eq!(row["meters"][0]["observed_at"], 9800.0);
        status["gemini_meter"]["antigravity_claude"]["as_of"] = json!(8000);
        assert_eq!(
            project(&status, 10000.0)["candidates"][1]["scope_complete"],
            false
        );
    }
}
