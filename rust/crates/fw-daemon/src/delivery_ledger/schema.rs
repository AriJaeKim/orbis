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
/// All three deletes commit together in one immediate transaction.
pub(super) fn prune(db: &Connection, now_ms: i64) -> rusqlite::Result<usize> {
    if !db.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let tx = rusqlite::Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let expired = tx.execute(
        "DELETE FROM delivery_obligations WHERE settled_ms IS NOT NULL AND settled_ms < ?1",
        [now_ms.saturating_sub(SETTLED_RETENTION_MS)],
    )?;
    let excess = tx.execute(
        "DELETE FROM delivery_obligations WHERE settled_ms IS NOT NULL AND (settled_ms,seq) <= (
            SELECT settled_ms,seq FROM delivery_obligations WHERE settled_ms IS NOT NULL
            ORDER BY settled_ms DESC, seq DESC LIMIT 1 OFFSET ?1)
         AND NOT (state IN ('delivered','dead_letter','cancelled') AND created_ms > ?2)",
        params![MAX_SETTLED_ROWS, now_ms.saturating_sub(OBLIGATION_MAX_AGE_MS)],
    )?;
    tx.execute("DELETE FROM delivery_holds WHERE until_ms <= ?1 OR started_ms > ?1", [now_ms])?;
    tx.commit()?;
    Ok(expired + excess)
}

fn healthy_cache<T>(f: impl FnOnce(&mut std::collections::BTreeMap<std::path::PathBuf, bool>) -> T) -> T {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Mutex;
    static VERIFIED: Mutex<BTreeMap<PathBuf, bool>> = Mutex::new(BTreeMap::new());
    let mut map = VERIFIED.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut map)
}

pub(crate) fn maintain_store(dir: &Path) -> crate::db_maintenance::StoreOutcome {
    maintain_store_with_budget(dir, crate::ports::maintenance::QUICK_CHECK_BUDGET)
}

