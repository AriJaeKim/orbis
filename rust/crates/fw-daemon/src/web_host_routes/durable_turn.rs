//! One journal per daemon state directory. Only the startup owner opens it.
//! Store identifiers and error codes here. Reply text stays in the thread store.
use super::*;
use crate::execution_journal::Owner;
use rusqlite::{Connection, params};
use std::sync::Mutex;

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
            ); PRAGMA user_version=1;",
            )?;
        }
        // DEV and the primary can share a state directory. Another process
        // starting is not evidence that its peer stopped executing a turn.
        let owners = db
            .prepare("SELECT DISTINCT owner FROM turns WHERE status='running'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for encoded in owners {
            if serde_json::from_str::<Owner>(&encoded).map_or(true, |owner| owner.gone()) {
                db.execute(
                    "UPDATE turns SET status='interrupted', error='daemon_restarted', updated_at=?
                     WHERE status='running' AND owner=?",
                    params![Utc::now().to_rfc3339(), encoded],
                )?;
            }
        }
        db.commit()?;
        Ok(Self(Mutex::new(connection)))
    }
    pub(super) fn start(
        self: &Arc<Self>,
        id: &str,
        thread: Option<&str>,
        req: &ResolvedPromptRequest,
    ) -> Result<Running, Response> {
        let db = self
            .0
            .lock()
            .map_err(|_| error(503, "journal_unavailable"))?;
        let owner = Owner::new().map_err(|_| error(503, "journal_unavailable"))?;
        let encoded =
            serde_json::to_string(&owner).map_err(|_| error(503, "journal_unavailable"))?;
        let n = db.execute(
            "INSERT INTO turns(prompt_id, thread_id, provider, model, status, started_at, updated_at, owner)
             VALUES(?1,?2,?3,?4,'running',?5,?5,?6) ON CONFLICT(prompt_id) DO NOTHING",
            params![id, thread, req.provider, req.model, Utc::now().to_rfc3339(), encoded],
        ).map_err(|_| error(503, "journal_unavailable"))?;
        if n == 0 {
            return Err(error(409, "prompt_id_already_used"));
        }
        Ok(Running {
            journal: self.clone(),
            id: id.into(),
            finished: false,
            reply_id: None,
        })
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
pub(super) struct Running {
    journal: Arc<Journal>,
    id: String,
    finished: bool,
    pub(super) reply_id: Option<String>,
}
impl Running {
    fn update(&mut self, status: &str, code: Option<&str>) {
        if let Ok(db) = self.journal.0.lock() {
            self.finished = matches!(
                db.execute(
                    "UPDATE turns SET status=?, error=?, reply_id=?, updated_at=?
                 WHERE prompt_id=? AND status='running'",
                    params![
                        status,
                        code,
                        self.reply_id,
                        Utc::now().to_rfc3339(),
                        self.id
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
                if code == "prompt_interrupted" {
                    "interrupted"
                } else {
                    "failed"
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
        1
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
