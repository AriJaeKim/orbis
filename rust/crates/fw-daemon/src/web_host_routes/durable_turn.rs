//! One journal per daemon state directory. Only the startup owner opens it.
//! Store identifiers and error codes here. Reply text stays in the thread store.
use super::*;
use crate::execution_journal::Owner;
use rusqlite::{Connection, params};
use std::sync::Mutex;

pub(crate) struct Journal(Mutex<Connection>);
impl Journal {
    pub(crate) fn open(dir: &std::path::Path) -> rusqlite::Result<Self> {
        let db = Connection::open(dir.join("prompt-turns.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS turns(
                prompt_id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT, model TEXT,
                status TEXT NOT NULL, started_at TEXT NOT NULL, updated_at TEXT NOT NULL,
                error TEXT, reply_id TEXT, owner TEXT NOT NULL
            )",
        )?;
        // DEV and the primary can share a state directory. Another process
        // starting is not evidence that its peer stopped executing a turn.
        let owners = db
            .prepare("SELECT DISTINCT owner FROM turns WHERE status='running'")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for encoded in owners {
            let owner: Owner = serde_json::from_str(&encoded).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            if owner.gone() {
                db.execute(
                    "UPDATE turns SET status='interrupted', error='daemon_restarted', updated_at=?
                     WHERE status='running' AND owner=?",
                    params![Utc::now().to_rfc3339(), encoded],
                )?;
            }
        }
        Ok(Self(Mutex::new(db)))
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
                "INSERT INTO turns VALUES(?,'t','test','m','running','s','s',NULL,NULL,?)",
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
