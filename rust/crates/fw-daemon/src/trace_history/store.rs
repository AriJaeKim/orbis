//! Schema, redacting writes and paged reads for `trace-history.sqlite3`.
#![forbid(unsafe_code)]

use std::{path::Path, time::Duration};

use fw_contract::trace_history::{TraceDetailPage, TraceRetentionPolicy, TraceSummaryRow};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, TransactionBehavior, params};

use super::{Timing, TraceRecord, UNKNOWN};
use crate::ports::diff_redaction::redact_multiline;
use crate::ports::maintenance::{StoreOutcome, maintain_with_opener};

pub(super) const FILE_NAME: &str = "trace-history.sqlite3";
/// Charged per row on top of its text, so tiny rows cannot grow without bound.
pub(super) const ROW_OVERHEAD: u64 = 256;
const MAX_FIELD_CHARS: usize = 256;
const MAX_LIST_ROWS: usize = 200;
const MAX_PAGE_BYTES: u64 = 1024 * 1024;

// `output` stays the last column so list reads never walk its overflow pages.
// `usage` holds the running total the size bound is checked against.
const SCHEMA: &str = "
PRAGMA trusted_schema=OFF;
PRAGMA secure_delete=ON;
PRAGMA auto_vacuum=FULL;
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA journal_size_limit=4194304;
CREATE TABLE IF NOT EXISTS entries (
 id INTEGER PRIMARY KEY AUTOINCREMENT,
 thread_id TEXT NOT NULL, run_id TEXT NOT NULL, call_id TEXT NOT NULL,
 tool_name TEXT NOT NULL, state TEXT NOT NULL, host TEXT NOT NULL,
 started_at INTEGER, finished_at INTEGER, start_elapsed_ms INTEGER, duration_ms INTEGER,
 updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
 output BLOB
);
CREATE INDEX IF NOT EXISTS entries_call ON entries(run_id, call_id);
CREATE INDEX IF NOT EXISTS entries_thread ON entries(thread_id, id);
CREATE INDEX IF NOT EXISTS entries_age ON entries(updated_at, id);
CREATE TABLE IF NOT EXISTS policy (id INTEGER PRIMARY KEY CHECK(id=1),
 enabled INTEGER NOT NULL, retention_days INTEGER NOT NULL, max_bytes INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS usage (id INTEGER PRIMARY KEY CHECK(id=1), bytes INTEGER NOT NULL);
INSERT OR IGNORE INTO usage VALUES (1, 0);
CREATE TRIGGER IF NOT EXISTS entries_added AFTER INSERT ON entries BEGIN
 UPDATE usage SET bytes = bytes + new.bytes; END;
CREATE TRIGGER IF NOT EXISTS entries_removed AFTER DELETE ON entries BEGIN
 UPDATE usage SET bytes = bytes - old.bytes; END;
CREATE TRIGGER IF NOT EXISTS entries_resized AFTER UPDATE OF bytes ON entries BEGIN
 UPDATE usage SET bytes = bytes - old.bytes + new.bytes; END;
";

const SUMMARY: &str = "id, thread_id, run_id, tool_name, state, duration_ms, \
    length(output), host, started_at, finished_at";

/// Whether the database is there. A link or other non-file in its place is refused.
pub(super) fn exists(path: &Path) -> rusqlite::Result<bool> {
    let refused = |_| rusqlite::Error::InvalidPath(path.into());
    if let Some(dir) = path.parent() {
        crate::storage::verify_dir_no_reparse(dir).map_err(refused)?;
    }
    let mut found = false;
    for suffix in ["-wal", "-shm", "-journal", ""] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        found = crate::storage::regular_exists_no_follow(Path::new(&name)).map_err(refused)?;
    }
    Ok(found)
}

/// Maintenance opens the existing file only; it never creates it or its schema.
pub(crate) fn maintain_store(state_dir: &Path) -> StoreOutcome {
    maintain_with_opener(state_dir, FILE_NAME, |path, flags| {
        Connection::open_with_flags(path, flags)
    })
}

pub(super) fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch(SCHEMA)?;
    Ok(db)
}

