//! CORE gate queue and team gate state projections.
use super::helpers::{
    KIB_BYTES, MIB_BYTES, epoch_f64_to_rfc3339, has_parent_dir, read_bounded_json_object,
};
use crate::storage::verify_dir_no_reparse;
use chrono::{DateTime, TimeDelta, Utc};
use fw_core::secrets::redact_string;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Maximum byte size read for `<daemon_dir>/gates/queue.json` (8 MiB).
pub const MAX_GATE_QUEUE_FILE_BYTES: usize = 8 * MIB_BYTES;
/// Maximum byte size read for `<daemon_dir>/gates/slots/core.json` (64 KiB).
const MAX_GATE_SLOT_FILE_BYTES: usize = 64 * KIB_BYTES;
/// Maximum active `running` or `queued` entries included in the live `gate_queue` projection.
pub const MAX_GATE_QUEUE_ACTIVE_ENTRIES: usize = 64;
/// Maximum recent completed entries included in the live `gate_queue` projection.
pub const MAX_GATE_QUEUE_RECENT_COMPLETED: usize = 8;
/// Maximum byte size read for `<daemon_dir>/team_gate.json` (64 KiB).
pub const MAX_TEAM_GATE_FILE_BYTES: usize = 64 * KIB_BYTES;
/// Oldest `observed_at` still served as current. Matches the gate's default `doc_max_age_s`.
const TEAM_GATE_DOC_MAX_AGE_SECS: i64 = 10 * 60;
/// Furthest `observed_at` may be ahead of the clock. Matches the gate's default `clock_skew_s`.
const TEAM_GATE_CLOCK_SKEW_SECS: i64 = 60;

/// Counts of CORE gate entries by state in `<daemon_dir>/gates/queue.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateQueueCounts {
    pub running: usize,
    pub queued: usize,
    pub passed: usize,
    pub failed: usize,
    pub cancelled: usize,
    pub superseded: usize,
    pub removed: usize,
}

/// Active CORE gate runner metadata projected into `gate_queue.runner`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateQueueRunnerInfo {
    pub state: String,
    pub pid: Option<u64>,
    pub holder: Option<String>,
    pub since: Option<String>,
    pub core_workers: usize,
}

impl Default for GateQueueRunnerInfo {
    fn default() -> Self {
        Self {
            state: "idle".to_owned(),
            pid: None,
            holder: None,
            since: None,
            core_workers: 0,
        }
    }
}

/// Running entry projected into `gate_queue.running`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueRunningEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head: String,
    pub head_short: Option<String>,
    pub slot: Option<String>,
    pub runner_pid: Option<u64>,
    pub runner_host: Option<String>,
    pub started_at: Option<String>,
    pub started_epoch: Option<f64>,
    pub elapsed_s: Option<u64>,
}

/// Queued entry projected into `gate_queue.queued`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueQueuedEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head: String,
    pub head_short: Option<String>,
    pub slot: Option<String>,
    pub added_at: Option<String>,
    pub added_epoch: Option<f64>,
}

/// Completed (`passed` / `failed`) entry projected into `gate_queue.recent_completed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueCompletedEntry {
    pub id: Option<u64>,
    pub pr: Option<u64>,
    pub head_short: Option<String>,
    pub state: String,
    pub ran: Option<u64>,
    pub failed: Option<u64>,
    pub skipped: Option<u64>,
    pub reason: Option<String>,
    pub runner_host: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub completed_at: Option<String>,
    pub started_epoch: Option<f64>,
    pub finished_epoch: Option<f64>,
    pub duration_s: Option<u64>,
}

/// Summary projection of `<daemon_dir>/gates/queue.json` for `/v1/live`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateQueueSummary {
    pub available: bool,
    pub core_workers: usize,
    pub runner: GateQueueRunnerInfo,
    pub running: Vec<GateQueueRunningEntry>,
    pub queued: Vec<GateQueueQueuedEntry>,
    pub recent_completed: Vec<GateQueueCompletedEntry>,
    pub counts: GateQueueCounts,
}

impl GateQueueSummary {
    /// Fail-closed unavailable summary when `queue.json` is missing, redirected, or corrupt.
    #[must_use]
    pub fn unavailable() -> Self {
        Self {
            available: false,
            core_workers: 0,
            runner: GateQueueRunnerInfo::default(),
            running: Vec::new(),
            queued: Vec::new(),
            recent_completed: Vec::new(),
            counts: GateQueueCounts::default(),
        }
    }
}

