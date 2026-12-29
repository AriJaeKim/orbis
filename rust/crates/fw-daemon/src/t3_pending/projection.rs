//! Read-only queries on T3's database, for one proven schema version.
use super::{ApprovalAvailability, Interaction};
use crate::t3_chat::{self, ACTIVE};
use fw_core::storage::VerifiedDir;
use rusqlite::{Connection, ErrorCode, OptionalExtension, params};
use std::path::Path;

/// T3's newest migration when these row shapes were checked. Another version may change what a
/// field means, so its requests are shown but cannot be answered.
pub(super) const PROVEN_MIGRATION: i64 = 190;
pub(super) const MAX_ROWS: usize = 256;
const MAX_PAYLOAD_BYTES: i64 = 64 * 1024;
const MAX_TITLE_CHARS: i64 = 160;
const MAX_INSTANCE_BYTES: usize = 128;

/// One request with the turn item that holds its text. Payloads are raw JSON.
pub(super) struct Row {
    pub request_id: String,
    pub thread_id: String,
    pub node_id: String,
    pub run_id: String,
    pub project_id: String,
    pub kind: String,
    pub created_at: String,
    pub thread_title: String,
    pub project_title: String,
    pub payload: Option<String>,
    pub item: Option<Item>,
}

pub(super) struct Item {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub payload: String,
}

pub(super) struct Page {
    pub rows: Vec<Row>,
    /// More requests exist than were read.
    pub truncated: bool,
    /// False when T3 has a pending request that has no usable link to an active run.
    pub complete: bool,
    pub proven: bool,
}

/// T3's own ID for this installation. It survives restarts and port changes.
pub(super) fn instance(dir: &Path) -> Option<String> {
    let bytes = VerifiedDir::strict(dir).ok()?.bounded_read("environment-id", MAX_INSTANCE_BYTES).ok()?;
    let id = String::from_utf8(bytes).ok()?.trim().to_owned();
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic())).then_some(id)
}

/// Open requests, or only the one named `request`. The snapshot is closed on return.
pub(super) fn pending(dir: &Path, request: Option<&str>) -> Result<Page, ApprovalAvailability> {
    t3_chat::open(dir).and_then(|db| read_pending(&db, request)).map_err(|error| availability(&error))
}

fn availability(error: &rusqlite::Error) -> ApprovalAvailability {
    match error {
        rusqlite::Error::SqlInputError { .. } => ApprovalAvailability::Unsupported,
        // SQLite reports a missing table with its generic code.
        _ if error.sqlite_error_code() == Some(ErrorCode::Unknown) => ApprovalAvailability::Unsupported,
        _ => ApprovalAvailability::Unavailable,
    }
}

fn read_pending(db: &Connection, request: Option<&str>) -> rusqlite::Result<Page> {
    let sql = format!(
        "SELECT q.runtime_request_id, q.thread_id, q.node_id, n.run_id, t.project_id, q.kind, q.created_at,
                t.title, t.project, CASE WHEN length(CAST(q.payload_json AS BLOB)) <= ?1 THEN q.payload_json END
         FROM orchestration_v2_projection_runtime_requests AS q
         JOIN orchestration_v2_projection_nodes AS n ON n.node_id = q.node_id AND n.thread_id = q.thread_id
         JOIN orchestration_v2_projection_runs AS r ON r.run_id = n.run_id AND r.thread_id = q.thread_id
         JOIN {THREADS} ON t.thread_id = q.thread_id
         WHERE q.resolved_at IS NULL AND q.status = 'pending' AND r.completed_at IS NULL
           AND (?2 IS NULL OR q.runtime_request_id = ?2)
         ORDER BY q.thread_id, q.runtime_request_id LIMIT ?3",
        THREADS = threads(),
    );
    let mut rows = db
        .prepare(&sql)?
        .query_map(params![MAX_PAYLOAD_BYTES, request, MAX_ROWS as i64 + 1], row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let truncated = rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    attach_items(db, &mut rows)?;
    let complete = truncated || request.is_some() || {
        let open: i64 = db.query_row(
            &format!(
                "SELECT count(*) FROM orchestration_v2_projection_runtime_requests AS q
                 JOIN {} ON t.thread_id = q.thread_id WHERE q.resolved_at IS NULL AND q.status = 'pending'",
                threads()
            ),
            [],
            |r| r.get(0),
        )?;
        usize::try_from(open).is_ok_and(|open| open == rows.len())
    };
    Ok(Page { rows, truncated, complete, proven: proven(db)? })
}

/// Requests that T3 recently closed. A missing row is not evidence, so only these count.
pub(super) fn closed(dir: &Path) -> Result<Vec<Row>, ApprovalAvailability> {
    let read = |db: Connection| {
        // An archived thread's request is still closed, so the thread's own state is ignored.
        let mut rows = db
            .prepare(
                "SELECT q.runtime_request_id, q.thread_id, q.node_id, n.run_id, t.project_id, q.kind, q.created_at,
                        '', '', CASE WHEN length(CAST(q.payload_json AS BLOB)) <= ?1 THEN q.payload_json END
                 FROM orchestration_v2_projection_runtime_requests AS q
                 JOIN orchestration_v2_projection_nodes AS n ON n.node_id = q.node_id AND n.thread_id = q.thread_id
                 JOIN orchestration_v2_projection_threads AS t ON t.thread_id = q.thread_id
                 WHERE q.resolved_at IS NOT NULL AND q.status IN ('resolved', 'cancelled')
                 ORDER BY q.resolved_at DESC, q.runtime_request_id LIMIT ?2",
            )?
            .query_map(params![MAX_PAYLOAD_BYTES, MAX_ROWS as i64], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        attach_items(&db, &mut rows)?;
        // Another schema version might use these words differently.
        Ok(if proven(&db)? { rows } else { Vec::new() })
    };
    t3_chat::open(dir).and_then(read).map_err(|error| availability(&error))
}

/// Threads and projects that are neither archived nor deleted.
fn threads() -> String {
    format!(
        "(SELECT t.thread_id, t.project_id, substr(t.title, 1, {MAX_TITLE_CHARS}) AS title,
          substr(p.title, 1, {MAX_TITLE_CHARS}) AS project{ACTIVE}) AS t"
    )
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        request_id: r.get(0)?,
        thread_id: r.get(1)?,
        node_id: r.get(2)?,
        run_id: r.get::<_, Option<String>>(3)?.unwrap_or_default(),
        project_id: r.get(4)?,
        kind: r.get(5)?,
        created_at: r.get(6)?,
        thread_title: r.get(7)?,
        project_title: r.get(8)?,
        payload: r.get(9)?,
        item: None,
    })
}