pub(super) fn load_policy(db: &Connection) -> rusqlite::Result<Option<TraceRetentionPolicy>> {
    db.query_row(
        "SELECT enabled, retention_days, max_bytes FROM policy",
        [],
        |row| {
            Ok(TraceRetentionPolicy {
                enabled: row.get(0)?,
                retention_days: row.get(1)?,
                max_bytes: u64::try_from(row.get::<_, i64>(2)?).unwrap_or_default(),
            })
        },
    )
    .optional()
}

pub(super) fn save_policy(db: &Connection, policy: &TraceRetentionPolicy) -> rusqlite::Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO policy VALUES (1, ?1, ?2, ?3)",
        params![
            policy.enabled,
            policy.retention_days,
            i64::try_from(policy.max_bytes).unwrap_or(i64::MAX)
        ],
    )?;
    Ok(())
}

fn scrub_text(raw: &str) -> String {
    let secrets_clean = redact_multiline(raw);
    let home = crate::ports::paths::default_home_dir();
    let home = home.as_ref().map(|p| p.to_string_lossy());
    fw_core::redact::scrub_home_paths_cow(&secrets_clean, home.as_deref()).into_owned()
}

/// Redact, then bound. Redaction runs on the whole text so a cut cannot split a secret or path.
pub(super) fn field(raw: &str) -> String {
    let clean: String = scrub_text(raw).chars().take(MAX_FIELD_CHARS).collect();
    if clean.is_empty() {
        UNKNOWN.to_owned()
    } else {
        clean
    }
}

fn char_floor(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

pub(super) fn record(
    db: &mut Connection,
    policy: &TraceRetentionPolicy,
    record: &TraceRecord<'_>,
    now: i64,
) -> rusqlite::Result<()> {
    let run_id = field(record.run_id);
    let call_id = field(record.call_id);
    let thread_id = record.thread_id.map_or_else(|| UNKNOWN.to_owned(), field);
    let tool_name = record.tool_name.map_or_else(|| UNKNOWN.to_owned(), field);
    let state = field(record.state);
    let host = crate::host_label::local().map_or_else(|| UNKNOWN.to_owned(), field);
    let fixed = [&thread_id, &run_id, &call_id, &tool_name, &state, &host]
        .iter()
        .map(|text| text.len())
        .sum::<usize>() as u64
        + ROW_OVERHEAD;
    // The row must fit the limit on its own, or retention would drop it at once.
    let output = record.output.map(|raw| {
        let mut clean = scrub_text(raw);
        let room = policy.max_bytes.saturating_sub(fixed);
        clean.truncate(char_floor(
            &clean,
            usize::try_from(room).unwrap_or(usize::MAX),
        ));
        clean.into_bytes()
    });
    let elapsed = match record.timing {
        Timing::Turn(value) => value.filter(|v| *v > 0).and_then(|v| i64::try_from(v).ok()),
        Timing::Wall => None,
    };
    let bytes =
        i64::try_from(fixed + output.as_ref().map_or(0, |o| o.len() as u64)).unwrap_or(i64::MAX);

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let latest = tx
        .query_row(
            "SELECT id, finished_at IS NOT NULL, started_at, start_elapsed_ms FROM entries
             WHERE run_id=?1 AND call_id=?2 ORDER BY id DESC LIMIT 1",
            params![run_id, call_id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, Option<i64>>(2)?,
                    row.get::<_, Option<i64>>(3)?,
                ))
            },
        )
        .optional()?;
    match (record.finished, latest) {
        // Producers repeat a call while its input streams.
        (false, Some((_, false, _, _))) => {}
        // A subagent runs once, so a late "starting" after its result is stale.
        (false, Some((_, true, _, _))) if call_id == "subagent" => {}
        // The first result stands.
        (true, Some((_, true, _, _))) => {}
        (true, Some((id, false, started_at, start_elapsed))) => {
            let duration = match record.timing {
                Timing::Turn(_) => elapsed.zip(start_elapsed).map(|(end, start)| end - start),
                Timing::Wall => started_at.map(|start| now - start),
            }
            .filter(|ms| *ms >= 0);
            tx.execute(
                "UPDATE entries SET state=?2, finished_at=?3, duration_ms=?4, updated_at=?3,
                 bytes=?5, output=?6 WHERE id=?1",
                params![id, state, now, duration, bytes, output],
            )?;
        }
        (finished, _) => {
            tx.execute(
                "INSERT INTO entries (thread_id, run_id, call_id, tool_name, state, host,
                 started_at, finished_at, start_elapsed_ms, updated_at, bytes, output)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    thread_id,
                    run_id,
                    call_id,
                    tool_name,
                    state,
                    host,
                    (!finished).then_some(now),
                    finished.then_some(now),
                    elapsed.filter(|_| !finished),
                    now,
                    bytes,
                    output
                ],
            )?;
        }
    }
    tx.commit()
}