pub(super) fn short_head(head: &str) -> Option<String> {
    if head.is_empty() {
        None
    } else {
        Some(head.chars().take(10).collect())
    }
}

fn completion_epoch(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| {
        let text = value.as_str()?;
        text.parse().ok().or_else(|| {
            DateTime::parse_from_rfc3339(text).ok().map(|dt| dt.timestamp_millis() as f64 / 1000.0)
        })
    }).filter(|ts| *ts > 0.0 && epoch_f64_to_rfc3339(Some(*ts)).is_some())
}

fn failure_count(obj: &Map<String, Value>) -> Option<u64> {
    // A failed gate can reflect infrastructure failure without any failed tests.
    // Never synthesize a count from its terminal state.
    [obj.get("failed"), obj.get("totals").and_then(|v| v.get("failed"))]
        .into_iter().flatten()
        .find_map(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
}

/// Read `<daemon_dir>/gates/queue.json` fail-closed and return a bounded summary projection.
#[must_use]
pub fn read_gate_queue_summary(daemon_dir: &Path, now: DateTime<Utc>) -> GateQueueSummary {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return GateQueueSummary::unavailable();
    }
    let gates_dir = daemon_dir.join("gates");
    if verify_dir_no_reparse(&gates_dir).is_err() {
        return GateQueueSummary::unavailable();
    }
    let queue_path = gates_dir.join("queue.json");
    let Some(queue_val) = read_bounded_json_object(&queue_path, MAX_GATE_QUEUE_FILE_BYTES, 32)
    else {
        return GateQueueSummary::unavailable();
    };
    let entries = match queue_val.get("entries") {
        Some(Value::Array(items)) => items.as_slice(),
        None => &[],
        Some(_) => return GateQueueSummary::unavailable(),
    };

    let now_epoch =
        now.timestamp() as f64 + f64::from(now.timestamp_subsec_nanos()) / 1_000_000_000.0;
    let mut counts = GateQueueCounts::default();
    let mut running = Vec::new();
    let mut queued = Vec::new();
    let mut recent_completed: Vec<GateQueueCompletedEntry> = Vec::new();

    for entry in entries {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let state = obj
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_ascii_lowercase();
        match state.as_str() {
            "running" => counts.running += 1,
            "queued" => counts.queued += 1,
            "passed" => counts.passed += 1,
            "failed" => counts.failed += 1,
            "cancelled" => counts.cancelled += 1,
            "superseded" => counts.superseded += 1,
            "removed" => counts.removed += 1,
            _ => {}
        }

        let head = obj
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let head_short = short_head(&head);

        match state.as_str() {
            "running" if running.len() < MAX_GATE_QUEUE_ACTIVE_ENTRIES => {
                let started_epoch = obj
                    .get("started_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let elapsed_s = started_epoch.map(|s| ((now_epoch - s).max(0.0)) as u64);
                running.push(GateQueueRunningEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head,
                    head_short,
                    slot: obj
                        .get("slot")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    runner_pid: obj.get("runner_pid").and_then(Value::as_u64),
                    runner_host: obj
                        .get("runner_host")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    started_at: epoch_f64_to_rfc3339(started_epoch),
                    started_epoch,
                    elapsed_s,
                });
            }
            "queued" if queued.len() < MAX_GATE_QUEUE_ACTIVE_ENTRIES => {
                let added_epoch = obj
                    .get("added_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                queued.push(GateQueueQueuedEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head,
                    head_short,
                    slot: obj
                        .get("slot")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    added_at: epoch_f64_to_rfc3339(added_epoch),
                    added_epoch,
                });
            }
            "passed" | "failed" => {
                let started_epoch = obj
                    .get("started_at")
                    .and_then(Value::as_f64)
                    .filter(|v| v.is_finite() && *v > 0.0);
                let finished_epoch = obj
                    .get("completed_at")
                    .and_then(completion_epoch)
                    .or_else(|| obj.get("finished_at").and_then(completion_epoch));
                let duration_s = match (started_epoch, finished_epoch) {
                    (Some(s), Some(f)) => Some(((f - s).max(0.0)) as u64),
                    _ => None,
                };
                // Queue order is submission order. Retain the newest completions
                // even when workers finish out of order, oldest first as before.
                let index = recent_completed.partition_point(|e| e.finished_epoch <= finished_epoch);
                recent_completed.insert(index, GateQueueCompletedEntry {
                    id: obj.get("id").and_then(Value::as_u64),
                    pr: obj.get("pr").and_then(Value::as_u64),
                    head_short,
                    state,
                    ran: obj.get("ran").and_then(Value::as_u64),
                    failed: failure_count(obj),
                    skipped: obj.get("skipped").and_then(Value::as_u64),
                    reason: obj
                        .get("reason")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    runner_host: obj
                        .get("runner_host")
                        .and_then(Value::as_str)
                        .map(redact_string),
                    started_at: epoch_f64_to_rfc3339(started_epoch),
                    finished_at: epoch_f64_to_rfc3339(finished_epoch),
                    completed_at: epoch_f64_to_rfc3339(finished_epoch),
                    started_epoch,
                    finished_epoch,
                    duration_s,
                });
                if recent_completed.len() > MAX_GATE_QUEUE_RECENT_COMPLETED {
                    recent_completed.remove(0);
                }
            }
            _ => {}
        }
    }

    let slot_path = gates_dir.join("slots").join("core.json");
    let holders: Vec<Value> = read_bounded_json_object(&slot_path, MAX_GATE_SLOT_FILE_BYTES, 16)
        .and_then(|v| v.get("holders").and_then(Value::as_array).cloned())
        .unwrap_or_default();
    let core_workers = if !holders.is_empty() {
        holders.len()
    } else {
        running.len()
    };
    let first_holder = holders.first().and_then(Value::as_object);
    let runner_state = if !holders.is_empty() || !running.is_empty() {
        "running"
    } else {
        "idle"
    };
    let runner = GateQueueRunnerInfo {
        state: runner_state.to_owned(),
        pid: first_holder
            .and_then(|h| h.get("pid").and_then(Value::as_u64))
            .or_else(|| running.first().and_then(|r| r.runner_pid)),
        holder: first_holder
            .and_then(|h| h.get("holder").and_then(Value::as_str))
            .map(redact_string),
        since: epoch_f64_to_rfc3339(
            first_holder
                .and_then(|h| h.get("since").and_then(Value::as_f64))
                .filter(|v| v.is_finite() && *v > 0.0),
        ),
        core_workers,
    };

    GateQueueSummary {
        available: true,
        core_workers,
        runner,
        running,
        queued,
        recent_completed,
        counts,
    }
}

