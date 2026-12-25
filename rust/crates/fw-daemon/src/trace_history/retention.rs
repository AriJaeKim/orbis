//! Age and size bounds, and deletion on request.
#![forbid(unsafe_code)]

use fw_contract::trace_history::TraceRetentionPolicy;
use rusqlite::{Connection, params};

const DAY_MS: i64 = 86_400_000;

/// Drop rows past the age limit, then the oldest rows until the size limit holds.
pub(super) fn enforce(
    db: &mut Connection,
    policy: &TraceRetentionPolicy,
    now: i64,
) -> rusqlite::Result<usize> {
    let cutoff = now.saturating_sub(i64::from(policy.retention_days).saturating_mul(DAY_MS));
    let mut removed = db.execute("DELETE FROM entries WHERE updated_at < ?1", params![cutoff])?;
    let max = i64::try_from(policy.max_bytes).unwrap_or(i64::MAX);
    while db.query_row("SELECT bytes FROM usage", [], |row| row.get::<_, i64>(0))? > max {
        let oldest = db.execute(
            "DELETE FROM entries WHERE id =
             (SELECT id FROM entries ORDER BY updated_at, id LIMIT 1)",
            [],
        )?;
        if oldest == 0 {
            break;
        }
        removed += oldest;
    }
    Ok(removed)
}

/// Delete one thread's history, or everything. The log is truncated afterwards
/// so deleted text does not linger in it.
pub(super) fn delete(db: &mut Connection, thread_id: Option<&str>) -> rusqlite::Result<usize> {
    let removed = match thread_id {
        Some(id) => db.execute("DELETE FROM entries WHERE thread_id=?1", params![id])?,
        None => db.execute("DELETE FROM entries", [])?,
    };
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(removed)
}
