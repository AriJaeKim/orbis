//! Read-only observations from the calibration loop. Only the daemon stamps and
//! publishes reports. A report can break ties, never admit a provider or model.
#![forbid(unsafe_code)]

use crate::{
    auto_task_routing::TaskTier,
    host::{CRITICAL_USED_PERCENT, MemorySnapshot},
    provider_eval::{MAX_LATENCY_MS, MAX_PROFILES, validate_model_id, validate_provider_id},
    storage::{atomic, read, regular_exists_no_follow, verify_dir_no_reparse},
};
use chrono::{DateTime, TimeDelta, Utc};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

const FILE_NAME: &str = "model-capabilities.json";
const SCHEMA_VERSION: u8 = 1;
const MAX_BYTES: usize = 128 * 1024;
const MAX_AGE_DAYS: i64 = 7;
const MAX_OUTCOMES: u32 = 200;
const MIN_RANKED_OUTCOMES: u32 = 5;
use fw_core::policy_eval::compute::REPLAN_STALL_COUNT as STALL_LIMIT;
const INVALID_REPORT: &str = "invalid_calibration_report";
const STORE_ERROR: &str = "calibration_store_unavailable";

pub(crate) const OUTPUT_CONTRACT: &str = concat!(
    r#"Return only JSON (no markdown) for this model calibration report as "#,
    r#"{"stall_count":0,"models":[{"provider":"provider-id","model":"model-id","#,
    r#""tier":null,"tool_calling":null,"samples":null,"passed":null,"#,
    r#""latency_ms":null,"tool_success_rate":null,"error_rate":null,"#,
    r#""fallback_rate":null}]}. Supply the actual consecutive stall count. "#,
    r#"At two stalls return replan_required. Use canonical IDs, one row per "#,
    r#"available model. The proposed tier is light, standard, complex or null. "#,
    r#"Use boolean or null for tool calling, integer counts and median "#,
    r#"milliseconds, rates from 0 to 1. Leave unavailable fields null. "#,
    r#"Do not include raw data."#,
);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    provider: String,
    model: String,
    tier: Option<TaskTier>,
    tool_calling: Option<bool>,
    samples: Option<u32>,
    passed: Option<u32>,
    latency_ms: Option<u64>,
    tool_success_rate: Option<f64>,
    error_rate: Option<f64>,
    fallback_rate: Option<f64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    stall_count: u32,
    models: Vec<Observation>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema_version: u8,
    measured_at: DateTime<Utc>,
    max_age_days: i64,
    report: Report,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Rankings(BTreeMap<(String, String), f64>);

impl Report {
    fn validate(&self) -> Result<Rankings, &'static str> {
        if self.stall_count >= STALL_LIMIT {
            return Err("replan_required");
        }
        if self.models.is_empty() || self.models.len() > MAX_PROFILES {
            return Err(INVALID_REPORT);
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut ranks = Rankings::default();
        for row in &self.models {
            if validate_provider_id(&row.provider).is_err()
                || validate_model_id(&row.model).is_err()
                || !seen.insert((&row.provider, &row.model))
                || row.latency_ms.is_some_and(|ms| ms > MAX_LATENCY_MS)
                || [row.tool_success_rate, row.error_rate, row.fallback_rate]
                    .into_iter()
                    .flatten()
                    .any(|r| !(0.0..=1.0).contains(&r))
                || row.samples.is_some_and(|n| n > MAX_OUTCOMES)
                || row
                    .passed
                    .is_some_and(|p| row.samples.is_none_or(|n| p > n))
            {
                return Err(INVALID_REPORT);
            }
            if let (Some(n), Some(passed)) = (row.samples, row.passed)
                && n >= MIN_RANKED_OUTCOMES
                && row.tool_calling != Some(false)
            {
                ranks.0.insert(
                    (row.provider.clone(), row.model.clone()),
                    f64::from(passed) / f64::from(n),
                );
            }
        }
        Ok(ranks)
    }
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BYTES,
            ..Limits::default()
        },
    )
    .ok()?;
    serde_json::from_value(value).ok()
}