/// Returns `true` when `<daemon_dir>/gates/` reports an active CORE verification wave.
pub(crate) fn gate_queue_wave_active(daemon_dir: &Path) -> bool {
    let summary = read_gate_queue_summary(daemon_dir, Utc::now());
    summary.available && (summary.core_workers > 0 || !summary.running.is_empty())
}

/// Read `<daemon_dir>/team_gate.json` fail-closed (bounded 64 KiB, no reparse/symlink).
///
/// Returns `None` (`null` over JSON) when absent, redirected, oversized, or corrupt, and when
/// `observed_at` is missing, not RFC 3339, too old, or too far in the future.
#[must_use]
pub fn read_team_gate(daemon_dir: &Path) -> Option<Value> {
    read_team_gate_at(daemon_dir, Utc::now())
}

fn read_team_gate_at(daemon_dir: &Path, now: DateTime<Utc>) -> Option<Value> {
    if daemon_dir.as_os_str().is_empty()
        || has_parent_dir(daemon_dir)
        || verify_dir_no_reparse(daemon_dir).is_err()
    {
        return None;
    }
    let path = daemon_dir.join("team_gate.json");
    let raw = read_bounded_json_object(&path, MAX_TEAM_GATE_FILE_BYTES, 16)?;
    let obj = raw.as_object()?;

    // An old document's holds say nothing about the fleet now.
    let observed_at = obj.get("observed_at").and_then(Value::as_str)?;
    let age = now.signed_duration_since(DateTime::parse_from_rfc3339(observed_at).ok()?);
    if age > TimeDelta::seconds(TEAM_GATE_DOC_MAX_AGE_SECS)
        || age < TimeDelta::seconds(-TEAM_GATE_CLOCK_SKEW_SECS)
    {
        return None;
    }

    let mut toggles = Map::new();
    if let Some(toggles_raw) = obj.get("toggles").and_then(Value::as_object) {
        for key in [
            "enabled",
            "step_down",
            "pace_exemptions",
            "enforce",
            "throttle",
            "failover",
        ] {
            if let Some(v) = toggles_raw.get(key).and_then(Value::as_bool) {
                toggles.insert(key.into(), Value::Bool(v));
            }
        }
    }

    let settings_raw = obj.get("settings").and_then(Value::as_object);
    let settings = json!({
        "hold_at_pct": settings_raw.and_then(|s| s.get("hold_at_pct")).cloned().unwrap_or(Value::Null),
        "reopen_margin_pts": settings_raw.and_then(|s| s.get("reopen_margin_pts")).cloned().unwrap_or(Value::Null),
    });

    let mut pools = Vec::new();
    match obj.get("pools") {
        Some(Value::Object(map)) => {
            let keys: BTreeMap<&String, &Value> = map.iter().collect();
            for (name, p_val) in keys {
                let Some(p) = p_val.as_object() else {
                    continue;
                };
                pools.push(project_team_gate_pool(name, p));
            }
        }
        Some(Value::Array(items)) => {
            for p_val in items {
                let Some(p) = p_val.as_object() else {
                    continue;
                };
                let name = p.get("name").and_then(Value::as_str).unwrap_or("unknown");
                pools.push(project_team_gate_pool(name, p));
            }
        }
        _ => {}
    }

    Some(json!({
        "available": true,
        "enabled": obj.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        "observed_at": redact_string(observed_at),
        "toggles": toggles,
        "settings": settings,
        "pools": pools,
    }))
}

