//! Bounded Coach event replay shared by MCP and the prompt hook, plus the checked
//! SQLite open, WAL setup and integrity probe that every other store reuses.
use rusqlite::{Connection, Error, OpenFlags, Result};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const DEADLINE_CHECK_VM_STEPS: i32 = 2_000;
/// `quick_check` counts pages, not VM steps, so it polls its deadline more often.
const QUICK_CHECK_POLL_STEPS: i32 = 100;
const WAL_SWITCH_WAIT: Duration = Duration::from_millis(500);
const WAL_SWITCH_RETRY: Duration = Duration::from_millis(10);

/// A WAL file is cut back to this size when it is reset.
pub const JOURNAL_SIZE_LIMIT_BYTES: i64 = 16 * 1024 * 1024;
/// SQLite's own default (4 MiB at 4 KiB pages), stated so that no store drifts from it.
pub const WAL_AUTOCHECKPOINT_PAGES: i64 = 1_000;

/// Result of a time-limited `quick_check(1)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Damaged,
    /// The budget ran out first. Nothing is known about the file.
    Unchecked,
}

pub fn is_database(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sqlite3") || e.eq_ignore_ascii_case("db"))
}

/// Open a database file, refusing a redirected or non-regular file or sidecar.
/// The caller checks the parent directory and sets its own busy timeout.
pub fn open(path: &Path, flags: OpenFlags) -> Result<Connection> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        match std::fs::symlink_metadata(name) {
            Ok(m) => {
                #[cfg(windows)]
                if std::os::windows::fs::MetadataExt::file_attributes(&m) & 0x400 != 0 {
                    return Err(Error::InvalidPath(path.into()));
                }
                if !m.is_file() {
                    return Err(Error::InvalidPath(path.into()));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            _ => return Err(Error::InvalidPath(path.into())),
        }
    }
    let db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;",
    )?;
    Ok(db)
}

/// Switch a writable connection to WAL with bounded growth. Call it outside a
/// transaction and before creating tables: only an empty database can still turn on
/// incremental auto-vacuum without a full `VACUUM`.
///
/// Returns `false` when another connection kept the old journal mode in use for the
/// whole of `wait`. The database stays usable and the next writer tries again.
pub fn enable_wal(db: &Connection, wait: Duration) -> Result<bool> {
    let deadline = Instant::now() + wait;
    if db.pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0))? == 0 {
        db.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    }
    let wal = loop {
        match db.query_row("PRAGMA main.journal_mode=WAL", [], |r| r.get::<_, String>(0)) {
            Ok(mode) => break mode.eq_ignore_ascii_case("wal"),
            Err(e) if !is_busy(&e) => return Err(e),
            Err(_) if Instant::now() >= deadline => break false,
            Err(_) => std::thread::sleep(WAL_SWITCH_RETRY),
        }
    };
    db.pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)?;
    db.pragma_update(None, "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
    Ok(wal)
}

pub fn is_busy(e: &Error) -> bool {
    use rusqlite::ErrorCode::{DatabaseBusy, DatabaseLocked};
    matches!(e.sqlite_error_code(), Some(DatabaseBusy | DatabaseLocked))
}

/// Run `quick_check(1)` for at most about `budget`. Replaces any progress handler.
pub fn quick_check(db: &mut Connection, budget: Duration) -> Result<Health> {
    use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase, OperationInterrupted};
    let deadline = Instant::now() + budget;
    db.progress_handler(QUICK_CHECK_POLL_STEPS, Some(move || Instant::now() >= deadline))?;
    let found = db.query_row("PRAGMA main.quick_check(1)", [], |r| r.get::<_, String>(0));
    db.progress_handler(0, None::<fn() -> bool>)?;
    match found {
        Ok(text) if text == "ok" => Ok(Health::Healthy),
        Ok(_) => Ok(Health::Damaged),
        Err(e) => match e.sqlite_error_code() {
            Some(OperationInterrupted) => Ok(Health::Unchecked),
            Some(DatabaseCorrupt | NotADatabase) => Ok(Health::Damaged),
            _ => Err(e),
        },
    }
}

pub fn read(path: &Path, limit: usize) -> Result<Value> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut db = open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(READ_TIMEOUT)?;
    db.progress_handler(
        DEADLINE_CHECK_VM_STEPS,
        Some(move || Instant::now() >= deadline),
    )?;
    let tx = db.transaction()?;
    snapshot(&tx, limit)
}

