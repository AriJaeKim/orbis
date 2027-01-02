//! Read-only SQLite scanner for T3 threads with queued `freshContext=true` restores.
use super::{CandidateTurn, WatchdogConfig, elapsed_secs};
use crate::immune_ddca::{DdcaConfig, DdcaContext, DdcaObservation, DdcaRunState, fnv1a_64};
use crate::t3_chat::{parse_json_timestamp_ms, parse_sql_timestamp_ms, sendable, valid};
use crate::t3_pending::{Interaction, interaction};
use rusqlite::{Connection, OptionalExtension, types::Value as SqlValue};
use serde_json::Value;
use std::{collections::HashSet, path::Path};

const MAX_CANDIDATE_THREADS_PER_TICK: usize = 32;
const MAX_QUEUED_ROWS_PER_SCAN: i64 = 256;
const ACTIVITY_WINDOW_ROWS: i64 = 16;
const MAX_CHECKPOINT_ID_BYTES: usize = 256;

// Keep the full sort key between ticks. An offset would skip restores when
// earlier rows finish, and a timestamp alone would skip ties.
pub(super) type Cursor = Option<(SqlValue, i64, String)>;

/// Combined fingerprint of `statev2.sqlite`, its `-wal` file, and the WAL-index
/// header bytes in `-shm` so ANY main-DB or WAL commit invalidates an empty-queue cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DbWalStamp {
    main: crate::storage::FileStamp,
    wal: Option<crate::storage::FileStamp>,
    shm_hdr: Option<[u8; 48]>,
}

pub(super) fn db_wal_stamp(userdata: &Path) -> Option<DbWalStamp> {
    use std::io::Read;
    let now = std::time::SystemTime::now();
    let journal = userdata.join("statev2.sqlite-journal");
    if !matches!(crate::storage::regular_exists_no_follow(&journal), Ok(false)) {
        return None;
    }
    let main = crate::storage::file_stamp(&userdata.join("statev2.sqlite"))?;
    let wal_path = userdata.join("statev2.sqlite-wal");
    let wal = match crate::storage::regular_exists_no_follow(&wal_path) {
        Ok(false) => None,
        Ok(true) => Some(crate::storage::file_stamp(&wal_path)?),
        Err(_) => return None,
    };
    let shm_path = userdata.join("statev2.sqlite-shm");
    let shm_hdr = match crate::storage::regular_exists_no_follow(&shm_path) {
        Ok(false) => None,
        Ok(true) => {
            let mut file = std::fs::File::open(&shm_path).ok()?;
            let mut hdr = [0u8; 48];
            file.read_exact(&mut hdr).ok()?;
            Some(hdr)
        }
        Err(_) => return None,
    };
    // Without a WAL index only the main file shows a commit, and one inside the same
    // file-system tick leaves its stamp unchanged. Do not open the file to read the change
    // counter: on Unix, closing it would drop this process's SQLite locks.
    if shm_hdr.is_none() && !main.settled(now) {
        return None;
    }
    Some(DbWalStamp { main, wal, shm_hdr })
}

#[cfg(test)]
pub(super) fn collect_candidates(
    db: &Connection,
    daemon_dir: &Path,
    cursor: &mut Cursor,
) -> Vec<CandidateTurn> {
    collect_candidates_counted(db, daemon_dir, cursor).0
}