fn maintain_store_with_budget(
    dir: &Path,
    check_budget: std::time::Duration,
) -> crate::db_maintenance::StoreOutcome {
    use crate::ports::maintenance::{
        MAINTENANCE_BUSY_TIMEOUT, StoreOutcome, cannot_open_hint, hint_for,
        maintain, sidecar_path,
    };
    use fw_core::coach_sqlite::{self, Health};
    use rusqlite::ffi;

    let refused = StoreOutcome::Failed { hint: cannot_open_hint() };
    let failed = |err: rusqlite::Error| StoreOutcome::Failed {
        hint: crate::user_facing_errors::database_error(&err),
    };
    let path = dir.join(DATABASE);
    if crate::storage::verify_dir_no_reparse(dir).is_err() {
        return refused;
    }
    match crate::storage::regular_exists_no_follow(&path) {
        Ok(false) => return StoreOutcome::SkippedMissing,
        Ok(true) => {}
        Err(_) => return refused,
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if crate::storage::regular_exists_no_follow(&sidecar_path(&path, suffix)).is_err() {
            return refused;
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = match Connection::open_with_flags(&path, flags) {
        Ok(conn) => conn,
        Err(err) => return failed(err),
    };
    if let Err(err) = conn
        .busy_timeout(MAINTENANCE_BUSY_TIMEOUT)
        .and_then(|()| conn.pragma_update(None, "trusted_schema", "OFF"))
        .and_then(|()| conn.pragma_update(None, "secure_delete", "ON"))
    {
        return failed(err);
    }
    let health = if healthy_cache(|m| m.get(&path).copied().unwrap_or(false)) {
        Health::Healthy
    } else {
        match coach_sqlite::quick_check(&mut conn, check_budget) {
            Ok(h) => {
                if h == Health::Healthy {
                    healthy_cache(|m| m.insert(path.clone(), true));
                }
                h
            }
            Err(err) => return failed(err),
        }
    };
    match health {
        Health::Damaged => {
            let probe = conn.pragma_query_value(None, "schema_version", |r| r.get::<_, i64>(0));
            let not_a_database = probe
                .is_err_and(|e| e.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase));
            return StoreOutcome::Failed {
                hint: hint_for(if not_a_database { ffi::SQLITE_NOTADB } else { ffi::SQLITE_CORRUPT }),
            };
        }
        Health::Unchecked => {
            return StoreOutcome::Failed { hint: hint_for(ffi::SQLITE_BUSY) };
        }
        Health::Healthy => {}
    }
    let version: i64 = match conn.query_row("PRAGMA user_version", [], |row| row.get(0)) {
        Ok(v) => v,
        Err(err) => return failed(err),
    };
    if version != USER_VERSION {
        return StoreOutcome::Failed { hint: hint_for(ffi::SQLITE_SCHEMA) };
    }
    if let Err(err) = prune(&conn, chrono::Utc::now().timestamp_millis()) {
        return failed(err);
    }
    maintain(&conn).map_or_else(failed, StoreOutcome::Maintained)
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

#[test]
fn gm_delivery_prune_checks_integrity_timeout_and_atomicity() {
    use crate::ports::maintenance::StoreOutcome;

    let seed = |dir: &Path, version: i64| {
        let db = connect(dir).unwrap();
        let old = chrono::Utc::now().timestamp_millis() - SETTLED_RETENTION_MS - 60_000;
        db.execute(
            "INSERT INTO delivery_obligations(obligation_id,transport,message_id,target,
             generation,state,created_ms,updated_ms,settled_ms)
             VALUES('exp','t3','m1','t',0,'delivered',?1,?1,?1)",
            [old],
        ).unwrap();
        db.execute(
            "INSERT INTO delivery_holds(target,provider,reason,started_ms,until_ms)
             VALUES('t','codex','authentication',0,1)",
            [],
        ).unwrap();
        db.pragma_update(None, "user_version", version).unwrap();
        db
    };
    let counts = |db: &Connection| -> (i64, i64) {
        (
            db.query_row("SELECT count(*) FROM delivery_obligations", [], |r| r.get(0)).unwrap(),
            db.query_row("SELECT count(*) FROM delivery_holds", [], |r| r.get(0)).unwrap(),
        )
    };

    // 1. Unsupported versions (0 and USER_VERSION+1): zero deletions.
    for ver in [0, USER_VERSION + 1] {
        let dir = crate::storage::tests::TempDir::new(&format!("gm-dlv-ver-{ver}"));
        let db = seed(dir.path(), ver);
        assert!(matches!(maintain_store(dir.path()), StoreOutcome::Failed { .. }));
        assert_eq!(counts(&db), (1, 1));
    }

    // 2. Unchecked integrity (zero budget): zero deletions.
    let unchecked_dir = crate::storage::tests::TempDir::new("gm-dlv-unchecked");
    let unchecked_db = seed(unchecked_dir.path(), USER_VERSION);
    assert!(matches!(
        maintain_store_with_budget(unchecked_dir.path(), std::time::Duration::ZERO),
        StoreOutcome::Failed { .. }
    ));
    assert_eq!(counts(&unchecked_db), (1, 1));

    // 3. Damaged file: zero writes (bytes untouched).
    let damaged_dir = crate::storage::tests::TempDir::new("gm-dlv-damaged");
    let damaged_bytes = b"not a sqlite database at all!".to_vec();
    std::fs::write(damaged_dir.path().join(DATABASE), &damaged_bytes).unwrap();
    assert!(matches!(maintain_store(damaged_dir.path()), StoreOutcome::Failed { .. }));
    assert_eq!(std::fs::read(damaged_dir.path().join(DATABASE)).unwrap(), damaged_bytes);

    // 4. Rollback on failing later DELETE (third DELETE aborts) + cannot nest in tx.
    let tx_dir = crate::storage::tests::TempDir::new("gm-dlv-atomic");
    let tx_db = seed(tx_dir.path(), USER_VERSION);
    tx_db.execute_batch(
        "CREATE TRIGGER fail_hold_delete BEFORE DELETE ON delivery_holds
         BEGIN SELECT RAISE(ABORT,'fault'); END;",
    ).unwrap();
    assert!(prune(&tx_db, chrono::Utc::now().timestamp_millis()).is_err());
    assert_eq!(counts(&tx_db), (1, 1), "first DELETE must roll back on later failure");
    tx_db.execute_batch("DROP TRIGGER fail_hold_delete").unwrap();
    let held = tx_db.unchecked_transaction().unwrap();
    assert_eq!(prune(&held, chrono::Utc::now().timestamp_millis()).unwrap_err(), rusqlite::Error::InvalidQuery);
    drop(held);

    // 5. Timeout under competing IMMEDIATE writer (~250ms, not 5s), then clean retry.
    let busy_dir = crate::storage::tests::TempDir::new("gm-dlv-busy");
    let busy_db = seed(busy_dir.path(), USER_VERSION);
    let writer = rusqlite::Transaction::new_unchecked(&busy_db, TransactionBehavior::Immediate).unwrap();
    let start = std::time::Instant::now();
    assert!(matches!(maintain_store(busy_dir.path()), StoreOutcome::Failed { .. }));
    let elapsed = start.elapsed();
    assert!(elapsed < std::time::Duration::from_secs(2), "busy timeout took {elapsed:?}");
    writer.commit().unwrap();
    assert_eq!(counts(&busy_db), (1, 1));
    assert!(matches!(maintain_store(busy_dir.path()), StoreOutcome::Maintained(_)));
    assert_eq!(counts(&busy_db), (0, 0));
}