pub(crate) fn check_memory(memory: Option<MemorySnapshot>) -> Result<(), &'static str> {
    if memory.is_some_and(|m| m.used_percent < CRITICAL_USED_PERCENT) {
        Ok(())
    } else {
        Err("calibration_memory_unavailable_or_critical")
    }
}

pub(crate) fn record(dir: &Path, reply: &str, now: DateTime<Utc>) -> Result<String, String> {
    if reply.trim() == "replan_required" {
        return Err("replan_required".into());
    }
    let report: Report = parse(reply.as_bytes()).ok_or(INVALID_REPORT)?;
    let ranks = report.validate()?;
    let count = report.models.len();
    let bytes = serde_json::to_vec(&Snapshot {
        schema_version: SCHEMA_VERSION,
        measured_at: now,
        max_age_days: MAX_AGE_DAYS,
        report,
    })
    .map_err(|_| INVALID_REPORT)?;
    if bytes.len() > MAX_BYTES {
        return Err(INVALID_REPORT.into());
    }
    verify_dir_no_reparse(dir).map_err(|_| STORE_ERROR)?;
    let path = dir.join(FILE_NAME);
    regular_exists_no_follow(&path).map_err(|_| STORE_ERROR)?;
    atomic(&path, &bytes, None).map_err(|_| STORE_ERROR)?;
    Ok(format!(
        "Saved {count} model observations, {} with ranking evidence.",
        ranks.0.len()
    ))
}

fn load(dir: &Path, now: DateTime<Utc>) -> Option<(DateTime<Utc>, Option<Rankings>)> {
    verify_dir_no_reparse(dir).ok()?;
    let path = dir.join(FILE_NAME);
    if !regular_exists_no_follow(&path).ok()? {
        return None;
    }
    let snap: Snapshot = parse(&read(&path, MAX_BYTES).ok()?)?;
    if snap.schema_version != SCHEMA_VERSION
        || snap.max_age_days != MAX_AGE_DAYS
        || snap.measured_at > now
    {
        return None;
    }
    let ranks = snap.report.validate().ok()?;
    let fresh = now - snap.measured_at < TimeDelta::days(MAX_AGE_DAYS);
    Some((snap.measured_at, fresh.then_some(ranks)))
}

pub(crate) fn status(dir: &Path, now: DateTime<Utc>) -> Value {
    match load(dir, now) {
        Some((at, ranks)) => {
            let scores: Vec<_> = ranks.iter().flat_map(|r| &r.0)
                .map(|((provider, model), rate)| json!({"provider":provider,"model":model,"pass_rate":rate}))
                .collect();
            json!({"measured_at": at, "fresh": ranks.is_some(), "scores":scores})
        }
        None => Value::Null,
    }
}

impl Rankings {
    pub(crate) fn load(dir: &Path, now: DateTime<Utc>) -> Self {
        load(dir, now)
            .and_then(|(_, ranks)| ranks)
            .unwrap_or_default()
    }