/// Candidates and the number of queued rows seen. A failed scan never reports zero rows.
pub(super) fn collect_candidates_counted(
    db: &Connection,
    daemon_dir: &Path,
    cursor: &mut Cursor,
) -> (Vec<CandidateTurn>, usize) {
    let sql = "SELECT r.thread_id, r.run_id, r.requested_at, r.payload_json, r.ordinal \
         FROM orchestration_v2_projection_runs r \
         JOIN orchestration_v2_projection_threads t ON t.thread_id = r.thread_id \
         JOIN projection_projects p ON p.project_id = t.project_id \
         WHERE r.completed_at IS NULL AND r.status = 'queued' \
           AND json_valid(r.payload_json) \
           AND json_extract(r.payload_json, '$.freshContext') = 1 \
           AND t.archived_at IS NULL AND t.deleted_at IS NULL \
           AND p.archived_at IS NULL AND p.deleted_at IS NULL \
           AND (NOT ?1 OR r.requested_at > ?2 OR (?2 IS NULL AND r.requested_at IS NOT NULL) \
                OR (r.requested_at IS ?2 AND (r.ordinal, r.run_id) > (?3, ?4))) \
         ORDER BY r.requested_at, r.ordinal, r.run_id \
         LIMIT ?5";
    let Ok(mut stmt) = db.prepare(sql) else {
        return (Vec::new(), 1);
    };
    let has_cursor = cursor.is_some();
    let (at, ordinal, id) = cursor.take().unwrap_or((SqlValue::Null, 0, String::new()));
    let args = rusqlite::params![has_cursor, at, ordinal, id, MAX_QUEUED_ROWS_PER_SCAN + 1];
    let Ok(mut rows) = stmt.query(args) else {
        return (Vec::new(), 1);
    };
    let mut seen_threads = HashSet::new();
    let mut candidates = Vec::new();
    let mut last = None;
    let mut scanned = 0usize;
    loop {
        let row = match rows.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            // An unfinished scan never proves that the queue is empty.
            Err(_) => return (candidates, scanned.max(1)),
        };
        // The lookahead row belongs to the next page. On exhaustion wrap
        // to the oldest queued restore, including previously busy threads.
        if scanned as i64 == MAX_QUEUED_ROWS_PER_SCAN || candidates.len() == MAX_CANDIDATE_THREADS_PER_TICK {
            *cursor = last;
            break;
        }
        scanned += 1;
        let (Ok(at), Ok(ordinal), Ok(queued_run_id)) = (row.get(2), row.get(4), row.get::<_, String>(1)) else {
            continue;
        };
        last = Some((at, ordinal, queued_run_id.clone()));
        let (Ok(thread_id), Ok(payload_raw)) = (row.get::<_, String>(0), row.get::<_, String>(3)) else {
            continue;
        };
        let Ok(payload) = serde_json::from_str::<Value>(&payload_raw) else { continue; };
        if payload.get("freshContext").and_then(Value::as_bool) != Some(true)
            || !valid(&thread_id) || !seen_threads.insert(thread_id.clone())
            || !sendable(daemon_dir, &thread_id)
            || !matches!(interaction(db, &thread_id), Ok(Interaction::None))
        {
            continue;
        }
        let Some((active_run_id, active_started_at_ms)) = find_active_run(db, &thread_id) else { continue; };
        if !matches!(has_in_flight_work(db, &thread_id, &active_run_id), Ok(false)) { continue; }
        let Ok((last_activity_ms, ddca)) = latest_activity_and_ddca(db, &thread_id, &active_run_id, active_started_at_ms) else {
            continue;
        };
        let queued_checkpoint_id = extract_checkpoint_id(&payload);
        candidates.push(CandidateTurn {
            thread_id, active_run_id, active_started_at_ms, last_activity_ms,
            queued_run_id, queued_checkpoint_id, ddca: Some(ddca),
        });
    }
    (candidates, scanned)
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
    if !thread_active || !matches!(interaction(db, thread_id), Ok(Interaction::None)) {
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
    let Some((current_id, active_started_at_ms)) = find_active_run(db, thread_id) else {
        return false;
    };
    if current_id != active_run_id {
        return false;
    }
    if elapsed_secs(now_ms, active_started_at_ms) < config.stuck_turn_age_secs {
        return false;
    }
    if !matches!(has_in_flight_work(db, thread_id, active_run_id), Ok(false)) {
        return false;
    }
    let Ok((last_activity_ms, _)) =
        latest_activity_and_ddca(db, thread_id, active_run_id, active_started_at_ms)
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
             ORDER BY ordinal DESC, run_id DESC LIMIT 1",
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
    // Scope to the active run so leftover open subagent rows from finished runs
    // do not disable the watchdog on this thread. Fall back to thread-wide check
    // (fail closed) only if the `run_id` column is absent.
    if table_exists(db, "orchestration_v2_projection_subagents")? {
        let subagent_in_flight: bool =
            if column_exists(db, "orchestration_v2_projection_subagents", "run_id")? {
                db.query_row(
                    "SELECT EXISTS( \
                         SELECT 1 \
                         FROM orchestration_v2_projection_subagents \
                         WHERE thread_id = ?1 AND run_id = ?2 AND completed_at IS NULL \
                     )",
                    [thread_id, active_run_id],
                    |row| row.get(0),
                )?
            } else {
                db.query_row(
                    "SELECT EXISTS( \
                         SELECT 1 \
                         FROM orchestration_v2_projection_subagents \
                         WHERE thread_id = ?1 AND completed_at IS NULL \
                     )",
                    [thread_id],
                    |row| row.get(0),
                )?
            };
        if subagent_in_flight {
            return Ok(true);
        }
    }
    if table_exists(db, "orchestration_v2_projection_runtime_requests")? {
        // Scope via `node_id -> orchestration_v2_projection_nodes.run_id` when
        // that schema is present; otherwise fall back to thread-wide (fail closed).
        let run_scoped = table_exists(db, "orchestration_v2_projection_nodes")?
            && column_exists(db, "orchestration_v2_projection_runtime_requests", "node_id")?
            && column_exists(db, "orchestration_v2_projection_nodes", "node_id")?
            && column_exists(db, "orchestration_v2_projection_nodes", "run_id")?;
        let request_in_flight: bool = if run_scoped {
            db.query_row(
                "SELECT EXISTS( \
                     SELECT 1 \
                     FROM orchestration_v2_projection_runtime_requests q \
                     JOIN orchestration_v2_projection_nodes n ON n.node_id = q.node_id \
                     WHERE q.thread_id = ?1 AND n.run_id = ?2 AND q.resolved_at IS NULL \
                 )",
                [thread_id, active_run_id],
                |row| row.get(0),
            )?
        } else {
            db.query_row(
                "SELECT EXISTS( \
                     SELECT 1 \
                     FROM orchestration_v2_projection_runtime_requests \
                     WHERE thread_id = ?1 AND resolved_at IS NULL \
                 )",
                [thread_id],
                |row| row.get(0),
            )?
        };
        if request_in_flight {
            return Ok(true);
        }
    }
    Ok(false)
}

