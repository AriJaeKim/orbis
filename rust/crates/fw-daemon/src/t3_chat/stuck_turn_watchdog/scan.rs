//! Read-only SQLite scanner for T3 threads with queued `freshContext=true` restores.
use super::{CandidateTurn, WatchdogConfig, elapsed_secs};
use crate::t3_chat::{active_question, sendable, valid};
use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, types::Value as SqlValue};
use serde_json::Value;
use std::{collections::HashSet, path::Path};

const MAX_CANDIDATE_THREADS_PER_TICK: usize = 32;
const MAX_QUEUED_ROWS_PER_SCAN: i64 = 256;
const MAX_CHECKPOINT_ID_BYTES: usize = 256;

pub(super) fn collect_candidates(db: &Connection, daemon_dir: &Path) -> Vec<CandidateTurn> {
    let sql = "SELECT r.thread_id, r.run_id, r.requested_at, r.payload_json \
         FROM orchestration_v2_projection_runs r \
         JOIN orchestration_v2_projection_threads t ON t.thread_id = r.thread_id \
         JOIN projection_projects p ON p.project_id = t.project_id \
         WHERE r.completed_at IS NULL AND r.status = 'queued' \
           AND json_valid(r.payload_json) \
           AND json_extract(r.payload_json, '$.freshContext') = 1 \
           AND t.archived_at IS NULL AND t.deleted_at IS NULL \
           AND p.archived_at IS NULL AND p.deleted_at IS NULL \
         ORDER BY r.requested_at ASC, r.ordinal ASC \
         LIMIT ?1";
    let Ok(mut stmt) = db.prepare(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([MAX_QUEUED_ROWS_PER_SCAN], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(3)?,
        ))
    }) else {
        return Vec::new();
    };
    let mut seen_threads = HashSet::new();
    let mut candidates = Vec::new();
    for row in rows.flatten() {
        let (thread_id, queued_run_id, payload_raw) = row;
        if candidates.len() >= MAX_CANDIDATE_THREADS_PER_TICK {
            break;
        }
        let Ok(payload) = serde_json::from_str::<Value>(&payload_raw) else {
            continue;
        };
        if payload.get("freshContext").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        if !valid(&thread_id) || !seen_threads.insert(thread_id.clone()) {
            continue;
        }
        if !sendable(daemon_dir, &thread_id) {
            continue;
        }
        if !matches!(active_question(db, &thread_id), Ok(false)) {
            continue;
        }
        let Some((active_run_id, active_started_at_ms)) = find_active_run(db, &thread_id) else {
            continue;
        };
        if !matches!(has_in_flight_work(db, &thread_id, &active_run_id), Ok(false)) {
            continue;
        }
        let Ok(last_activity_ms) =
            latest_activity_ms(db, &thread_id, &active_run_id, active_started_at_ms)
        else {
            continue;
        };
        let queued_checkpoint_id = extract_checkpoint_id(&payload);
        candidates.push(CandidateTurn {
            thread_id,
            active_run_id,
            active_started_at_ms,
            last_activity_ms,
            queued_run_id,
            queued_checkpoint_id,
        });
    }
    candidates
}

