//! One journal per daemon state directory. Only the startup owner opens it.
//! Store identifiers and error codes here. Reply text stays in the thread store.
//!
//! Attempt states: `accepted` (durable, not launched) -> `running` ->
//! `completed` | `failed` | `cancelled` | `interrupted`. Every write after the
//! insert names the owner that accepted the attempt and never replaces
//! `completed`, `failed` or `cancelled`.
//!
//! The same file holds restart continuation lineage (`lineage`) and the ordered
//! lifecycle event log (`events`). Every connection to it is opened here.
//!
//! v4 adds parent turn dependencies and settlement (`dependencies`).
use super::*;
use crate::execution_journal::Owner;
use rusqlite::{Connection, params};
use std::sync::Mutex;

mod dependencies;
mod events;
mod lineage;
mod timing;
#[cfg(test)]
mod dependency_tests;
#[cfg(test)]
mod event_tests;
#[cfg(test)]
mod tests;

pub(crate) use dependencies::{
    child_delivery_recorder, completed_children, delegate_store_probe, record_child_deliveries,
    respond_turn_settlement,
};
pub(crate) use events::respond_turn_events;
pub(crate) use lineage::{Lineage, LineageEvent, LineageRecord};

/// Additive schema version. v2 adds `payload_sha256` and `launched_at`. v3 adds the
/// `continuation_runs` and `turn_events` tables. v4 adds `turn_dependencies` and
/// `dependency_deliveries`. No version removes or retypes anything.
const TURNS_USER_VERSION: i64 = 4;
/// Version that added the continuation and event tables.
const V3_USER_VERSION: i64 = 3;
/// Nullable columns added after v1. A v1 binary neither reads nor writes them.
const V2_COLUMNS: [&str; 2] = ["payload_sha256", "launched_at"];
/// Tables added by v3. A v2 binary neither reads nor writes them.
const V3_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS continuation_runs(
        thread_id TEXT NOT NULL, ordinal INTEGER NOT NULL, run_id TEXT NOT NULL,
        status TEXT NOT NULL, requested_at_ms INTEGER NOT NULL, completed_at_ms INTEGER,
        restart_continuation_of TEXT, started INTEGER NOT NULL DEFAULT 1,
        latest_turn TEXT, plan_json TEXT, halt_reason TEXT,
        updated_at TEXT NOT NULL, PRIMARY KEY(thread_id, ordinal)
    );
    CREATE TABLE IF NOT EXISTS turn_events(
        seq INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT, prompt_id TEXT,
        kind TEXT NOT NULL, payload_json TEXT, created_at TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS turn_events_thread ON turn_events(thread_id, seq);";

/// Fail closed when the on-disk prompt journal schema is newer than supported
/// (or negative/corrupt) so an older binary never migrates or reconciles it.
fn reject_unsupported_user_version(db: &Connection) -> rusqlite::Result<()> {
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if !(0..=TURNS_USER_VERSION).contains(&version) {
        return Err(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
            Some(format!(
                "prompt journal schema version {version} is unsupported (expected 0..={TURNS_USER_VERSION})"
            )),
        ));
    }
    Ok(())
}

/// Open the shared database and apply additive migrations. The sidecar lock is
/// taken before the write transaction and released before this returns, so no
/// SQLite write transaction ever waits on a sidecar lock.
fn connect(dir: &std::path::Path) -> rusqlite::Result<Connection> {
    let path = dir.join("prompt-turns.sqlite3");
    let unavailable = |_| rusqlite::Error::InvalidPath(path.clone());
    crate::storage::verify_dir_no_reparse(dir).map_err(unavailable)?;
    // Serialize the first WAL switch across both daemon processes.
    let _init = crate::storage::store_lock(&dir.join("prompt-turns.lock")).map_err(unavailable)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        crate::storage::regular_exists_no_follow(&dir.join(format!("prompt-turns.sqlite3{suffix}")))
            .map_err(unavailable)?;
    }
    let mut connection = Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    // Inspect schema version before changing journal mode or running any DDL.
    connection.execute_batch(
        "PRAGMA busy_timeout=5000; PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;",
    )?;
    reject_unsupported_user_version(&connection)?;
    connection.execute_batch(
        "PRAGMA secure_delete=ON; PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;",
    )?;
    let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // Re-check under the write transaction so a concurrent upgrade cannot slip in.
    reject_unsupported_user_version(&db)?;
    // Additive migrations only. Older peers must never lower a newer version.
    let version: i64 = db.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version == 0 {
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns(
            prompt_id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT, model TEXT,
            status TEXT NOT NULL, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
            error TEXT, reply_id TEXT, owner TEXT NOT NULL
        );",
        )?;
    }
    if version < 2 {
        for column in V2_COLUMNS {
            let present = db
                .prepare("SELECT 1 FROM pragma_table_info('turns') WHERE name=?")?
                .exists([column])?;
            if !present {
                db.execute_batch(&format!("ALTER TABLE turns ADD COLUMN {column} TEXT"))?;
            }
        }
    }
    if version < V3_USER_VERSION {
        db.execute_batch(V3_SCHEMA)?;
    }
    if version < TURNS_USER_VERSION {
        db.execute_batch(dependencies::V4_SCHEMA)?;
        db.pragma_update(None, "user_version", TURNS_USER_VERSION)?;
    }
    // Compatible with v4 peers: they insert named columns and ignore the receipt.
    if !db.prepare("SELECT 1 FROM pragma_table_info('continuation_runs')
                    WHERE name='halt_note_appended_at'")?.exists([])? {
        db.execute_batch("ALTER TABLE continuation_runs ADD COLUMN halt_note_appended_at TEXT")?;
    }
    // Likewise nullable: ids and names of the attempt's tool calls, as JSON.
    if !db
        .prepare("SELECT 1 FROM pragma_table_info('turns') WHERE name='tool_calls'")?
        .exists([])?
    {
        db.execute_batch("ALTER TABLE turns ADD COLUMN tool_calls TEXT")?;
    }
    timing::add_columns(&db)?;
    db.execute_batch("CREATE INDEX IF NOT EXISTS turn_events_lookup
                      ON turn_events(thread_id, prompt_id, kind, seq)")?;
    // SQLite stores rowid after thread_id. A reverse scan yields the newest
    // inserted turn first, including on databases already at v4.
    db.execute_batch("CREATE INDEX IF NOT EXISTS idx_turns_thread ON turns(thread_id)")?;
    db.commit()?;
    Ok(connection)
}

