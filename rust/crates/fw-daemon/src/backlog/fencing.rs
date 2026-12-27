//! One high-water mark per database, independent of per-item claim tokens.
use rusqlite::{Connection, Transaction};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaleFenceEpoch {
    pub incoming: u64,
    pub current: u64,
}

/// Run inside the sink's IMMEDIATE transaction. Fixed-width big-endian blobs
/// preserve unsigned lease ordering even above SQLite's signed integer range.
pub(crate) fn advance(
    tx: &Transaction<'_>,
    incoming: u64,
) -> rusqlite::Result<Option<StaleFenceEpoch>> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS writer_fence (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
            max_fence_epoch BLOB NOT NULL CHECK(length(max_fence_epoch) = 8)
        ) STRICT;",
    )?;
    let advanced = tx.execute(
        "INSERT INTO writer_fence VALUES (1, ?1)
         ON CONFLICT(singleton) DO UPDATE SET max_fence_epoch = excluded.max_fence_epoch
         WHERE excluded.max_fence_epoch > writer_fence.max_fence_epoch",
        [incoming.to_be_bytes()],
    )?;
    if advanced != 0 {
        return Ok(None);
    }
    let current = current(tx)?;
    Ok((incoming < current).then_some(StaleFenceEpoch { incoming, current }))
}

pub(crate) fn current(conn: &Connection) -> rusqlite::Result<u64> {
    let bytes = conn.query_row(
        "SELECT max_fence_epoch FROM writer_fence WHERE singleton = 1",
        [],
        |row| row.get::<_, [u8; 8]>(0),
    )?;
    Ok(u64::from_be_bytes(bytes))
}
