//! Opening, migrating and pruning `delivery-obligations.sqlite3`.
use super::{DATABASE, LOCK, MAX_SETTLED_ROWS, OBLIGATION_MAX_AGE_MS, SETTLED_RETENTION_MS};
use rusqlite::{Connection, OpenFlags, TransactionBehavior, params};
use std::path::Path;

pub(super) const USER_VERSION: i64 = 1;

// `last_code` and `reason` hold closed enum names only. The length checks keep
// message text, credentials and raw upstream errors out even if a caller errs.
const V1_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS delivery_obligations(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    obligation_id TEXT NOT NULL UNIQUE,
    transport TEXT NOT NULL,
    message_id TEXT NOT NULL,
    target TEXT NOT NULL,
    generation INTEGER NOT NULL CHECK(generation >= 0),
    state TEXT NOT NULL CHECK(state IN ('pending','attempting','retry_wait','unconfirmed',
        'delivered','dead_letter','cancelled')),
    attempts INTEGER NOT NULL DEFAULT 0 CHECK(attempts >= 0),
    last_code TEXT CHECK(length(last_code) <= 32),
    probe INTEGER NOT NULL DEFAULT 0 CHECK(probe IN (0,1)),
    possible_duplicate INTEGER NOT NULL DEFAULT 0 CHECK(possible_duplicate IN (0,1)),
    next_attempt_ms INTEGER,
    owner_pid INTEGER, owner_start_s INTEGER, owner_epoch TEXT, owner_heartbeat_ms INTEGER,
    created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, settled_ms INTEGER,
    UNIQUE(transport, message_id, target, generation)
) STRICT;
CREATE INDEX IF NOT EXISTS delivery_obligations_state ON delivery_obligations(state, next_attempt_ms);
CREATE INDEX IF NOT EXISTS delivery_obligations_target ON delivery_obligations(target, seq);
CREATE TABLE IF NOT EXISTS dead_targets(
    target TEXT PRIMARY KEY, code TEXT NOT NULL CHECK(length(code) <= 32),
    first_seen_ms INTEGER NOT NULL, last_checked_ms INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS delivery_holds(
    target TEXT NOT NULL, provider TEXT NOT NULL,
    reason TEXT NOT NULL CHECK(reason IN ('authentication','billing')),
    started_ms INTEGER NOT NULL, until_ms INTEGER NOT NULL,
    PRIMARY KEY(target, provider)
) STRICT;
CREATE TABLE IF NOT EXISTS delivery_settings(
    id INTEGER PRIMARY KEY CHECK(id = 1),
    chain_window_s INTEGER NOT NULL, max_chain_hops INTEGER NOT NULL,
    repeat_window_s INTEGER NOT NULL, max_identical_payloads INTEGER NOT NULL,
    auth_hold_s INTEGER NOT NULL
) STRICT;";

/// Layout version, refusing one written by a newer peer. Never write to that
/// file, switch its journal or lower its version.
fn known_version(db: &Connection) -> rusqlite::Result<i64> {
    let version = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > USER_VERSION {
        return Err(rusqlite::Error::IntegralValueOutOfRange(0, version));
    }
    Ok(version)
}

/// Settings for every connection. `secure_delete` overwrites deleted rows, so message
/// IDs and targets do not stay in free pages.
const CONNECTION_PRAGMAS: &str =
    "PRAGMA busy_timeout=5000; PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON;";

/// Open the ledger and apply additive migrations. The sidecar lock is taken
/// before the write transaction and released before this returns.
pub(super) fn connect(dir: &Path) -> rusqlite::Result<Connection> {
    let path = dir.join(DATABASE);
    let unavailable = |_| rusqlite::Error::InvalidPath(path.clone());
    crate::storage::verify_dir_no_reparse(dir).map_err(unavailable)?;
    // Serialize the first WAL switch across both daemon processes.
    let _init = crate::storage::store_lock(&dir.join(LOCK)).map_err(unavailable)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        crate::storage::regular_exists_no_follow(&dir.join(format!("{DATABASE}{suffix}")))
            .map_err(unavailable)?;
    }
    let mut connection = Connection::open_with_flags(
        &path,
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    connection.execute_batch(CONNECTION_PRAGMAS)?;
    known_version(&connection)?;
    connection.execute_batch("PRAGMA journal_mode=WAL;")?;
    let db = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if known_version(&db)? < 1 {
        db.execute_batch(V1_SCHEMA)?;
        db.pragma_update(None, "user_version", USER_VERSION)?;
    }
    // Also install on existing v1 stores. The implicit rowid is seq.
    db.execute_batch(
        "CREATE INDEX IF NOT EXISTS delivery_settled ON delivery_obligations(settled_ms)
         WHERE settled_ms IS NOT NULL",
    )?;
    db.commit()?;
    Ok(connection)
}

/// Whether the ledger exists. Reads never create it.
pub(super) fn exists(dir: &Path) -> rusqlite::Result<bool> {
    let path = dir.join(DATABASE);
    crate::storage::verify_dir_no_reparse(dir)
        .and_then(|()| crate::storage::regular_exists_no_follow(&path))
        .map_err(|_| rusqlite::Error::InvalidPath(path))
}

/// Drop settled rows past retention, then the oldest beyond the row cap. The cap
/// spares every settled row while its message is young enough for `ensure` to queue
/// it again, so a delivered message is never sent twice.
pub(super) fn prune(db: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    let expired = db.execute(
        "DELETE FROM delivery_obligations WHERE settled_ms IS NOT NULL AND settled_ms < ?1",
        [now_ms.saturating_sub(SETTLED_RETENTION_MS)],
    )?;
    let excess = db.execute(
        "DELETE FROM delivery_obligations WHERE settled_ms IS NOT NULL AND (settled_ms,seq) <= (
            SELECT settled_ms,seq FROM delivery_obligations WHERE settled_ms IS NOT NULL
            ORDER BY settled_ms DESC, seq DESC LIMIT 1 OFFSET ?1)
         AND NOT (state IN ('delivered','dead_letter','cancelled') AND created_ms > ?2)",
        params![MAX_SETTLED_ROWS, now_ms.saturating_sub(OBLIGATION_MAX_AGE_MS)],
    )?;
    db.execute("DELETE FROM delivery_holds WHERE until_ms <= ?1 OR started_ms > ?1", [now_ms])?;
    Ok(expired + excess)
}