fn project_team_gate_pool(name: &str, p: &Map<String, Value>) -> Value {
    let state = p
        .get("state")
        .and_then(Value::as_str)
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());
    let reason = p
        .get("reason")
        .and_then(Value::as_str)
        .map(redact_string)
        .unwrap_or_else(|| "unknown".to_owned());
    json!({
        "name": redact_string(name),
        "state": state,
        "reason": reason,
        "meter": p.get("meter").cloned().unwrap_or(Value::Null),
        "gap_pts": p.get("gap_pts").cloned().unwrap_or(Value::Null),
        "usage_percent": p.get("usage_percent").cloned().unwrap_or(Value::Null),
        "latched": p.get("latched").and_then(Value::as_bool).unwrap_or(false),
        "failover": p.get("failover").cloned().unwrap_or(Value::Null),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).unwrap()
    }

    fn at(offset_secs: i64) -> Value {
        json!((now() + TimeDelta::seconds(offset_secs)).to_rfc3339())
    }

    /// Write a gate document holding one pool, stamped `observed_at`, and read it back at `now()`.
    fn read(label: &str, observed_at: Option<Value>) -> Option<Value> {
        let dir = crate::storage::tests::temp_root(label);
        let mut doc = json!({"enabled": true, "pools": {"claude": {"state": "held"}}});
        if let Some(value) = observed_at {
            doc["observed_at"] = value;
        }
        std::fs::write(dir.join("team_gate.json"), doc.to_string()).unwrap();
        let gate = read_team_gate_at(&dir, now());
        let _ = std::fs::remove_dir_all(&dir);
        gate
    }

    #[test]
    fn fresh_observed_at_is_available() {
        for offset in [0, -TEAM_GATE_DOC_MAX_AGE_SECS, TEAM_GATE_CLOCK_SKEW_SECS] {
            let gate = read("fw-team-gate-fresh", Some(at(offset))).expect("current document");
            assert_eq!(gate["available"], true, "offset {offset}");
            assert_eq!(gate["observed_at"], at(offset), "offset {offset}");
            assert_eq!(gate["pools"][0]["state"], "held", "offset {offset}");
        }
    }

    #[test]
    fn stale_observed_at_is_unavailable() {
        for offset in [-TEAM_GATE_DOC_MAX_AGE_SECS - 1, -22 * 24 * 60 * 60] {
            assert_eq!(
                read("fw-team-gate-stale", Some(at(offset))),
                None,
                "offset {offset}"
            );
        }
    }

    #[test]
    fn missing_or_invalid_observed_at_is_unavailable() {
        for observed_at in [
            None,
            Some(Value::Null),
            Some(json!(1_800_000_000)),
            Some(json!("")),
            Some(json!("yesterday")),
            Some(json!("2027-01-15T08:00:00")),
        ] {
            let label = format!("{observed_at:?}");
            assert_eq!(read("fw-team-gate-invalid", observed_at), None, "{label}");
        }
    }

    #[test]
    fn future_observed_at_beyond_clock_skew_is_unavailable() {
        for offset in [TEAM_GATE_CLOCK_SKEW_SECS + 1, 24 * 60 * 60] {
            assert_eq!(
                read("fw-team-gate-future", Some(at(offset))),
                None,
                "offset {offset}"
            );
        }
    }
}