fn snapshot(db: &Connection, limit: usize) -> Result<Value> {
    let mut stmt = db
        .prepare("SELECT id,lesson_id,seq,kind,actor,payload,created_at FROM events ORDER BY id")?;
    let mut rows = stmt.query([])?;
    let mut events = vec![];
    let mut remaining = limit;
    while let Some(r) = rows.next()? {
        let event = json!({
            "id": r.get::<_, i64>(0)?,
            "lesson_id": r.get::<_, String>(1)?,
            "seq": r.get::<_, i64>(2)?,
            "kind": r.get::<_, String>(3)?,
            "actor": r.get::<_, String>(4)?,
            "payload": r.get::<_, String>(5)?,
            "created_at": r.get::<_, f64>(6)?,
        });
        remaining = remaining
            .checked_sub(event.to_string().len())
            .ok_or(Error::InvalidQuery)?;
        events.push(event);
    }
    let mut doc = json!({"events":events});
    if db.table_exists(None, "store_generation")? {
        doc["generation"] = json!(db.query_row(
            "SELECT nonce FROM store_generation WHERE id=1",
            [],
            |r| r.get::<_, String>(0)
        )?);
    }
    if db.table_exists(None, "mcp_rubric_holds")? {
        let mut stmt = db.prepare("SELECT lesson_id,revision FROM mcp_rubric_holds")?;
        let holds = stmt.query_map([], |r| {
            Ok(json!({"lesson_id":r.get::<_,String>(0)?,"revision":r.get::<_,i64>(1)?}))
        })?;
        let mut list = vec![];
        for h in holds {
            let h = h?;
            remaining = remaining
                .checked_sub(h.to_string().len())
                .ok_or(Error::InvalidQuery)?;
            list.push(h);
        }
        doc["rubric_holds"] = Value::Array(list);
    }
    Ok(doc)
}

fn python_managed(db: &Connection) -> Result<bool> {
    Ok(db.table_exists(None, "lesson_origins")? || db.table_exists(None, "rubric_evaluations")?)
}

