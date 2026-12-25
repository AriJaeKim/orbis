//! Age and size bounds, and deletion on request.
#![forbid(unsafe_code)]

use fw_contract::trace_history::TraceRetentionPolicy;
use rusqlite::{Connection, TransactionBehavior, params};

const DAY_MS: i64 = 86_400_000;

/// Drop rows past the age limit, then the oldest rows until the size limit holds.
pub(super) fn enforce(
    db: &mut Connection,
    policy: &TraceRetentionPolicy,
    now: i64,
) -> rusqlite::Result<usize> {
    let cutoff = now.saturating_sub(i64::from(policy.retention_days).saturating_mul(DAY_MS));
    // One transaction, so readers never see a half-applied bound.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut removed = tx.execute("DELETE FROM entries WHERE updated_at < ?1", params![cutoff])?;
    let max = i64::try_from(policy.max_bytes).unwrap_or(i64::MAX);
    while tx.query_row("SELECT bytes FROM usage", [], |row| row.get::<_, i64>(0))? > max {
        let oldest = tx.execute(
            "DELETE FROM entries WHERE id =
             (SELECT id FROM entries ORDER BY updated_at, id LIMIT 1)",
            [],
        )?;
        if oldest == 0 {
            break;
        }
        removed += oldest;
    }
    tx.commit()?;
    Ok(removed)
}

/// Delete one thread's history, or everything. The log is truncated afterwards
/// so deleted text does not linger in it.
pub(super) fn delete(db: &mut Connection, thread_id: Option<&str>) -> rusqlite::Result<usize> {
    let removed = match thread_id {
        // Rows hold the redacted id, so match the same form.
        Some(id) => db.execute(
            "DELETE FROM entries WHERE thread_id=?1",
            params![super::store::field(id)],
        )?,
        None => db.execute("DELETE FROM entries", [])?,
    };
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    Ok(removed)
}