/// Attach the one request item on each request's node. Two such items are ambiguous, so neither
/// is used.
fn attach_items(db: &Connection, rows: &mut [Row]) -> rusqlite::Result<()> {
    let mut statement = db.prepare(
        "SELECT turn_item_id, type, status, payload_json,
                (SELECT count(*) FROM orchestration_v2_projection_turn_items AS o
                 WHERE o.node_id = ?1 AND o.type IN ('user_input_request', 'approval_request'))
         FROM orchestration_v2_projection_turn_items
         WHERE node_id = ?1 AND thread_id = ?2 AND run_id = ?3
           AND type IN ('user_input_request', 'approval_request')
           AND length(CAST(payload_json AS BLOB)) <= ?4 LIMIT 1",
    )?;
    for row in rows {
        row.item = statement
            .query_row(params![row.node_id, row.thread_id, row.run_id, MAX_PAYLOAD_BYTES], |r| {
                let item = Item { id: r.get(0)?, kind: r.get(1)?, status: r.get(2)?, payload: r.get(3)? };
                Ok((r.get::<_, i64>(4)? == 1).then_some(item))
            })
            .optional()?
            .flatten();
    }
    Ok(())
}

fn proven(db: &Connection) -> rusqlite::Result<bool> {
    let version: Option<i64> =
        db.query_row("SELECT max(migration_id) FROM effect_sql_migrations", [], |r| r.get(0))?;
    Ok(version == Some(PROVEN_MIGRATION))
}

pub(super) fn interaction(db: &Connection, thread: &str) -> rusqlite::Result<Interaction> {
    if t3_chat::active_question(db, thread)? {
        return Ok(Interaction::Live);
    }
    // Older T3 databases have no request table. Their waiting runs still show.
    let requests: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table'
          AND name = 'orchestration_v2_projection_runtime_requests')",
        [],
        |r| r.get(0),
    )?;
    let pending = requests
        && db.query_row(
            // A leftover from a finished run is harmless only if that run alone could take the answer.
            "SELECT EXISTS(SELECT 1 FROM orchestration_v2_projection_runtime_requests AS q
              WHERE q.thread_id = ?1 AND q.resolved_at IS NULL AND q.status = 'pending'
                AND NOT (json_extract(q.payload_json, '$.responseCapability.type') IS 'live'
                  AND EXISTS(SELECT 1 FROM orchestration_v2_projection_nodes AS n
                    JOIN orchestration_v2_projection_runs AS r ON r.run_id = n.run_id AND r.thread_id = q.thread_id
                    WHERE n.node_id = q.node_id AND n.thread_id = q.thread_id AND r.completed_at IS NOT NULL)))",
            [thread],
            |r| r.get(0),
        )?;
    Ok(if pending { Interaction::Idle } else { Interaction::None })
}
