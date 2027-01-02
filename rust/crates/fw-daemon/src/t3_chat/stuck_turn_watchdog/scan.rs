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
            row.get::<_, String>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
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
        items.entry((ordinal, item_id)).or_insert((item_type, status, parsed));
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
        let detail = payload
            .and_then(|p| p.get("error").or_else(|| p.get("code")).or_else(|| p.get("stderr")))
            .and_then(Value::as_str)
            .unwrap_or("");
        let sig = format!("{type_l}|{status_l}|{}|{detail}", exit_code.unwrap_or(-1));
        obs.error_hash = Some(fnv1a_64(&sig.as_bytes()[..sig.len().min(256)]));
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
mod tests {
    use super::*;
    use crate::t3_chat::MIN_EPOCH_MS;
    use crate::t3_chat::stuck_turn_watchdog::{
        MS_PER_SEC, run_page_with, run_pass_with,
        tests::{BASE_NOW_SECS, Fixture, THREAD_ID, iso, ok_receipt},
    };
    use serde_json::json;

    #[test]
    fn queued_restores_progress_past_both_caps_and_wrap_on_tied_timestamps() {
        let fix = Fixture::new("paged-restores");
        let db = fix.db();
        let dir = fix._daemon_dir.path();
        // The first page has no active runs. The next page fills the candidate
        // budget. All requests start with the same timestamp and ordinal.
        let count = MAX_QUEUED_ROWS_PER_SCAN + MAX_CANDIDATE_THREADS_PER_TICK as i64 + 1;
        db.execute(
            "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
             INSERT INTO orchestration_v2_projection_threads
             SELECT printf('mcp:launch:page-%03d', n), 'proj-1', 'Page', NULL, NULL, '{}' FROM seq",
            [count],
        ).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs
             SELECT 'queued-' || thread_id, thread_id, 2, 'codex', 'codex', 'queued', ?1, NULL, ?2
             FROM orchestration_v2_projection_threads WHERE thread_id LIKE 'mcp:launch:page-%'",
            [iso(BASE_NOW_SECS - 1200), json!({"freshContext": true}).to_string()],
        ).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs
             SELECT 'active-' || thread_id, thread_id, 1, 'codex', 'codex', 'running', ?1, NULL, ?2
             FROM orchestration_v2_projection_threads
             WHERE thread_id LIKE 'mcp:launch:page-%' AND thread_id > ?3",
            [iso(BASE_NOW_SECS - 2400), json!({"startedAt": iso(BASE_NOW_SECS - 2400)}).to_string(),
             format!("mcp:launch:page-{MAX_QUEUED_ROWS_PER_SCAN:03}")],
        ).unwrap();
        // SQLite puts NULL timestamps first. Both page boundaries fall
        // within that tie, with one non-null timestamp on the last page.
        db.execute(
            "UPDATE orchestration_v2_projection_runs SET requested_at = NULL
             WHERE status = 'queued' AND thread_id < ?1",
            [format!("mcp:launch:page-{count:03}")],
        ).unwrap();
        let mut cursor = None;
        assert!(collect_candidates(&db, dir, &mut cursor).is_empty());
        assert!(matches!(cursor, Some((SqlValue::Null, _, _))));
        assert_eq!(collect_candidates(&db, dir, &mut cursor).len(), MAX_CANDIDATE_THREADS_PER_TICK);
        // Removing the preceding row must not skip the last request.
        db.execute("UPDATE orchestration_v2_projection_runs SET status = 'cancelled' WHERE run_id = ?1",
                   [&cursor.as_ref().unwrap().2]).unwrap();
        let last = collect_candidates(&db, dir, &mut cursor);
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].thread_id, format!("mcp:launch:page-{count:03}"));
        assert!(cursor.is_none());
    }

    #[test]
    fn next_tick_recovers_stuck_thread_after_full_page_of_young_turns() {
        let fix = Fixture::new("watchdog-next-page");
        let now = BASE_NOW_SECS;
        setup_completed_and_active_runs(&fix, now);
        let db = fix.db();
        db.execute(
            "WITH RECURSIVE seq(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM seq WHERE n < ?1)
             INSERT INTO orchestration_v2_projection_threads
             SELECT printf('mcp:launch:young-%03d', n), 'proj-1', 'Young', NULL, NULL, '{}' FROM seq",
            [MAX_CANDIDATE_THREADS_PER_TICK as i64],
        ).unwrap();
        db.execute(
            "INSERT INTO orchestration_v2_projection_runs
             SELECT status || thread_id, thread_id, ordinal, 'codex', 'codex', status, ?1, NULL, payload
             FROM orchestration_v2_projection_threads CROSS JOIN
                (SELECT 'running' status, 1 ordinal, ?2 payload UNION ALL SELECT 'queued', 2, ?3)
             WHERE thread_id LIKE 'mcp:launch:young-%'",
            [iso(now - 3600), json!({"startedAt": iso(now - 30)}).to_string(),
             json!({"freshContext": true}).to_string()],
        ).unwrap();
        let cursor = std::sync::Mutex::default();
        let tick = || run_page_with(
            &fix.live, &fix.threads, WatchdogConfig::default(), || now * MS_PER_SEC, &cursor,
            |_, _, plan, recheck| {
                assert_eq!(plan.thread_id, THREAD_ID);
                assert!(recheck(false));
                ok_receipt(plan)
            },
        );
        let first = tick();
        assert_eq!(first.scanned, MAX_CANDIDATE_THREADS_PER_TICK);
        assert_eq!(first.restarted, 0);
        assert_eq!(tick().restarted, 1);
    }

    #[test]
    fn newest_active_ordinal_wins_and_is_rechecked_before_restart() {
        let fix = Fixture::new("watchdog-latest");
        let now = BASE_NOW_SECS;
        setup_completed_and_active_runs(&fix, now);
        for ordinal in 3..=20 {
            fix.insert_run(&format!("run-{ordinal}"), ordinal, "running", now - 2400,
                           json!({"startedAt": iso(now - 2400)}));
        }
        let report = run_pass_with(
            &fix.live, &fix.threads, WatchdogConfig::default(), now * MS_PER_SEC,
            |_, _, plan, recheck| {
                assert_eq!(plan.active_run_id, "run-20");
                assert!(recheck(false));
                fix.insert_run("newer", 21, "starting", now, json!({"startedAt": iso(now)}));
                assert!(!recheck(false));
                Err(crate::t3_chat::DeliveryError::NotSendable)
            },
        );
        assert_eq!(report.scanned, 1);
        assert_eq!(report.restarted, 0);
    }

    #[test]
    fn recently_updated_early_item_keeps_long_turn_live() {
        let fix = Fixture::new("watchdog-late-update");
        let now = BASE_NOW_SECS;
        setup_completed_and_active_runs(&fix, now);
        fix.insert_turn_item("recent", "run-active", 1, now - 5);
        for n in 2..=ACTIVITY_WINDOW_ROWS + 1 {
            fix.insert_turn_item(&format!("old-{n}"), "run-active", n, now - 1800);
        }
        let report = run_pass_with(
            &fix.live, &fix.threads, WatchdogConfig::default(), now * MS_PER_SEC,
            |_, _, _, _| panic!("recent activity must prevent recovery"),
        );
        assert_eq!(report.scanned, 1);
        assert_eq!(report.restarted, 0);
    }

    fn setup_completed_and_active_runs(fix: &Fixture, now_secs: i64) {
        let codex_sel = json!({"instanceId": "codex", "model": "gpt-6.3-astra"});
        fix.db()
            .execute(
                "INSERT INTO orchestration_v2_projection_runs
                 (run_id, thread_id, ordinal, provider, provider_instance_id, status, requested_at, completed_at, payload_json)
                 VALUES ('run-old', ?1, 0, 'codex', 'codex', 'completed', ?2, ?3, ?4)",
                rusqlite::params![
                    THREAD_ID,
                    iso(now_secs - 90 * 60),
                    iso(now_secs - 60 * 60),
                    json!({"startedAt": iso(now_secs - 90 * 60), "modelSelection": codex_sel}).to_string(),
                ],
            )
            .unwrap();
        fix.insert_run(
            "run-active",
            1,
            "running",
            now_secs - 40 * 60,
            json!({"startedAt": iso(now_secs - 40 * 60), "modelSelection": codex_sel}),
        );
        fix.insert_run(
            "run-queued",
            2,
            "queued",
            now_secs - 35 * 60,
            json!({"freshContext": true, "checkpointId": "ckpt-scope-1", "modelSelection": codex_sel}),
        );
        fix.save_bookmark("Fresh checkpoint", now_secs - 120);
    }

    #[test]
    fn leftover_open_subagent_on_completed_run_does_not_block_active_run() {
        let fix = Fixture::new("subagent-run-scope");
        let now_secs = BASE_NOW_SECS;
        setup_completed_and_active_runs(&fix, now_secs);
        fix.db()
            .execute_batch(
                "CREATE TABLE orchestration_v2_projection_subagents(
                    subagent_id TEXT PRIMARY KEY,
                    thread_id TEXT NOT NULL,
                    run_id TEXT,
                    status TEXT NOT NULL,
                    completed_at TEXT,
                    updated_at TEXT NOT NULL
                 );
                 INSERT INTO orchestration_v2_projection_subagents VALUES
                    ('sub-old', 'mcp:launch:watchdog-1', 'run-old', 'running', NULL, '2026-12-23T00:00:00Z'),
                    ('sub-active', 'mcp:launch:watchdog-1', 'run-active', 'running', NULL, '2026-12-23T00:00:00Z');",
            )
            .unwrap();

        // An open subagent on the active run MUST block the watchdog.
        let blocked = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, _, _| panic!("active run open subagent must block watchdog"),
        );
        assert_eq!(blocked.scanned, 0);
        assert_eq!(blocked.restarted, 0);

        // Completing the active run's subagent leaves `sub-old` (on completed `run-old`)
        // with `completed_at IS NULL`; it MUST NOT block the active run candidate.
        fix.db()
            .execute(
                "UPDATE orchestration_v2_projection_subagents
                 SET completed_at = ?1, status = 'completed'
                 WHERE subagent_id = 'sub-active'",
                [iso(now_secs - 15 * 60)],
            )
            .unwrap();
        let allowed = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, plan, recheck| {
                assert!(recheck(false), "leftover subagent on completed run must not fail recheck");
                ok_receipt(plan)
            },
        );
        assert_eq!(allowed.scanned, 1);
        assert_eq!(allowed.restarted, 1);
    }

    #[test]
    fn leftover_unresolved_runtime_request_on_completed_run_node_does_not_block_active_run() {
        let fix = Fixture::new("runtime-req-run-scope");
        let now_secs = BASE_NOW_SECS;
        setup_completed_and_active_runs(&fix, now_secs);
        fix.db()
            .execute_batch(
                r#"CREATE TABLE orchestration_v2_projection_nodes(
                    node_id TEXT PRIMARY KEY,
                    thread_id TEXT NOT NULL,
                    run_id TEXT
                 );
                 CREATE TABLE orchestration_v2_projection_runtime_requests(
                    runtime_request_id TEXT PRIMARY KEY,
                    thread_id TEXT NOT NULL,
                    node_id TEXT NOT NULL,
                    status TEXT NOT NULL,
                    resolved_at TEXT,
                    payload_json TEXT NOT NULL DEFAULT '{"responseCapability":{"type":"live"}}'
                 );
                 INSERT INTO orchestration_v2_projection_nodes VALUES
                    ('node-old', 'mcp:launch:watchdog-1', 'run-old'),
                    ('node-active', 'mcp:launch:watchdog-1', 'run-active');
                 INSERT INTO orchestration_v2_projection_runtime_requests
                    (runtime_request_id, thread_id, node_id, status, resolved_at) VALUES
                    ('req-old', 'mcp:launch:watchdog-1', 'node-old', 'pending', NULL),
                    ('req-active', 'mcp:launch:watchdog-1', 'node-active', 'pending', NULL);"#,
            )
            .unwrap();

        // An unresolved runtime request on the active run's node MUST block the watchdog.
        let blocked = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, _, _| panic!("active run unresolved runtime request must block watchdog"),
        );
        assert_eq!(blocked.scanned, 0);
        assert_eq!(blocked.restarted, 0);

        // Resolving the active run's request leaves `req-old` unresolved on `run-old`'s node;
        // it MUST NOT block the active run candidate.
        fix.db()
            .execute(
                "UPDATE orchestration_v2_projection_runtime_requests
                 SET resolved_at = ?1, status = 'resolved'
                 WHERE runtime_request_id = 'req-active'",
                [iso(now_secs - 10 * 60)],
            )
            .unwrap();
        let allowed = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            now_secs * MS_PER_SEC,
            |_, _, plan, recheck| {
                assert!(
                    recheck(false),
                    "leftover runtime request on completed run node must not fail recheck"
                );
                ok_receipt(plan)
            },
        );
        assert_eq!(allowed.scanned, 1);
        assert_eq!(allowed.restarted, 1);
    }

    #[test]
    fn integer_timestamps_below_epoch_ms_floor_fail_closed() {
        let secs = BASE_NOW_SECS;
        let ms = secs * MS_PER_SEC;
        assert_eq!(parse_json_timestamp_ms(&Value::from(secs)), None);
        assert_eq!(parse_json_timestamp_ms(&Value::from(MIN_EPOCH_MS - 1)), None);
        assert_eq!(parse_json_timestamp_ms(&Value::from(0)), None);
        assert_eq!(parse_json_timestamp_ms(&Value::from(-1)), None);
        assert_eq!(parse_json_timestamp_ms(&Value::from(secs.to_string())), None);
        assert_eq!(parse_json_timestamp_ms(&Value::from(MIN_EPOCH_MS)), Some(MIN_EPOCH_MS));
        assert_eq!(parse_json_timestamp_ms(&Value::from(ms)), Some(ms));
        assert_eq!(parse_json_timestamp_ms(&Value::from(ms.to_string())), Some(ms));
        assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(secs)), None);
        assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(MIN_EPOCH_MS - 1)), None);
        assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(MIN_EPOCH_MS)), Some(MIN_EPOCH_MS));
        assert_eq!(parse_sql_timestamp_ms(&SqlValue::Integer(ms)), Some(ms));
        assert_eq!(
            parse_sql_timestamp_ms(&SqlValue::Text("2026-12-23T00:00:00Z".into())),
            Some(1_797_984_000_000)
        );

        // End-to-end: an active run with seconds-precision `startedAt` fails closed.
        let fix = Fixture::new("seconds-started-at");
        fix.insert_run("run-sec", 1, "running", secs - 60, json!({"startedAt": secs - 60}));
        fix.insert_run("run-q", 2, "queued", secs - 30, json!({"freshContext": true}));
        fix.save_bookmark("Fresh checkpoint", secs - 10);
        let report = run_pass_with(
            &fix.live,
            &fix.threads,
            WatchdogConfig::default(),
            ms,
            |_, _, _, _| panic!("seconds-precision startedAt must fail closed"),
        );
        assert_eq!(report.scanned, 0);
        assert_eq!(report.restarted, 0);
    }
}