pub(crate) fn maintain_store(dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(dir, DATABASE, |path, flags| {
        let db = Connection::open_with_flags(path, flags)?;
        db.execute_batch(CONNECTION_PRAGMAS)?;
        let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version == USER_VERSION {
            prune(&db, chrono::Utc::now().timestamp_millis())?;
        }
        Ok(db)
    })
}

#[test]
fn settled_boundary_counts_ties_and_preserves_unsettled_rows() {
    let dir = crate::storage::tests::TempDir::new("ledger-boundary");
    let db = connect(dir.path()).unwrap();
    let now = SETTLED_RETENTION_MS;
    for (start, end, removed) in [
        (1, MAX_SETTLED_ROWS - 1, 0),
        (MAX_SETTLED_ROWS, MAX_SETTLED_ROWS, 0),
        (MAX_SETTLED_ROWS + 1, MAX_SETTLED_ROWS + 3, 2),
    ] {
        db.execute(
            "WITH RECURSIVE n(i) AS (SELECT ?1 UNION ALL SELECT i+1 FROM n WHERE i < ?2)
             INSERT INTO delivery_obligations(obligation_id,transport,message_id,target,
                generation,state,created_ms,updated_ms,settled_ms)
             SELECT 'o'||i,'t3','m'||i,'one',0,
                CASE WHEN i=?3 THEN 'pending' ELSE 'delivered' END,0,0,
                CASE WHEN i!=?3 THEN ?4 END FROM n",
            params![start, end, MAX_SETTLED_ROWS + 3, now],
        ).unwrap();
        assert_eq!(prune(&db, now).unwrap(), removed);
        let kept = db.prepare("SELECT seq FROM delivery_obligations ORDER BY seq").unwrap()
            .query_map([], |r| r.get::<_, i64>(0)).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert_eq!(kept, (removed as i64 + 1..=end).collect::<Vec<_>>());
    }
}