fn summary(row: &Row<'_>) -> rusqlite::Result<TraceSummaryRow> {
    let unsigned = |value: Option<i64>| value.and_then(|v| u64::try_from(v).ok());
    Ok(TraceSummaryRow {
        id: row.get(0)?,
        thread_id: row.get(1)?,
        run_id: row.get(2)?,
        tool_name: row.get(3)?,
        state: row.get(4)?,
        duration_ms: unsigned(row.get(5)?),
        output_bytes: unsigned(row.get(6)?),
        host: row.get(7)?,
        started_at: row.get(8)?,
        finished_at: row.get(9)?,
    })
}

pub(super) fn list(
    db: &Connection,
    thread_id: Option<&str>,
    before_id: Option<i64>,
    limit: usize,
) -> rusqlite::Result<Vec<TraceSummaryRow>> {
    let thread_id = thread_id.map(field);
    let filter = if thread_id.is_some() {
        "thread_id=?3"
    } else {
        "?3 IS NULL"
    };
    let mut query = db.prepare(&format!(
        "SELECT {SUMMARY} FROM entries WHERE id < ?1 AND {filter} ORDER BY id DESC LIMIT ?2"
    ))?;
    let rows = query.query_map(
        params![
            before_id.unwrap_or(i64::MAX),
            limit.clamp(1, MAX_LIST_ROWS) as i64,
            thread_id
        ],
        summary,
    )?;
    rows.collect()
}

fn is_continuation(byte: u8) -> bool {
    byte & 0xC0 == 0x80
}

pub(super) fn detail(
    db: &Connection,
    id: i64,
    offset: u64,
    limit: u64,
) -> rusqlite::Result<Option<TraceDetailPage>> {
    let limit = limit.clamp(1, MAX_PAGE_BYTES);
    let start = i64::try_from(offset).unwrap_or(i64::MAX - 1);
    // A few spare bytes let both ends move to a character boundary.
    let found = db
        .query_row(
            &format!("SELECT {SUMMARY}, substr(output, ?2, ?3) FROM entries WHERE id=?1"),
            params![id, start.saturating_add(1), limit as i64 + 8],
            |row| Ok((summary(row)?, row.get::<_, Option<Vec<u8>>>(10)?)),
        )
        .optional()?;
    let Some((summary, raw)) = found else {
        return Ok(None);
    };
    let total = summary.output_bytes;
    let raw = raw.unwrap_or_default();
    let skip = raw.iter().take_while(|b| is_continuation(**b)).count();
    let window = &raw[skip..];
    let mut end = window.len().min(limit as usize);
    while end > 0 && end < window.len() && is_continuation(window[end]) {
        end -= 1;
    }
    // A limit smaller than one character still has to make progress.
    if end == 0 && !window.is_empty() {
        end = 1;
        while end < window.len() && is_continuation(window[end]) {
            end += 1;
        }
    }
    let offset = offset.saturating_add(skip as u64).min(total.unwrap_or(0));
    Ok(Some(TraceDetailPage {
        output_chunk: String::from_utf8_lossy(&window[..end]).into_owned(),
        offset,
        limit,
        total_bytes: total,
        has_more: total.is_some_and(|total| offset + (end as u64) < total),
        summary,
    }))
}
