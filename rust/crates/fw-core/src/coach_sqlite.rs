//! Bounded Coach event replay shared by MCP and the prompt hook.
use rusqlite::{Connection, Error, OpenFlags, Result};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const READ_TIMEOUT: Duration = Duration::from_secs(5);
const DEADLINE_CHECK_VM_STEPS: i32 = 2_000;

pub fn is_database(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("sqlite3") || e.eq_ignore_ascii_case("db"))
}

fn open(path: &Path, flags: OpenFlags) -> Result<Connection> {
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
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Python-managed stores also require origin and rubric receipts. Never
    // bypass their writer by appending an unbound native event.
    if tx.table_exists(None, "lesson_origins")? || tx.table_exists(None, "rubric_evaluations")? {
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