fn latest_activity_and_ddca(
    db: &Connection,
    thread_id: &str,
    active_run_id: &str,
    started_at_ms: i64,
) -> rusqlite::Result<(i64, DdcaContext)> {
    let mut latest = started_at_ms;
    // Fail closed if `orchestration_v2_projection_turn_items` cannot be read.
    // A low-ordinal tool can finish after newer items. Check both bounded
    // windows, preserving payload timestamps from the newest ordinals.
    let mut item_stmt = db.prepare(
        "SELECT * FROM (SELECT turn_item_id, ordinal, type, status, updated_at, payload_json \
             FROM orchestration_v2_projection_turn_items WHERE run_id = ?1 \
             ORDER BY ordinal DESC LIMIT ?2) \
         UNION ALL SELECT * FROM (SELECT turn_item_id, ordinal, type, status, updated_at, payload_json \
             FROM orchestration_v2_projection_turn_items WHERE run_id = ?1 \
             ORDER BY updated_at DESC, ordinal DESC LIMIT ?2)",
    )?;
    let item_rows = item_stmt.query_map(rusqlite::params![active_run_id, ACTIVITY_WINDOW_ROWS], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, Option<i64>>(1)?.unwrap_or_default(),
            row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            row.get::<_, SqlValue>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut items = std::collections::BTreeMap::new();
    for row in item_rows {
        let (item_id, ordinal, item_type, status, updated_at, payload_raw) = row?;
        if let Some(ms) = parse_sql_timestamp_ms(&updated_at) {
            latest = latest.max(ms);
        }
        let parsed = payload_raw.as_deref().and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        if let Some(payload) = &parsed {
            for key in ["completedAt", "updatedAt", "startedAt"] {
                if let Some(ms) = payload.get(key).and_then(parse_json_timestamp_ms) {
                    latest = latest.max(ms);
                }
            }
        }
        let key_id = if item_id.is_empty() {
            format!("null:{:016x}", fnv1a_64(payload_raw.as_deref().unwrap_or_default().as_bytes()))
        } else {
            item_id
        };
        items.entry((ordinal, key_id)).or_insert((item_type, status, parsed));
    }
    let mut ddca = DdcaRunState::new();
    let cfg = DdcaConfig::default();
    for (item_type, status, payload) in items.into_values() {
        ddca.observe_event(item_to_ddca_obs(&item_type, &status, payload.as_ref()), cfg);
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
    Ok((latest, ddca.context()))
}

fn item_to_ddca_obs(item_type: &str, status: &str, payload: Option<&Value>) -> DdcaObservation {
    let status_l = status.to_ascii_lowercase();
    let type_l = item_type.to_ascii_lowercase();
    let exit_code = payload.and_then(|p| p.get("exitCode")).and_then(Value::as_i64);
    let tokens_spent_delta = payload
        .and_then(|p| p.get("tokens").or_else(|| p.get("tokenCount")).or_else(|| p.get("tokensUsed")))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let state_hash = payload
        .and_then(|p| p.get("stateHash").or_else(|| p.get("diffHash")).or_else(|| p.get("fileHash")))
        .and_then(Value::as_str)
        .map(|s| fnv1a_64(s.as_bytes()));
    let is_failed = matches!(status_l.as_str(), "failed" | "error" | "crashed" | "timed_out")
        || exit_code.is_some_and(|c| c != 0);
    let mut obs = DdcaObservation { tokens_spent_delta, state_hash, ..DdcaObservation::default() };
    if is_failed {
        let tool_name = payload
            .and_then(|p| p.get("toolName").or_else(|| p.get("tool_name")))
            .and_then(Value::as_str)
            .unwrap_or("");
        let input_h = bounded_value_hash(payload.and_then(|p| p.get("input").or_else(|| p.get("command"))));
        let output_h = bounded_value_hash(payload.and_then(|p| p.get("output")));
        let detail = payload
            .and_then(|p| p.get("error").or_else(|| p.get("code")).or_else(|| p.get("stderr")))
            .and_then(Value::as_str)
            .unwrap_or("");
        let sig = format!(
            "{type_l}|{status_l}|{}|{:016x}|{input_h:016x}|{output_h:016x}|{:016x}",
            exit_code.unwrap_or(-1), bounded_str_hash(tool_name), bounded_str_hash(detail),
        );
        obs.error_hash = Some(fnv1a_64(sig.as_bytes()));
        if status_l == "crashed" || detail.to_ascii_lowercase().contains("panic") {
            obs.panic_or_crash_events = 1;
        } else {
            obs.error_burst_events = 1;
        }
    } else if status_l == "completed" {
        obs.novel_tool_completions = 1;
        let is_prog = ["file", "edit", "patch", "write", "test"].iter().any(|k| type_l.contains(k))
            || payload.and_then(|p| p.get("verified")).and_then(Value::as_bool) == Some(true);
        obs.verified_file_or_test_progress = u32::from(is_prog);
        obs.clean_pass_events = u32::from(exit_code == Some(0));
        obs.progress_units_delta = 1 + obs.verified_file_or_test_progress + obs.clean_pass_events;
    }
    obs
}

fn bounded_str_hash(s: &str) -> u64 {
    let b = s.as_bytes();
    if b.len() <= 512 { return fnv1a_64(b); }
    let mut buf = [0u8; 520];
    buf[..8].copy_from_slice(&(b.len() as u64).to_le_bytes());
    buf[8..264].copy_from_slice(&b[..256]);
    buf[264..520].copy_from_slice(&b[b.len() - 256..]);
    fnv1a_64(&buf)
}

fn bounded_value_hash(val: Option<&Value>) -> u64 {
    struct Cap(Vec<u8>);
    impl std::io::Write for Cap {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let rem = 512usize.saturating_sub(self.0.len());
            if rem == 0 { return Err(std::io::ErrorKind::WriteZero.into()); }
            let take = rem.min(buf.len());
            self.0.extend_from_slice(&buf[..take]);
            if take < buf.len() { Err(std::io::ErrorKind::WriteZero.into()) } else { Ok(take) }
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    match val {
        None | Some(Value::Null) => 0,
        Some(Value::String(s)) => bounded_str_hash(s),
        Some(other) => {
            let mut cap = Cap(Vec::with_capacity(128));
            let _ = serde_json::to_writer(&mut cap, other);
            fnv1a_64(&cap.0)
        }
    }
}

fn table_exists(db: &Connection, table_name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1)",
        [table_name],
        |row| row.get(0),
    )
}

fn column_exists(db: &Connection, table_name: &str, column_name: &str) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
        [table_name, column_name],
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

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