    /// Sort only equally eligible peers with comparable evidence for every member.
    /// Stable ordering preserves the built-in preference on ties and unknown readings.
    pub(crate) fn break_tie<T>(&self, peers: &mut [T], key: impl Fn(&T) -> (String, String)) {
        if peers.len() > 1
            && !self.0.is_empty()
            && peers.iter().all(|p| self.0.contains_key(&key(p)))
        {
            peers.sort_by(|a, b| self.0[&key(b)].total_cmp(&self.0[&key(a)]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host::snapshot_from_bytes, storage::tests::temp_root};
    use std::fs;

    fn report() -> Value {
        json!({"stall_count":0, "models":[
            {"provider":"codex","model":"gpt-6.2-sol","tier":"standard",
             "samples":10,"passed":0,"tool_calling":true,"error_rate":0.2},
            {"provider":"claude","model":"claude-sonnet-5-5","passed":null,
             "samples":null,"tool_calling":null,"latency_ms":null}
        ]})
    }

    #[test]
    fn unknown_is_not_zero_and_freshness_expires_at_the_boundary() {
        let dir = temp_root("calibration-fresh");
        let now = Utc::now();
        assert!(status(&dir, now).is_null());
        record(&dir, &report().to_string(), now).unwrap();
        let snapshot: Value =
            serde_json::from_slice(&fs::read(dir.join(FILE_NAME)).unwrap()).unwrap();
        let rows = &snapshot["report"]["models"];
        assert_eq!(rows[0]["passed"], 0);
        assert_eq!(rows[1]["tool_calling"], Value::Null);
        assert_eq!(rows[1]["passed"], Value::Null);
        assert_eq!(status(&dir, now)["fresh"], true);
        assert_eq!(status(&dir, now)["scores"][0]["pass_rate"], 0.0);
        let ranked = Rankings::load(&dir, now);
        assert_eq!(ranked.0.len(), 1);
        assert_eq!(ranked.0[&("codex".into(), "gpt-6.2-sol".into())], 0.0);
        let expired = now + TimeDelta::days(MAX_AGE_DAYS);
        assert_eq!(status(&dir, expired)["fresh"], false);
        assert_eq!(status(&dir, expired)["scores"], json!([]));
        assert_eq!(Rankings::load(&dir, expired), Rankings::default());
        assert!(status(&dir, now - TimeDelta::seconds(1)).is_null());
    }

    #[test]
    fn rejected_reports_preserve_last_good_snapshot_and_break_stalls() {
        let dir = temp_root("calibration-invalid");
        let now = Utc::now();
        let good = report();
        record(&dir, &good.to_string(), now).unwrap();
        let original = fs::read(dir.join(FILE_NAME)).unwrap();
        for (field, value) in [
            ("passed", json!(11)),
            ("samples", json!(MAX_OUTCOMES + 1)),
            ("tier", json!("admin")),
            ("tool_calling", json!("yes")),
            ("provider", json!("bad/path")),
            ("error_rate", json!(1.01)),
            ("latency_ms", json!(-1)),
            ("extra", json!(true)),
        ] {
            let mut bad = good.clone();
            bad["models"][0][field] = value;
            assert!(record(&dir, &bad.to_string(), now).is_err(), "{field}");
        }
        let mut duplicate = good.clone();
        duplicate["models"][1] = good["models"][0].clone();
        assert!(record(&dir, &duplicate.to_string(), now).is_err());
        let mut stalled = good;
        stalled["stall_count"] = json!(STALL_LIMIT);
        for reply in [stalled.to_string(), "replan_required".to_owned()] {
            assert_eq!(record(&dir, &reply, now).unwrap_err(), "replan_required");
        }
        assert_eq!(fs::read(dir.join(FILE_NAME)).unwrap(), original);
        assert!(check_memory(None).is_err());
        assert!(check_memory(snapshot_from_bytes(100, 10)).is_err());
        assert!(check_memory(snapshot_from_bytes(100, 11)).is_ok());
    }

    #[test]
    fn corrupt_oversized_or_incompatible_files_fall_back() {
        let dir = temp_root("calibration-fallback");
        let now = Utc::now();
        let path = dir.join(FILE_NAME);
        assert_eq!(Rankings::load(&dir, now), Rankings::default());
        record(&dir, &report().to_string(), now).unwrap();
        let valid = fs::read_to_string(&path).unwrap();
        for bytes in [
            "{".to_owned(),
            valid.replacen('{', r#"{"schema_version":1,"#, 1),
            valid.replace(r#""schema_version":1"#, r#""schema_version":2"#),
            valid.replace(r#""max_age_days":7"#, r#""max_age_days":700"#),
            format!("{valid}{}", " ".repeat(MAX_BYTES)),
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(status(&dir, now).is_null());
            assert_eq!(Rankings::load(&dir, now), Rankings::default());
        }
    }
}