pub(super) fn verify_candidate_still_stuck(
    db: &Connection,
    thread_id: &str,
    active_run_id: &str,
    queued_run_id: &str,
    config: WatchdogConfig,
    now_ms: i64,
) -> bool {
    let thread_active = db
        .query_row(
            "SELECT EXISTS( \
                 SELECT 1 \
                 FROM orchestration_v2_projection_threads t \
                 JOIN projection_projects p ON p.project_id = t.project_id \
                 WHERE t.thread_id = ?1 \
                   AND t.archived_at IS NULL AND t.deleted_at IS NULL \
                   AND p.archived_at IS NULL AND p.deleted_at IS NULL \
             )",
            [thread_id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if !thread_active || !matches!(active_question(db, thread_id), Ok(false)) {
        return false;
    }
    let queued_still_waiting = db
        .query_row(
            "SELECT EXISTS( \
                 SELECT 1 \
                 FROM orchestration_v2_projection_runs \
                 WHERE run_id = ?1 AND thread_id = ?2 \
                   AND completed_at IS NULL AND status = 'queued' \
                   AND json_valid(payload_json) \
                   AND json_extract(payload_json, '$.freshContext') = 1 \
             )",
            [queued_run_id, thread_id],
            |row| row.get::<_, bool>(0),
        )
        .unwrap_or(false);
    if !queued_still_waiting {
        return false;
    }
    let Some(active_payload_raw) = db
        .query_row(
            "SELECT payload_json \
             FROM orchestration_v2_projection_runs \
             WHERE run_id = ?1 AND thread_id = ?2 \
               AND completed_at IS NULL \
               AND status IN ('running', 'starting', 'preparing')",
            [active_run_id, thread_id],
            |row| row.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
    else {
        return false;
    };
    let Ok(active_payload) = serde_json::from_str::<Value>(&active_payload_raw) else {
        return false;
    };
    let Some(active_started_at_ms) = parse_active_started_at_ms(&active_payload) else {
        return false;
    };
    if elapsed_secs(now_ms, active_started_at_ms) < config.stuck_turn_age_secs {
        return false;
    }
    if !matches!(has_in_flight_work(db, thread_id, active_run_id), Ok(false)) {
        return false;
    }
    let Ok(last_activity_ms) =
        latest_activity_ms(db, thread_id, active_run_id, active_started_at_ms)
    else {
        return false;
    };
    elapsed_secs(now_ms, active_started_at_ms.max(last_activity_ms)) >= config.stuck_turn_idle_secs
}

fn find_active_run(db: &Connection, thread_id: &str) -> Option<(String, i64)> {
    let row = db
        .query_row(
            "SELECT run_id, payload_json \
             FROM orchestration_v2_projection_runs \
             WHERE thread_id = ?1 AND completed_at IS NULL \
               AND status IN ('running', 'starting', 'preparing') \
             ORDER BY ordinal ASC LIMIT 1",
            [thread_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()
        .ok()??;
    let (run_id, payload_raw) = row;
    let payload: Value = serde_json::from_str(&payload_raw).ok()?;
    let started_at_ms = parse_active_started_at_ms(&payload)?;
    Some((run_id, started_at_ms))
}

fn parse_active_started_at_ms(payload: &Value) -> Option<i64> {
    payload
        .get("startedAt")
        .and_then(parse_json_timestamp_ms)
        .or_else(|| payload.get("workStartedAt").and_then(parse_json_timestamp_ms))
}

fn has_in_flight_work(
    db: &Connection,
    thread_id: &str,
    active_run_id: &str,
) -> rusqlite::Result<bool> {
    let item_in_flight: bool = db.query_row(
        "SELECT EXISTS( \
             SELECT 1 \
             FROM orchestration_v2_projection_turn_items \
             WHERE run_id = ?1 \
               AND ( \
                   status = 'waiting' \
                   OR ( \
                       status IN ('running', 'pending') \
                       AND type NOT IN ('todo_list', 'notification') \
                   ) \
               ) \
         )",
        [active_run_id],
        |row| row.get(0),
    )?;
    if item_in_flight {
        return Ok(true);
    }
    if table_exists(db, "orchestration_v2_projection_subagents")? {
        let subagent_in_flight: bool = db.query_row(
            "SELECT EXISTS( \
                 SELECT 1 \
                 FROM orchestration_v2_projection_subagents \
                 WHERE thread_id = ?1 AND completed_at IS NULL \
             )",
            [thread_id],
            |row| row.get(0),
        )?;
        if subagent_in_flight {
            return Ok(true);
        }
    }
    if table_exists(db, "orchestration_v2_projection_runtime_requests")? {
        let request_in_flight: bool = db.query_row(
            "SELECT EXISTS( \
                 SELECT 1 \
                 FROM orchestration_v2_projection_runtime_requests \
                 WHERE thread_id = ?1 AND resolved_at IS NULL \
             )",
            [thread_id],
            |row| row.get(0),
        )?;
        if request_in_flight {
            return Ok(true);
        }
    }
    Ok(false)
}

fn latest_activity_ms(
    db: &Connection,
    thread_id: &str,
    active_run_id: &str,
    started_at_ms: i64,
) -> rusqlite::Result<i64> {
    let mut latest = started_at_ms;
    // Fail closed if `orchestration_v2_projection_turn_items` cannot be read.
    let mut item_stmt = db.prepare(
        "SELECT updated_at, payload_json \
         FROM orchestration_v2_projection_turn_items \
         WHERE run_id = ?1 \
         ORDER BY ordinal DESC LIMIT 16",
    )?;
    let item_rows = item_stmt.query_map([active_run_id], |row| {
        Ok((row.get::<_, SqlValue>(0)?, row.get::<_, Option<String>>(1)?))
    })?;
    for row in item_rows {
        let (updated_at, payload_raw) = row?;
        if let Some(ms) = parse_sql_timestamp_ms(&updated_at) {
            latest = latest.max(ms);
        }
        if let Some(raw) = payload_raw
            && let Ok(payload) = serde_json::from_str::<Value>(&raw)
        {
            for key in ["completedAt", "updatedAt", "startedAt"] {
                if let Some(ms) = payload.get(key).and_then(parse_json_timestamp_ms) {
                    latest = latest.max(ms);
                }
            }
        }
    }
    if table_exists(db, "orchestration_v2_projection_messages")?
        && let Some(val) = db
            .query_row(
                "SELECT updated_at FROM orchestration_v2_projection_messages \
                 WHERE thread_id = ?1 AND run_id = ?2 AND role = 'assistant' \
                 ORDER BY updated_at DESC LIMIT 1",
                [thread_id, active_run_id],
                |row| row.get::<_, SqlValue>(0),
            )
            .optional()?
        && let Some(ms) = parse_sql_timestamp_ms(&val)
    {
        latest = latest.max(ms);
    }
    Ok(latest)
}

fn table_exists(db: &Connection, table_name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table_name],
        |row| row.get(0),
    )
}

fn extract_checkpoint_id(payload: &Value) -> Option<String> {
    [
        "checkpointId",
        "restoreAttemptId",
        "checkpoint_id",
        "restore_attempt_id",
    ]
    .into_iter()
    .find_map(|key| payload.get(key).and_then(Value::as_str))
    .map(str::trim)
    .filter(|s| !s.is_empty() && s.len() <= MAX_CHECKPOINT_ID_BYTES && !s.chars().any(char::is_control))
    .map(str::to_owned)
}

fn parse_json_timestamp_ms(val: &Value) -> Option<i64> {
    if let Some(n) = val.as_i64() {
        return Some(n);
    }
    parse_str_timestamp_ms(val.as_str()?.trim())
}

fn parse_sql_timestamp_ms(val: &SqlValue) -> Option<i64> {
    match val {
        SqlValue::Integer(n) => Some(*n),
        SqlValue::Text(s) => parse_str_timestamp_ms(s.trim()),
        _ => None,
    }
}

fn parse_str_timestamp_ms(raw: &str) -> Option<i64> {
    if raw.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(raw)
        .ok()
        .map(|dt| dt.timestamp_millis())
        .or_else(|| raw.parse::<i64>().ok())
}
