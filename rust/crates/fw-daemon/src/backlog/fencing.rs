//! Stale-write fencing: one high-water mark per database for lease epochs, and a
//! token per claim of an item.
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Value, json};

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

/// Claim columns and tables added after the first ledger, without a rebuild.
pub(super) fn migrate_claims(conn: &Connection) -> rusqlite::Result<()> {
    // Which leader event each item last took, and whether successors have it.
    // `prior` is the item before an unconfirmed change. `unreported` marks a
    // claim whose lease ID never reached its claimant.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS replicated_claims (
            item_id TEXT PRIMARY KEY REFERENCES backlog_items(id),
            term INTEGER NOT NULL, rev INTEGER NOT NULL, node TEXT, acked INTEGER NOT NULL,
            prior TEXT, unreported INTEGER NOT NULL DEFAULT 0, staged TEXT
        );",
    )?;
    let missing = || {
        conn.prepare("SELECT 1 FROM pragma_table_info('backlog_items') WHERE name='claim_fence_epoch'")?
            .exists([])
            .map(|found| !found)
    };
    if !missing()? {
        return Ok(());
    }
    // Another process may have added it while this one waited for the lock.
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    if missing()? {
        tx.execute_batch("ALTER TABLE backlog_items ADD COLUMN claim_fence_epoch INTEGER NOT NULL DEFAULT 0")?;
    }
    tx.commit()
}

/// Goes up by one with every claim of an item, and never down.
pub(super) fn fence_epoch(conn: &Connection, id: &str) -> rusqlite::Result<i64> {
    conn.query_row("SELECT claim_fence_epoch FROM backlog_items WHERE id=?", [id], |r| r.get(0))
}

/// Takes an optional positive token out of a request. Older clients send none.
fn take_token(request: &mut Value, name: &str) -> super::Result<Option<i64>> {
    match request.as_object_mut().and_then(|r| r.remove(name)) {
        None | Some(Value::Null) => Ok(None),
        Some(token) => token.as_i64().filter(|n| *n > 0).map(Some).ok_or(super::Error::Invalid),
    }
}

pub(super) fn take_fence(request: &mut Value) -> super::Result<Option<i64>> {
    take_token(request, "claim_fence_epoch")
}

/// Refuses a request made for another leader term, before anything changes.
pub(super) fn check_leader(request: &mut Value, term: u64) -> super::Result<()> {
    match take_token(request, "leader_epoch")?.map(i64::unsigned_abs) {
        Some(incoming) if incoming != term => {
            Err(super::Error::StaleFenceEpoch(StaleFenceEpoch { incoming, current: term }))
        }
        _ => Ok(()),
    }
}

/// Refuses a write from an earlier claim. Runs in the transaction that does the write.
pub(super) fn stale_fence(tx: &Transaction, id: &str, token: i64) -> super::Result<Option<(u16, Value)>> {
    let current = fence_epoch(tx, id)?;
    if token == current {
        return Ok(None);
    }
    let status: String = tx.query_row("SELECT status FROM backlog_items WHERE id=?", [id], |r| r.get(0))?;
    let body = json!({"error": "stale_fencing_token", "id": id, "status": status, "claim_fence_epoch": current});
    Ok(Some((409, body)))
}