/// SHA-256 of the request body with object keys sorted, as lowercase hex.
pub(super) fn payload_sha256(body: &Value) -> String {
    use sha2::{Digest, Sha256};
    fn sorted(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|key| (key.clone(), sorted(&map[key])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
            other => other.clone(),
        }
    }
    hex::encode(Sha256::digest(sorted(body).to_string().as_bytes()))
}

/// The journal connection and the state directory it lives in. The directory also
/// holds the runtime request store that settlement reads.
/// The third field reads child delegate runs for dependency reconciliation.
pub(crate) struct Journal(
    Mutex<Connection>,
    std::path::PathBuf,
    std::sync::OnceLock<dependencies::ChildProbe>,
);
impl Journal {
    pub(crate) fn open(dir: &std::path::Path) -> rusqlite::Result<Self> {
        let mut connection = connect(dir)?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        reject_unsupported_user_version(&db)?;
        // DEV and the primary can share a state directory. Another process
        // starting is not evidence that its peer stopped executing a turn.
        let owners = db
            .prepare("SELECT DISTINCT owner FROM turns WHERE status IN ('accepted','running')")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for encoded in owners {
            if serde_json::from_str::<Owner>(&encoded).map_or(true, |owner| owner.gone()) {
                let now = Utc::now().to_rfc3339();
                events::record_interrupted_owner(&db, &encoded, &now)?;
                // An accepted row never reached a provider, so nothing ran.
                db.execute(
                    "UPDATE turns SET updated_at=?, error=CASE status WHEN 'accepted'
                     THEN 'pre_launch_abandoned' ELSE 'daemon_restarted' END, status='interrupted'
                     WHERE status IN ('accepted','running') AND owner=?",
                    params![now, encoded],
                )?;
            }
        }
        // Non-child dependencies waiting past the bound become `lost`. Child rows wait
        // for `reconcile_dependencies`, after completion recovery.
        dependencies::reconcile_all(&db, Utc::now())?;
        db.commit()?;
        Ok(Self(Mutex::new(connection), dir.to_path_buf(), Default::default()))
    }
    /// Open turns owned by this process; `None` when the journal cannot be read.
    pub(crate) fn open_count(&self) -> Option<usize> {
        let mine = Owner::new().ok()?;
        let db = self.0.lock().ok()?;
        let mut query = db
            .prepare("SELECT owner FROM turns WHERE status IN ('accepted','running')")
            .ok()?;
        let owners = query
            .query_map([], |row| row.get::<_, String>(0))
            .ok()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .ok()?;
        // An unreadable owner could be this process, so the count is unknown.
        let owners = owners.iter().map(|owner| serde_json::from_str::<Owner>(owner).ok()).collect::<Option<Vec<_>>>()?;
        Some(owners.iter().filter(|owner| (owner.pid, owner.start_s) == (mine.pid, mine.start_s)).count())
    }
    /// One bounded page of lifecycle events after `after_seq`, oldest first.
    pub(crate) fn events(&self, after_seq: i64, limit: usize, thread: Option<&str>) -> Option<Value> {
        let db = self.0.lock().ok()?;
        events::page(&db, after_seq, limit, thread).ok()
    }
    /// Record the attempt as `accepted`. A repeated `id` with the same
    /// `payload` replays the stored receipt and a different one is a conflict.
    /// Neither launches anything.
    ///
    /// `Refused::duplicate` is true when the stored attempt is accepted, running
    /// or completed, so running this request would duplicate it. An attempt that
    /// ended without a result leaves the caller free to keep its earlier retry rule.
    pub(super) fn start(
        self: &Arc<Self>,
        id: &str,
        thread: Option<&str>,
        req: &ResolvedPromptRequest,
        payload: Option<&str>,
    ) -> Result<Running, Refused> {
        let unavailable = || Refused {
            response: error(503, "journal_unavailable"),
            duplicate: false,
        };
        let mut db = self.0.lock().map_err(|_| unavailable())?;
        let owner = Owner::new()
            .and_then(|owner| Ok(serde_json::to_string(&owner)?))
            .map_err(|_| unavailable())?;
        // The row and its event commit together or not at all.
        let db = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|_| unavailable())?;
        let n = db.execute(
            "INSERT INTO turns(prompt_id, thread_id, provider, model, status, started_at, updated_at, accepted_at, owner, payload_sha256)
             VALUES(?1,?2,?3,?4,'accepted',?5,?5,?5,?6,?7) ON CONFLICT(prompt_id) DO NOTHING",
            params![id, thread, req.provider, req.model, Utc::now().to_rfc3339(), owner, payload],
        ).map_err(|_| unavailable())?;
        if n == 1 {
            events::record(&db, thread, Some(id), "accepted", None).map_err(|_| unavailable())?;
            db.commit().map_err(|_| unavailable())?;
            return Ok(Running {
                journal: self.clone(),
                id: id.into(),
                owner,
                finished: false,
                reply_id: None,
                tool_calls: None,
                rag_ms: None,
                marks: TurnMarks::default(),
            });
        }
        let (response, status) = stored_receipt(&db, id, thread, payload).map_err(|_| unavailable())?;
        Err(Refused {
            response,
            duplicate: payload.is_some()
                && matches!(status.as_str(), "accepted" | "running" | "completed"),
        })
    }
    /// The receipt for a retry of an attempt that is still accepted or running:
    /// the replay for the same payload and thread, a conflict otherwise. `None`
    /// when no such open attempt exists. Callers ask before the thread-busy
    /// check, which the first attempt itself is holding.
    pub(super) fn open_replay(&self, id: &str, thread: Option<&str>, payload: &str) -> Option<Response> {
        let db = self.0.lock().ok()?;
        let (response, status) = stored_receipt(&db, id, thread, Some(payload)).ok()?;
        open_status(&json!(status)).then_some(response)
    }
    pub(super) fn lookup(&self, id: &str) -> Option<Value> {
        self.0
            .lock()
            .ok()?
            .query_row("SELECT * FROM turns WHERE prompt_id=?", [id], |row| {
                let mut result = json!({"prompt_id":id});
                for name in [
                    "thread_id",
                    "provider",
                    "model",
                    "status",
                    "started_at",
                    "updated_at",
                    "error",
                    "reply_id",
                ] {
                    result[name] = json!(row.get::<_, Option<String>>(name)?);
                }
                if let Some(calls) = row
                    .get::<_, Option<String>>("tool_calls")?
                    .and_then(|calls| serde_json::from_str::<Value>(&calls).ok())
                {
                    result["tool_calls"] = calls;
                }
                timing::read(row, &mut result)?;
                Ok(result)
            })
            .ok()
    }
    #[cfg(test)]
    pub(super) fn insert_for_test(&self, id: &str, thread: &str, status: &str) {
        self.0.lock().unwrap().execute(
            "INSERT INTO turns(prompt_id,thread_id,status,started_at,updated_at,owner) VALUES(?,?,?,'s','s','{}')",
            params![id, thread, status],
        ).unwrap();
    }
}
/// Answer a repeated `id` from its stored row: the response and the stored status.
fn stored_receipt(
    db: &Connection,
    id: &str,
    thread: Option<&str>,
    payload: Option<&str>,
) -> rusqlite::Result<(Response, String)> {
    let (stored, status, stored_thread): (Option<String>, String, Option<String>) = db.query_row(
        "SELECT payload_sha256, status, thread_id FROM turns WHERE prompt_id=?",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let response = match payload {
        // A generated or derived id carries no payload proof.
        None => error(409, "prompt_id_already_used"),
        Some(sent) if stored.as_deref() == Some(sent) && stored_thread.as_deref() == thread => {
            // `ok` reports the attempt, not the replay: false once it ended without a result.
            let ok = !matches!(status.as_str(), "failed" | "interrupted" | "cancelled");
            json_response(
                202,
                &json!({
                    "schema_version":SCHEMA_VERSION, "ok":ok, "accepted":true, "replayed":true,
                    "prompt_id":id, "thread_id":thread, "phase":status
                }),
            )
        }
        Some(_) => error(409, "prompt_id_conflict"),
    };
    Ok((response, status))
}
/// Why `Journal::start` did not hand out a new attempt.
#[derive(Debug)]
pub(super) struct Refused {
    pub(super) response: Response,
    pub(super) duplicate: bool,
}
/// True while the attempt can still change: accepted or running.
pub(super) fn open_status(status: &Value) -> bool {
    matches!(status.as_str(), Some("accepted" | "running"))
}
pub(super) struct Running {
    journal: Arc<Journal>,
    id: String,
    /// Fencing token: the encoded owner that accepted this attempt.
    owner: String,
    finished: bool,
    pub(super) reply_id: Option<String>,
    /// Serialized `ToolCallRecord` list of the attempt.
    pub(super) tool_calls: Option<String>,
    /// Measured retrieval time, saved at launch and at the end, because a turn can end
    /// without launching. `None` when no retrieval ran.
    pub(super) rag_ms: Option<u64>,
    pub(super) marks: TurnMarks,
}
impl Running {
    fn rag_ms_column(&self) -> Option<i64> {
        self.rag_ms.and_then(|ms| i64::try_from(ms).ok())
    }
    /// `accepted -> running`, immediately before execution starts. Refused
    /// when this owner no longer holds an accepted row.
    pub(super) fn launch(&mut self) -> Result<(), Response> {
        let unavailable = |_| error(503, "journal_unavailable");
        let mut db = self.journal.0.lock().map_err(|_| error(503, "journal_unavailable"))?;
        let db = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(unavailable)?;
        let changed = db
            .execute(
                "UPDATE turns SET status='running', launched_at=?1, updated_at=?1, rag_ms=?4
                 WHERE prompt_id=?2 AND owner=?3 AND status='accepted'",
                params![Utc::now().to_rfc3339(), self.id, self.owner, self.rag_ms_column()],
            )
            .map_err(unavailable)?;
        if changed != 1 {
            return Err(error(409, "prompt_turn_superseded"));
        }
        events::record_turn(&db, &self.id, "running", None).map_err(unavailable)?;
        db.commit().map_err(unavailable)
    }
    fn update(&mut self, status: &str, code: Option<&str>) {
        if let Ok(mut db) = self.journal.0.lock() {
            self.finished = self.write_terminal(&mut db, status, code).unwrap_or(false);
        }
        if !self.finished {
            eprintln!("prompt journal update failed");
        } else if status == "cancelled" {
            // Dependencies closed with the status change. Requests live in another store.
            dependencies::cancel_runtime_requests(&self.journal.1, &self.id);
        }
    }
    /// The status change and its event commit together. False when another
    /// writer already ended the attempt, in which case no event is recorded.
    fn write_terminal(
        &self,
        db: &mut Connection,
        status: &str,
        code: Option<&str>,
    ) -> rusqlite::Result<bool> {
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let changed = db.execute(
            "UPDATE turns SET status=?, error=?, reply_id=?, tool_calls=?, rag_ms=?, updated_at=?
             WHERE prompt_id=? AND owner=?
             AND status NOT IN ('completed','failed','cancelled')",
            params![status, code, self.reply_id, self.tool_calls, self.rag_ms_column(),
                Utc::now().to_rfc3339(), self.id, self.owner],
        )?;
        if changed != 1 {
            return Ok(false);
        }
        timing::save_marks(&db, &self.id, &self.marks)?;
        let payload = code.map(|code| json!({"error": code}));
        events::record_turn(&db, &self.id, status, payload.as_ref())?;
        if status == "cancelled" {
            dependencies::cancel_for_parent(&db, &self.id)?;
        }
        db.commit()?;
        Ok(true)
    }
    pub(super) fn finish(mut self, response: &Response, missing_reply: bool) {
        if (200..300).contains(&response.status) {
            if missing_reply {
                self.update("failed", Some("thread_reply_save_failed"));
            } else {
                self.update("completed", None);
            }
        } else {
            let body: Value = serde_json::from_slice(&response.body).unwrap_or_default();
            let code = body["error"]["code"].as_str().unwrap_or("prompt_failed");
            self.update(
                match code {
                    "prompt_interrupted" => "interrupted",
                    "prompt_cancelled" => "cancelled",
                    _ => "failed",
                },
                Some(code),
            );
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        if !self.finished {
            self.update("failed", Some("worker_aborted"));
        }
    }
}

pub(crate) fn maintain_store(dir: &std::path::Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(dir, "prompt-turns.sqlite3", |path, flags| {
        let conn = Connection::open_with_flags(path, flags)?;
        reject_unsupported_user_version(&conn)?;
        Ok(conn)
    })
}