/// Append only after the caller validates the entire persisted prefix under the writer lock.
pub fn append(
    path: &Path,
    limit: usize,
    doc: &Value,
    verify: impl FnOnce(Value) -> bool,
) -> Result<()> {
    let mut db = open(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )?;
    db.busy_timeout(READ_TIMEOUT)?;
    // Python-managed stores also require origin and rubric receipts. Never
    // bypass their writer by appending an unbound native event, and never
    // change their journal mode.
    if python_managed(&db)? {
        return Err(Error::InvalidQuery);
    }
    enable_wal(&db, WAL_SWITCH_WAIT)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    if python_managed(&tx)? {
        return Err(Error::InvalidQuery);
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS events(
            id INTEGER PRIMARY KEY AUTOINCREMENT, lesson_id TEXT NOT NULL,
            seq INTEGER NOT NULL, kind TEXT NOT NULL, actor TEXT NOT NULL,
            payload TEXT NOT NULL, created_at REAL NOT NULL, UNIQUE(lesson_id,seq)
         );
         CREATE TABLE IF NOT EXISTS store_generation(
            id INTEGER PRIMARY KEY CHECK(id=1), nonce TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS mcp_rubric_holds(
            lesson_id TEXT, revision INTEGER, PRIMARY KEY(lesson_id,revision)
         );",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO store_generation VALUES(1,?)",
        [doc["generation"].as_str()],
    )?;
    let current = snapshot(&tx, limit)?;
    let count = current["events"]
        .as_array()
        .ok_or(Error::InvalidQuery)?
        .len();
    if !verify(current) {
        return Err(Error::InvalidQuery);
    }
    for e in doc["events"]
        .as_array()
        .ok_or(Error::InvalidQuery)?
        .iter()
        .skip(count)
    {
        tx.execute(
            "INSERT INTO events(id,lesson_id,seq,kind,actor,payload,created_at)
             VALUES(?,?,?,?,?,?,?)",
            rusqlite::params![
                e["id"].as_i64(),
                e["lesson_id"].as_str(),
                e["seq"].as_i64(),
                e["kind"].as_str(),
                e["actor"].as_str(),
                e["payload"].to_string(),
                e["created_at"].as_f64()
            ],
        )?;
    }
    for h in doc["rubric_holds"].as_array().ok_or(Error::InvalidQuery)? {
        tx.execute(
            "INSERT OR IGNORE INTO mcp_rubric_holds VALUES(?,?)",
            rusqlite::params![h["lesson_id"].as_str(), h["revision"].as_i64()],
        )?;
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 64 * 1024;

    struct TestDir(std::path::PathBuf);
    impl TestDir {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("fw-coach-{label}-{}-{seq}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn db(&self) -> std::path::PathBuf {
            self.0.join("lessons.sqlite3")
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn rw(path: &Path) -> Connection {
        open(path, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE).unwrap()
    }

    fn doc(events: i64) -> Value {
        let list: Vec<_> = (1..=events)
            .map(|id| {
                json!({"id": id, "lesson_id": "a", "seq": id, "kind": "k",
                    "actor": "t", "payload": {"n": id}, "created_at": 1.0})
            })
            .collect();
        json!({"events": list, "generation": "g", "rubric_holds": []})
    }

    #[test]
    fn append_creates_a_wal_store_that_can_reclaim_pages() {
        let dir = TestDir::new("append");
        append(&dir.db(), LIMIT, &doc(1), |_| true).unwrap();
        append(&dir.db(), LIMIT, &doc(3), |_| true).unwrap();
        let events = read(&dir.db(), LIMIT).unwrap();
        assert_eq!(events["events"].as_array().unwrap().len(), 3);
        let db = rw(&dir.db());
        let text = |name| db.pragma_query_value(None, name, |r| r.get::<_, String>(0));
        let number = |name| db.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
        assert_eq!(text("journal_mode").unwrap(), "wal");
        assert_eq!(number("auto_vacuum").unwrap(), 2);
    }

    #[test]
    fn append_leaves_a_python_managed_store_unchanged() {
        let dir = TestDir::new("python");
        rw(&dir.db()).execute_batch("CREATE TABLE lesson_origins(id)").unwrap();
        let before = std::fs::read(dir.db()).unwrap();
        assert!(append(&dir.db(), LIMIT, &doc(1), |_| true).is_err());
        assert_eq!(std::fs::read(dir.db()).unwrap(), before);
    }

    #[test]
    fn enable_wal_keeps_a_database_usable_while_a_reader_blocks_the_switch() {
        let dir = TestDir::new("blocked");
        let db = rw(&dir.db());
        db.execute_batch("CREATE TABLE t(x); INSERT INTO t VALUES(1)").unwrap();
        db.busy_timeout(Duration::ZERO).unwrap();
        let reader = rw(&dir.db());
        reader.execute_batch("BEGIN; SELECT * FROM t").unwrap();
        assert!(!enable_wal(&db, Duration::from_millis(30)).unwrap());
        reader.execute_batch("COMMIT").unwrap();
        assert!(enable_wal(&db, Duration::from_millis(30)).unwrap());
        db.execute("INSERT INTO t VALUES(2)", []).unwrap();
    }

    #[test]
    fn quick_check_separates_healthy_damaged_and_unfinished() {
        let dir = TestDir::new("health");
        let mut db = rw(&dir.db());
        db.execute_batch(
            "CREATE TABLE t(x);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<2000)
             INSERT INTO t SELECT randomblob(2000) FROM n;",
        )
        .unwrap();
        let budget = Duration::from_secs(5);
        assert_eq!(quick_check(&mut db, budget).unwrap(), Health::Healthy);
        assert_eq!(quick_check(&mut db, Duration::ZERO).unwrap(), Health::Unchecked);
        // The deadline does not outlive the check.
        db.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0)).unwrap();
        drop(db);
        let mut bytes = std::fs::read(dir.db()).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle..middle + 8192].fill(0xA5);
        std::fs::write(dir.db(), bytes).unwrap();
        assert_eq!(quick_check(&mut rw(&dir.db()), budget).unwrap(), Health::Damaged);
        std::fs::write(dir.db(), b"not a database").unwrap();
        assert_eq!(quick_check(&mut rw(&dir.db()), budget).unwrap(), Health::Damaged);
    }
}
