//! One journal per daemon state directory. Only the startup owner opens it.
//! Store identifiers and error codes here. Reply text stays in the thread store.
//!
//! Attempt states: `accepted` (durable, not launched) -> `running` ->
//! `completed` | `failed` | `cancelled` | `interrupted`. Every write after the
//! insert names the owner that accepted the attempt and never replaces
//! `completed`, `failed` or `cancelled`.
use super::*;
use crate::execution_journal::Owner;
use rusqlite::{Connection, params};
use std::sync::Mutex;

/// Additive schema version. v2 adds `payload_sha256` and `launched_at`.
const TURNS_USER_VERSION: i64 = 2;
/// Nullable columns added after v1. A v1 binary neither reads nor writes them.
const V2_COLUMNS: [&str; 2] = ["payload_sha256", "launched_at"];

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

pub(crate) struct Journal(Mutex<Connection>);
impl Journal {
    pub(crate) fn open(dir: &std::path::Path) -> rusqlite::Result<Self> {
        let path = dir.join("prompt-turns.sqlite3");
        let unavailable = |_| rusqlite::Error::InvalidPath(path.clone());
        crate::storage::verify_dir_no_reparse(dir).map_err(unavailable)?;
        // Serialize the first WAL switch across both daemon processes.
        let _init =
            crate::storage::store_lock(&dir.join("prompt-turns.lock")).map_err(unavailable)?;
        for suffix in ["", "-wal", "-shm", "-journal"] {
            crate::storage::regular_exists_no_follow(
                &dir.join(format!("prompt-turns.sqlite3{suffix}")),
            )
            .map_err(unavailable)?;
        }
        let mut connection = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        connection.execute_batch(
            "PRAGMA busy_timeout=5000; PRAGMA trusted_schema=OFF;
             PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;",
        )?;
        let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
        if version < TURNS_USER_VERSION {
            for column in V2_COLUMNS {
                let present = db
                    .prepare("SELECT 1 FROM pragma_table_info('turns') WHERE name=?")?
                    .exists([column])?;
                if !present {
                    db.execute_batch(&format!("ALTER TABLE turns ADD COLUMN {column} TEXT"))?;
                }
            }
            db.pragma_update(None, "user_version", TURNS_USER_VERSION)?;
        }
        // DEV and the primary can share a state directory. Another process
        // starting is not evidence that its peer stopped executing a turn.
        let owners = db
            .prepare("SELECT DISTINCT owner FROM turns WHERE status IN ('accepted','running')")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for encoded in owners {
            if serde_json::from_str::<Owner>(&encoded).map_or(true, |owner| owner.gone()) {
                // An accepted row never reached a provider, so nothing ran.
                db.execute(
                    "UPDATE turns SET updated_at=?, error=CASE status WHEN 'accepted'
                     THEN 'pre_launch_abandoned' ELSE 'daemon_restarted' END, status='interrupted'
                     WHERE status IN ('accepted','running') AND owner=?",
                    params![Utc::now().to_rfc3339(), encoded],
                )?;
            }
        }
        db.commit()?;
        Ok(Self(Mutex::new(connection)))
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
        let db = self.0.lock().map_err(|_| unavailable())?;
        let owner = Owner::new()
            .and_then(|owner| Ok(serde_json::to_string(&owner)?))
            .map_err(|_| unavailable())?;
        let n = db.execute(
            "INSERT INTO turns(prompt_id, thread_id, provider, model, status, started_at, updated_at, owner, payload_sha256)
             VALUES(?1,?2,?3,?4,'accepted',?5,?5,?6,?7) ON CONFLICT(prompt_id) DO NOTHING",
            params![id, thread, req.provider, req.model, Utc::now().to_rfc3339(), owner, payload],
        ).map_err(|_| unavailable())?;
        if n == 1 {
            return Ok(Running {
                journal: self.clone(),
                id: id.into(),
                owner,
                finished: false,
                reply_id: None,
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
                Ok(result)
            })
            .ok()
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
}
impl Running {
    /// `accepted -> running`, immediately before execution starts. Refused
    /// when this owner no longer holds an accepted row.
    pub(super) fn launch(&mut self) -> Result<(), Response> {
        let db = self
            .journal
            .0
            .lock()
            .map_err(|_| error(503, "journal_unavailable"))?;
        match db.execute(
            "UPDATE turns SET status='running', launched_at=?1, updated_at=?1
             WHERE prompt_id=?2 AND owner=?3 AND status='accepted'",
            params![Utc::now().to_rfc3339(), self.id, self.owner],
        ) {
            Ok(1) => Ok(()),
            Ok(_) => Err(error(409, "prompt_turn_superseded")),
            Err(_) => Err(error(503, "journal_unavailable")),
        }
    }
    fn update(&mut self, status: &str, code: Option<&str>) {
        if let Ok(db) = self.journal.0.lock() {
            self.finished = matches!(
                db.execute(
                    "UPDATE turns SET status=?, error=?, reply_id=?, updated_at=?
                 WHERE prompt_id=? AND owner=?
                 AND status NOT IN ('completed','failed','cancelled')",
                    params![
                        status,
                        code,
                        self.reply_id,
                        Utc::now().to_rfc3339(),
                        self.id,
                        self.owner
                    ],
                ),
                Ok(1)
            );
        }
        if !self.finished {
            eprintln!("prompt journal update failed");
        }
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
#[test]
fn durable_turn_restart() {
    let root = crate::storage::tests::temp_root("turn-restart");
    std::fs::create_dir_all(&root).unwrap();
    let db = Journal::open(&root).unwrap();
    let mut owner = Owner::new().unwrap();
    for id in ["live", "p"] {
        if id == "p" {
            // Simulate a recycled PID from a prior daemon.
            owner.start_s = Some(1);
        }
        db.0.lock()
            .unwrap()
            .execute(
                "INSERT INTO turns(prompt_id,thread_id,provider,model,status,started_at,updated_at,error,reply_id,owner) VALUES(?,'t','test','m','running','s','s',NULL,NULL,?)",
                params![id, serde_json::to_string(&owner).unwrap()],
            )
            .unwrap();
    }
    drop(db);
    let reopened = Journal::open(&root).unwrap();
    assert_eq!(reopened.lookup("live").unwrap()["status"], "running");
    let turn = reopened.lookup("p").unwrap();
    assert_eq!(turn["status"], "interrupted");
    assert_eq!(turn["error"], "daemon_restarted");
}

#[test]
fn concurrent_first_open_and_terminal_updates() {
    let root = crate::storage::tests::temp_root("turn-peers");
    std::fs::create_dir_all(&root).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for peer in ["dev", "prod"] {
            let (root, barrier) = (&root, &barrier);
            scope.spawn(move || {
                barrier.wait();
                let journal = Arc::new(Journal::open(root).unwrap());
                let owner = serde_json::to_string(&Owner::new().unwrap()).unwrap();
                for n in 0..32 {
                    let id = format!("{peer}-{n}");
                    journal
                        .0
                        .lock()
                        .unwrap()
                        .execute(
                            "INSERT INTO turns(prompt_id,status,started_at,updated_at,owner)
                         VALUES(?,'running','s','s',?)",
                            params![id, owner],
                        )
                        .unwrap();
                    let mut run = Running {
                        journal: journal.clone(),
                        id,
                        owner: owner.clone(),
                        finished: false,
                        reply_id: None,
                    };
                    run.update("completed", None);
                    assert!(run.finished);
                }
            });
        }
    });
    let journal = Journal::open(&root).unwrap();
    let db = journal.0.lock().unwrap();
    let count: i64 = db
        .query_row(
            "SELECT count(*) FROM turns WHERE status='completed'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 64);
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
}

#[test]
fn legacy_upgrade_isolates_corrupt_owner() {
    let root = crate::storage::tests::temp_root("turn-legacy");
    std::fs::create_dir_all(&root).unwrap();
    let db = Connection::open(root.join("prompt-turns.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE turns(prompt_id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT,
        model TEXT, status TEXT NOT NULL, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
        error TEXT, reply_id TEXT, owner TEXT NOT NULL);
        INSERT INTO turns(prompt_id,status,started_at,updated_at,owner) VALUES
        ('done','completed','s','s','bad'),('broken','running','s','s','{');",
    )
    .unwrap();
    drop(db);
    let journal = Journal::open(&root).unwrap();
    assert_eq!(journal.lookup("done").unwrap()["status"], "completed");
    assert_eq!(journal.lookup("broken").unwrap()["status"], "interrupted");
    assert_eq!(
        journal
            .0
            .lock()
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        TURNS_USER_VERSION
    );
}

#[cfg(any(unix, windows))]
#[test]
fn redirected_turn_files_fail_closed() {
    use crate::storage::tests::{RedirectGuard, temp_root};
    let root = temp_root("turn-link");
    let target = temp_root("turn-target");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let link = root.join(format!("prompt-turns.sqlite3{suffix}"));
        let _redirect = RedirectGuard::new(link, &target);
        assert!(Journal::open(&root).is_err());
        assert!(!root.join("prompt-turns.sqlite3").is_file());
    }
}

#[cfg(test)]
mod attempt_tests {
    use super::*;

    fn journal(name: &str) -> (std::path::PathBuf, Arc<Journal>) {
        let root = crate::storage::tests::temp_root(name);
        std::fs::create_dir_all(&root).unwrap();
        let journal = Arc::new(Journal::open(&root).unwrap());
        (root, journal)
    }

    fn request() -> ResolvedPromptRequest {
        ResolvedPromptRequest {
            prompt: "hello".into(),
            provider: "test".into(),
            model: Some("m".into()),
            effort: None,
            project: None,
            attachments: Vec::new(),
            history: Vec::new(),
            prompt_id: None,
            permission_mode: None,
        }
    }

    fn status(journal: &Journal, id: &str) -> (String, Option<String>) {
        let turn = journal.lookup(id).unwrap();
        (
            turn["status"].as_str().unwrap().to_owned(),
            turn["error"].as_str().map(str::to_owned),
        )
    }

    fn body(response: &Response) -> Value {
        serde_json::from_slice(&response.body).unwrap()
    }

    #[test]
    fn accepted_then_running_then_each_terminal_state_is_final() {
        let (_root, journal) = journal("turn-states");
        for (id, code, terminal) in [
            ("ok", None, "completed"),
            ("bad", Some("prompt_failed"), "failed"),
            ("stop", Some("prompt_cancelled"), "cancelled"),
        ] {
            let mut run = journal.start(id, Some("t"), &request(), None).unwrap();
            assert_eq!(status(&journal, id).0, "accepted");
            assert!(open_status(&journal.lookup(id).unwrap()["status"]));
            run.launch().unwrap();
            assert_eq!(status(&journal, id).0, "running");
            // A second launch has no accepted row to move.
            assert_eq!(run.launch().unwrap_err().status, 409);
            let response = match code {
                None => json_response(200, &json!({"ok":true})),
                Some(code) => error(500, code),
            };
            let late = Running {
                journal: journal.clone(),
                id: id.into(),
                owner: run.owner.clone(),
                finished: false,
                reply_id: Some("late".into()),
            };
            run.finish(&response, false);
            assert_eq!(status(&journal, id), (terminal.into(), code.map(str::to_owned)));
            assert!(!open_status(&journal.lookup(id).unwrap()["status"]));
            // The same owner writing again after a terminal state changes nothing.
            let mut late = late;
            late.update("completed", None);
            assert!(!late.finished);
            late.update("failed", Some("worker_aborted"));
            late.finished = true;
            let turn = journal.lookup(id).unwrap();
            assert_eq!(turn["status"], terminal);
            assert_eq!(turn["reply_id"], Value::Null);
        }
    }

    #[test]
    fn replay_of_an_attempt_that_ended_without_a_result_is_not_ok() {
        let (_root, journal) = journal("turn-replay-failed");
        let sent = payload_sha256(&json!({"prompt":"hello","prompt_id":"p"}));
        let mut run = journal.start("p", Some("t"), &request(), Some(&sent)).unwrap();
        // Open attempts answer the early check. Closed ones do not.
        let open = journal.open_replay("p", Some("t"), &sent).unwrap();
        assert_eq!((open.status, body(&open)["ok"].clone()), (202, json!(true)));
        assert_eq!(journal.open_replay("p", Some("t"), "other").unwrap().status, 409);
        assert!(journal.open_replay("absent", Some("t"), &sent).is_none());
        run.launch().unwrap();
        run.finish(&error(502, "provider_failed"), false);
        assert_eq!(status(&journal, "p").0, "failed");
        assert!(journal.open_replay("p", Some("t"), &sent).is_none());
        let refused = journal.start("p", Some("t"), &request(), Some(&sent)).err().unwrap();
        assert!(!refused.duplicate);
        let replay = body(&refused.response);
        assert_eq!((&replay["ok"], &replay["phase"], &replay["replayed"]), (&json!(false), &json!("failed"), &json!(true)));
    }

    #[test]
    fn same_payload_replays_and_different_payload_conflicts() {
        let (_root, journal) = journal("turn-replay");
        let first = payload_sha256(&json!({"prompt":"hello","prompt_id":"p","thread_id":"t"}));
        // Key order is not part of the payload.
        let same = payload_sha256(&json!({"thread_id":"t","prompt_id":"p","prompt":"hello"}));
        let other = payload_sha256(&json!({"prompt":"bye","prompt_id":"p","thread_id":"t"}));
        assert_eq!(first, same);
        assert_ne!(first, other);
        assert_eq!(first.len(), 64);
        let refused = |thread, payload| journal.start("p", thread, &request(), payload).err().unwrap();

        let mut run = journal.start("p", Some("t"), &request(), Some(&first)).unwrap();
        let replay = journal.start("p", Some("t"), &request(), Some(&same)).err().unwrap().response;
        assert_eq!(replay.status, 202);
        assert_eq!(
            body(&replay),
            json!({"schema_version":SCHEMA_VERSION,"ok":true,"accepted":true,"replayed":true,"prompt_id":"p","thread_id":"t","phase":"accepted"})
        );
        // The replay did not launch or re-own the attempt.
        assert_eq!(status(&journal, "p").0, "accepted");
        run.launch().unwrap();
        run.finish(&json_response(200, &json!({"ok":true})), false);
        let replay = journal.start("p", Some("t"), &request(), Some(&first)).err().unwrap().response;
        assert_eq!((replay.status, body(&replay)["phase"].clone()), (202, json!("completed")));

        for (thread, payload, code) in [
            (Some("t"), Some(other.as_str()), "prompt_id_conflict"),
            (Some("u"), Some(first.as_str()), "prompt_id_conflict"),
            (Some("t"), None, "prompt_id_already_used"),
        ] {
            let conflict = journal.start("p", thread, &request(), payload).err().unwrap().response;
            assert_eq!(conflict.status, 409);
            assert_eq!(body(&conflict)["error"]["code"], code);
        }
        assert_eq!(status(&journal, "p").0, "completed");
        // After a completed attempt every caller is refused. After a failed one a
        // synchronous caller may retry, as before.
        assert!(refused(Some("t"), Some(&first)).duplicate);
        assert!(refused(Some("t"), Some(&other)).duplicate);
        assert!(!refused(Some("t"), None).duplicate);
        drop(journal.start("lost", Some("t"), &request(), Some(&first)).unwrap());
        assert_eq!(status(&journal, "lost"), ("failed".into(), Some("worker_aborted".into())));
        let retry = journal.start("lost", Some("t"), &request(), Some(&first)).err().unwrap();
        assert_eq!((retry.response.status, retry.duplicate), (202, false));
        // A row stored without a digest cannot prove a match.
        drop(journal.start("bare", Some("t"), &request(), None).unwrap());
        let conflict = journal.start("bare", Some("t"), &request(), Some(&first)).err().unwrap().response;
        assert_eq!(body(&conflict)["error"]["code"], "prompt_id_conflict");
    }

    #[test]
    fn stale_owner_cannot_launch_or_finish_another_owners_attempt() {
        let (_root, journal) = journal("turn-fence");
        let mut run = journal.start("p", Some("t"), &request(), None).unwrap();
        let stale = |journal: &Arc<Journal>| Running {
            journal: journal.clone(),
            id: "p".into(),
            owner: serde_json::to_string(&Owner::new().unwrap()).unwrap(),
            finished: false,
            reply_id: Some("stale".into()),
        };
        let mut other = stale(&journal);
        assert_eq!(other.launch().unwrap_err().status, 409);
        other.update("completed", None);
        assert!(!other.finished);
        other.finished = true;
        assert_eq!(status(&journal, "p").0, "accepted");
        run.launch().unwrap();
        // Dropping a stale handle must not fail the live owner's attempt.
        drop(stale(&journal));
        assert_eq!(status(&journal, "p").0, "running");
        run.finish(&json_response(200, &json!({"ok":true})), false);
        let turn = journal.lookup("p").unwrap();
        assert_eq!((turn["status"].clone(), turn["reply_id"].clone()), (json!("completed"), Value::Null));
    }

    #[test]
    fn startup_keeps_live_owners_and_closes_dead_ones() {
        let (root, journal) = journal("turn-reconcile");
        let live = serde_json::to_string(&Owner::new().unwrap()).unwrap();
        let mut gone = Owner::new().unwrap();
        gone.start_s = Some(1);
        let gone = serde_json::to_string(&gone).unwrap();
        for (id, state, owner) in [
            ("live-accepted", "accepted", &live),
            ("live-running", "running", &live),
            ("dead-accepted", "accepted", &gone),
            ("dead-running", "running", &gone),
            ("dead-completed", "completed", &gone),
            ("dead-cancelled", "cancelled", &gone),
        ] {
            journal.0.lock().unwrap().execute(
                "INSERT INTO turns(prompt_id,status,started_at,updated_at,owner) VALUES(?,?,'s','s',?)",
                params![id, state, owner],
            ).unwrap();
        }
        drop(journal);
        let journal = Journal::open(&root).unwrap();
        for (id, state, code) in [
            ("live-accepted", "accepted", None),
            ("live-running", "running", None),
            ("dead-accepted", "interrupted", Some("pre_launch_abandoned")),
            ("dead-running", "interrupted", Some("daemon_restarted")),
            ("dead-completed", "completed", None),
            ("dead-cancelled", "cancelled", None),
        ] {
            assert_eq!(status(&journal, id), (state.into(), code.map(str::to_owned)), "{id}");
        }
    }

    /// Statements copied from the v1 binary: its table, insert, update and read.
    const V1_CREATE: &str = "CREATE TABLE turns(prompt_id TEXT PRIMARY KEY, thread_id TEXT,
        provider TEXT, model TEXT, status TEXT NOT NULL, started_at TEXT NOT NULL,
        updated_at TEXT NOT NULL, error TEXT, reply_id TEXT, owner TEXT NOT NULL);
        PRAGMA user_version=1;";
    const V1_INSERT: &str = "INSERT INTO turns(prompt_id, thread_id, provider, model, status, started_at, updated_at, owner)
        VALUES(?1,?2,?3,?4,'running',?5,?5,?6) ON CONFLICT(prompt_id) DO NOTHING";
    const V1_UPDATE: &str = "UPDATE turns SET status=?, error=?, reply_id=?, updated_at=?
        WHERE prompt_id=? AND status='running'";

    #[test]
    fn v1_database_upgrades_additively_and_v1_statements_still_work() {
        let root = crate::storage::tests::temp_root("turn-v1-upgrade");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("prompt-turns.sqlite3");
        let live = serde_json::to_string(&Owner::new().unwrap()).unwrap();
        let v1 = Connection::open(&path).unwrap();
        v1.execute_batch(V1_CREATE).unwrap();
        v1.execute(V1_INSERT, params!["old", "t", "test", "m", "s", live]).unwrap();
        drop(v1);

        let journal = Arc::new(Journal::open(&root).unwrap());
        {
            let db = journal.0.lock().unwrap();
            let columns: Vec<String> = db
                .prepare("SELECT name FROM pragma_table_info('turns')").unwrap()
                .query_map([], |row| row.get(0)).unwrap()
                .collect::<rusqlite::Result<_>>().unwrap();
            assert_eq!(
                columns,
                ["prompt_id", "thread_id", "provider", "model", "status", "started_at",
                 "updated_at", "error", "reply_id", "owner", "payload_sha256", "launched_at"]
            );
            assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        }
        // The v1 row survives with empty new columns and stays running for its live owner.
        assert_eq!(status(&journal, "old").0, "running");
        let mut new = journal.start("new", Some("t"), &request(), Some("digest")).unwrap();
        new.launch().unwrap();
        drop(journal);

        // A v1 binary opens the upgraded file: it skips creation, writes with its
        // own column list, reads by name and never lowers the version.
        let old = Connection::open(&path).unwrap();
        let version: i64 = old.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_ne!(version, 0);
        assert_eq!(old.execute(V1_INSERT, params!["v1", "t", "test", "m", "s", live]).unwrap(), 1);
        assert_eq!(old.execute(V1_UPDATE, params!["completed", None::<String>, "r", "u", "v1"]).unwrap(), 1);
        assert_eq!(old.execute(V1_UPDATE, params!["completed", None::<String>, "r", "u", "old"]).unwrap(), 1);
        let read: (String, Option<String>) = old
            .query_row("SELECT * FROM turns WHERE prompt_id='new'", [], |row| {
                Ok((row.get("status")?, row.get("error")?))
            })
            .unwrap();
        assert_eq!(read, ("running".into(), None));
        drop(old);

        // Reopening with v2 keeps the version and every row.
        let journal = Journal::open(&root).unwrap();
        assert_eq!(status(&journal, "v1").0, "completed");
        assert_eq!(status(&journal, "old").0, "completed");
        let db = journal.0.lock().unwrap();
        assert_eq!(db.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 2);
        assert_eq!(db.query_row("SELECT count(*) FROM turns", [], |r| r.get::<_, i64>(0)).unwrap(), 3);
        drop(db);
        drop(new);
    }

    #[test]
    fn newer_version_is_never_lowered() {
        let root = crate::storage::tests::temp_root("turn-newer");
        std::fs::create_dir_all(&root).unwrap();
        drop(Journal::open(&root).unwrap());
        let db = Connection::open(root.join("prompt-turns.sqlite3")).unwrap();
        db.execute_batch("ALTER TABLE turns ADD COLUMN future TEXT; PRAGMA user_version=7;").unwrap();
        drop(db);
        let journal = Arc::new(Journal::open(&root).unwrap());
        assert_eq!(
            journal.0.lock().unwrap().query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(),
            7
        );
        journal.start("p", None, &request(), None).unwrap().launch().unwrap();
    }
}
