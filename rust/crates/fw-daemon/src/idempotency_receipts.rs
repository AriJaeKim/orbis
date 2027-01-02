//! Durable, bounded response receipts for keyed mutations. The claim commits
//! before entering the handler. A crash after dispatch leaves an in-flight
//! receipt, never permission to run the mutation again during the retry window.
//! The execution journal remains responsible for worker recovery and fencing.
#![forbid(unsafe_code)]

use crate::{ports::maintenance, storage, store_registry};
use fw_http_proto::{Response, SCHEMA_VERSION, error, json_response};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const TTL_SECS: i64 = 24 * 60 * 60;
const MAX_RECEIPT_BYTES: usize = 16 * 1024;
const MAX_RECEIPTS: i64 = 65_536;

fn unavailable() -> Response {
    error(503, "idempotency_receipts_unavailable")
}

fn registered_path(id: &str) -> &'static str {
    store_registry::active_stores()
        .find(|spec| spec.id == id)
        .expect("receipt store must be registered")
        .rel_path
}

pub(crate) fn maintain_store(dir: &Path) -> maintenance::StoreOutcome {
    maintenance::maintain_with_opener(
        dir,
        registered_path("idempotency_receipts"),
        |path, flags| Connection::open_with_flags(path, flags),
    )
}

fn open(dir: &Path) -> rusqlite::Result<Connection> {
    let database = registered_path("idempotency_receipts");
    let path = dir.join(database);
    let invalid = |_| rusqlite::Error::InvalidPath(path.clone());
    storage::ensure_dir_no_reparse(dir).map_err(invalid)?;
    let _init = storage::store_lock(&dir.join(registered_path("idempotency_receipts_lock")))
        .map_err(invalid)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        storage::regular_exists_no_follow(&dir.join(format!("{database}{suffix}")))
            .map_err(invalid)?;
    }
    let db = Connection::open_with_flags(
        &path,
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.execute_batch(
        "PRAGMA busy_timeout=5000;
         PRAGMA trusted_schema=OFF;
         PRAGMA secure_delete=ON;
         PRAGMA journal_mode=WAL;
         PRAGMA synchronous=FULL;
         CREATE TABLE IF NOT EXISTS idempotency_receipts (
             scope_sha256 BLOB NOT NULL,
             client_request_id_sha256 BLOB NOT NULL,
             payload_sha256 TEXT NOT NULL,
             owner BLOB NOT NULL,
             expires_at INTEGER NOT NULL,
             status INTEGER,
             receipt BLOB,
             PRIMARY KEY(scope_sha256, client_request_id_sha256)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS receipt_expiry ON idempotency_receipts(expires_at);",
    )?;
    Ok(db)
}

/// Project the same mobile steer metadata for direct and prompt delivery.
pub(crate) fn project_steer(data: &mut Value, key: &str, target: &str) {
    if data["steer_id"].is_string() {
        data["steer"] = json!({"id":data["steer_id"], "requestId":key,
            "target_id":target, "status":"waiting"});
    }
}

pub(crate) struct Claim {
    dir: PathBuf,
    scope: [u8; 32],
    key: [u8; 32],
    owner: [u8; 16],
}

impl Claim {
    /// An existing (scope, key) can only replay its original payload. Including
    /// payload in the UNIQUE constraint alone would permit conflicting inserts.
    pub(crate) fn begin(dir: &Path, scope: &str, key: &str, hash: &str) -> Result<Self, Response> {
        Self::begin_at(dir, scope, key, hash, chrono::Utc::now().timestamp())
            .unwrap_or_else(|_| Err(unavailable()))
    }

    fn begin_at(
        dir: &Path,
        scope: &str,
        key: &str,
        hash: &str,
        now: i64,
    ) -> rusqlite::Result<Result<Self, Response>> {
        let mut claim = Self {
            dir: dir.to_owned(),
            scope: Sha256::digest(scope).into(),
            key: Sha256::digest(key).into(),
            owner: [0; 16],
        };
        if getrandom::fill(&mut claim.owner).is_err() {
            return Ok(Err(unavailable()));
        }
        let mut db = open(dir)?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM idempotency_receipts WHERE expires_at <= ?1",
            [now],
        )?;
        let prior = tx
            .query_row(
                "SELECT payload_sha256, status, receipt FROM idempotency_receipts
             WHERE scope_sha256=?1 AND client_request_id_sha256=?2",
                params![claim.scope, claim.key],
                |row| {
                    let stored: String = row.get(0)?;
                    if stored != hash {
                        return Ok(error(409, "client_request_id_conflict"));
                    }
                    let Some(status) = row.get::<_, Option<u16>>(1)? else {
                        return Ok(json_response(
                            202,
                            &json!({
                                "schema_version": SCHEMA_VERSION, "state":"in_flight",
                                "client_request_id": key, "replayed":true,
                            }),
                        ));
                    };
                    let body: Vec<u8> = row.get(2)?;
                    let mut reply = fw_http_proto::json_bytes_response(status, body);
                    reply
                        .headers
                        .push(("X-Orbis-Idempotent-Replay", "true".into()));
                    Ok(reply)
                },
            )
            .optional()?;
        if let Some(response) = prior {
            tx.commit()?;
            return Ok(Err(response));
        }
        let count: i64 = tx.query_row("SELECT count(*) FROM idempotency_receipts", [], |r| {
            r.get(0)
        })?;
        if count >= MAX_RECEIPTS {
            return Ok(Err(error(503, "idempotency_receipts_full")));
        }
        tx.execute(
            "INSERT INTO idempotency_receipts
             (scope_sha256,client_request_id_sha256,payload_sha256,owner,expires_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![claim.scope, claim.key, hash, claim.owner, now + TTL_SECS],
        )?;
        tx.commit()?;
        Ok(Ok(claim))
    }

    /// Release only confirmed pre-mutation refusals. Owner fencing prevents a
    /// delayed handler from overwriting a newer claim after expiry.
    pub(crate) fn release(self) -> Result<(), Response> {
        let db = open(&self.dir).map_err(|_| unavailable())?;
        match db.execute(
            "DELETE FROM idempotency_receipts WHERE scope_sha256=?1
             AND client_request_id_sha256=?2 AND owner=?3 AND status IS NULL",
            params![self.scope, self.key, self.owner],
        ) {
            Ok(1) => Ok(()),
            _ => Err(unavailable()),
        }
    }

    pub(crate) fn complete(self, status: u16, receipt: &Value) -> Result<(), Response> {
        let body = serde_json::to_vec(receipt).map_err(|_| unavailable())?;
        if body.len() > MAX_RECEIPT_BYTES {
            return Err(unavailable());
        }
        let db = open(&self.dir).map_err(|_| unavailable())?;
        match db.execute(
            "UPDATE idempotency_receipts SET status=?4, receipt=?5, expires_at=?6
             WHERE scope_sha256=?1 AND client_request_id_sha256=?2 AND owner=?3 AND status IS NULL",
            params![
                self.scope,
                self.key,
                self.owner,
                status,
                body,
                chrono::Utc::now().timestamp() + TTL_SECS
            ],
        ) {
            Ok(1) => Ok(()),
            _ => Err(unavailable()),
        }
    }

    /// Retain only receipt metadata. Never copy a prompt, steer message,
    /// provider output, attachment or runner packet into this database.
    pub(crate) fn finish_prompt(
        self,
        response: &Response,
        prompt: Option<&str>,
    ) -> Result<(), Response> {
        let data: Value = serde_json::from_slice(&response.body).map_err(|_| unavailable())?;
        let mut receipt = json!({"schema_version": SCHEMA_VERSION, "replayed": true});
        for key in [
            "ok",
            "accepted",
            "prompt_id",
            "thread_id",
            "run_id",
            "steer_id",
            "queued_count",
            "delivery",
            "delivered_mode",
            "target_active",
            "phase",
        ] {
            if let Some(v) = data
                .get(key)
                .filter(|v| v.is_boolean() || v.is_number() || v.is_string())
            {
                receipt[key] = v.clone();
            }
        }
        if receipt["prompt_id"].is_null()
            && let Some(id) = prompt
        {
            receipt["prompt_id"] = json!(id);
        }
        if let Some(code) = data["error"]["code"].as_str() {
            receipt["error"] = json!({"code":code});
        }
        self.complete(response.status, &receipt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        storage::tests::TempDir,
        web_host_routes::{
            PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest,
            WebHostConfig, respond_api_prompt, respond_prompt_steer,
        },
    };
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };

    fn claim(dir: &Path, scope: &str, body: &[u8]) -> Result<Claim, Response> {
        Claim::begin(
            dir,
            scope,
            "private-key",
            &hex::encode(Sha256::digest(body)),
        )
    }

    #[test]
    fn maintenance_skips_missing_receipts_and_preserves_replay() {
        let dir = TempDir::new("receipt-maintenance");
        assert_eq!(
            maintain_store(dir.path()),
            maintenance::StoreOutcome::SkippedMissing
        );
        assert!(!dir.path().join("idempotency-receipts.sqlite3").exists());
        let begin = || claim(dir.path(), "test", b"payload");
        begin()
            .unwrap()
            .complete(201, &json!({"run_id":"worker"}))
            .unwrap();
        assert!(matches!(
            maintain_store(dir.path()),
            maintenance::StoreOutcome::Maintained(_)
        ));
        assert_eq!(begin().err().unwrap().status, 201);
    }

    #[test]
    fn wal_replay_survives_reopen_scope_conflict_and_no_plaintext() {
        let dir = TempDir::new("receipt-wal");
        let begin = |body: &[u8]| claim(dir.path(), "a", body);
        let first = begin(b"private payload").unwrap();
        let pending = begin(b"private payload").err().unwrap();
        assert_eq!(pending.status, 202);
        assert_eq!(begin(b"different").err().unwrap().status, 409);
        claim(dir.path(), "b", b"different")
            .unwrap()
            .release()
            .unwrap();
        let receipt = json!({"run_id":"remote-1"});
        first.complete(201, &receipt).unwrap();
        let replay = begin(b"private payload").err().unwrap();
        assert_eq!(replay.status, 201);
        assert_eq!(
            serde_json::from_slice::<Value>(&replay.body).unwrap(),
            receipt
        );
        assert_eq!(replay.header("X-Orbis-Idempotent-Replay"), Some("true"));
        assert_eq!(begin(b"changed").err().unwrap().status, 409);
        let db = open(dir.path()).unwrap();
        let mode: String = db
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        let bytes = std::fs::read(dir.path().join("idempotency-receipts.sqlite3")).unwrap();
        for text in ["private payload", "private-key"] {
            assert!(
                !bytes
                    .windows(text.len())
                    .any(|window| window == text.as_bytes())
            );
        }
    }

    #[test]
    fn expiry_at_24h_reclaims_completed_and_abandoned_rows_and_fences_late_owner() {
        let dir = TempDir::new("receipt-ttl");
        let start = chrono::Utc::now().timestamp();
        let begin = |key, now| Claim::begin_at(dir.path(), "a", key, "hash", now).unwrap();
        let old = begin("abandoned", start).unwrap();
        begin("done", start)
            .unwrap()
            .complete(200, &json!({}))
            .unwrap();
        let expiry: i64 = open(dir.path())
            .unwrap()
            .query_row(
                "SELECT max(expires_at) FROM idempotency_receipts",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(expiry >= start + 86400);
        assert_eq!(begin("abandoned", start + 86399).err().unwrap().status, 202);
        assert_eq!(begin("done", expiry - 1).err().unwrap().status, 200);
        let fresh = begin("abandoned", expiry).unwrap();
        assert!(old.complete(200, &json!({})).is_err());
        assert_eq!(begin("abandoned", expiry).err().unwrap().status, 202);
        fresh.release().unwrap();
        assert!(begin("done", expiry).is_ok());
    }

    #[test]
    fn concurrent_connections_admit_exactly_one_writer() {
        let dir = TempDir::new("receipt-race");
        let barrier = Barrier::new(8);
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        match claim(dir.path(), "prompt", b"same") {
                            Ok(_) => 1,
                            Err(reply) => {
                                assert_eq!(reply.status, 202);
                                0
                            }
                        }
                    })
                })
                .collect();
            assert_eq!(
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap())
                    .sum::<usize>(),
                1
            );
        });
    }

    struct Counter(AtomicUsize);
    impl PromptExecutor for Counter {
        fn execute(
            &self,
            req: &ResolvedPromptRequest,
        ) -> Result<PromptExecutionOutput, PromptError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(PromptExecutionOutput {
                reply: "private output".into(),
                provider: req.provider.clone(),
                model: "example".into(),
                latency_ms: Some(1),
            })
        }
    }

    #[test]
    fn prompt_retry_with_reordered_json_replays_without_invoking_executor() {
        let dir = TempDir::new("receipt-prompt");
        let executor = Arc::new(Counter(AtomicUsize::new(0)));
        let mut cfg = WebHostConfig::new().with_prompt_executor(executor.clone());
        cfg.core_dir = Some(dir.path().to_owned());
        let snap = fw_http_proto::Snapshot {
            status: &json!({}).into(),
            providers: &json!({}),
        };
        let send =
            |body: &[u8]| respond_api_prompt(None, body, &snap, Some(&cfg), chrono::Utc::now());
        let first = send(br#"{"prompt":"go","provider":"claude","client_request_id":"send-1"}"#);
        assert_eq!(
            first.status,
            200,
            "{}",
            String::from_utf8_lossy(&first.body)
        );
        let replay = send(br#"{"client_request_id":"send-1","provider":"claude","prompt":"go"}"#);
        assert_eq!(replay.status, first.status);
        assert_eq!(replay.header("X-Orbis-Idempotent-Replay"), Some("true"));
        assert!(!String::from_utf8_lossy(&replay.body).contains("private output"));
        assert_eq!(
            send(br#"{"prompt":"changed","provider":"claude","client_request_id":"send-1"}"#)
                .status,
            409
        );
        assert_eq!(executor.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn mobile_prompt_replay_loads_only_the_matching_durable_reply() {
        use crate::threads::{NewThread, ThreadStore};
        let dir = TempDir::new("receipt-recorded");
        let store = ThreadStore::open(dir.path()).unwrap();
        let model = crate::dispatch_eval::ASTRA_MODEL;
        store
            .create_thread(
                NewThread {
                    id: Some("mobile".into()),
                    title: "Receipt".into(),
                    provider: "codex".into(),
                    model: model.into(),
                    project_id: None,
                },
                chrono::Utc::now(),
            )
            .unwrap();
        let executor = Arc::new(Counter(AtomicUsize::new(0)));
        let mut cfg = WebHostConfig::new()
            .with_prompt_executor(executor.clone())
            .with_prompt_threads(Arc::new(std::sync::Mutex::new(store)));
        cfg.journal = Some(Arc::new(
            crate::web_host_routes::durable_turn::Journal::open(dir.path()).unwrap(),
        ));
        let snap = fw_http_proto::Snapshot {
            status: &json!({}).into(),
            providers: &json!({"codex":{"enabled":true,"models":[model]}}),
        };
        let body = json!({"prompt":"go","thread_id":"mobile","record_in_thread":true,
            "client_request_id":"msg-1","prompt_id":"msg-1"})
        .to_string();
        let send =
            || respond_api_prompt(None, body.as_bytes(), &snap, Some(&cfg), chrono::Utc::now());
        let first = send();
        assert_eq!(
            first.status,
            200,
            "{}",
            String::from_utf8_lossy(&first.body)
        );
        let reply = send();
        let data: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(data["reply"], "private output", "{data}");
        assert_eq!(data["replayed"], true);
        assert_eq!(executor.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn mobile_steer_replays_the_original_id_with_no_second_queue_entry() {
        let dir = TempDir::new("receipt-mobile-steer");
        let mut cfg = WebHostConfig::new();
        cfg.core_dir = Some(dir.path().to_owned());
        let body = br#"{"thread_id":"thread","message":"one","requestId":"mobile-item"}"#;
        let send = || respond_prompt_steer("POST", None, body, Some(&cfg), chrono::Utc::now());
        let first: Value = serde_json::from_slice(&send().body).unwrap();
        let second: Value = serde_json::from_slice(&send().body).unwrap();
        assert_eq!(second["steer"]["id"], first["steer"]["id"]);
        assert_eq!(second["steer"]["requestId"], "mobile-item");
        assert_eq!(second["steer"]["target_id"], "thread");
        assert_eq!(cfg.prompt_steer_queue.list("thread").len(), 1);
    }

    #[test]
    fn queued_steer_succeeds_even_if_receipt_update_fails() {
        let dir = TempDir::new("receipt-steer-failure");
        let mut cfg = WebHostConfig::new();
        cfg.core_dir = Some(dir.path().to_owned());
        open(dir.path())
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER fail_update BEFORE UPDATE ON idempotency_receipts
             BEGIN SELECT RAISE(ABORT, 'test'); END;",
            )
            .unwrap();
        let body = br#"{"thread_id":"thread","message":"once","client_request_id":"lost"}"#;
        let send = || respond_prompt_steer("POST", None, body, Some(&cfg), chrono::Utc::now());
        let reply = send();
        assert_eq!(reply.status, 200);
        let data = serde_json::from_slice::<Value>(&reply.body).unwrap();
        assert_eq!(
            data["steer_id"],
            cfg.prompt_steer_queue.list("thread")[0].id
        );
        assert_eq!(send().status, 202);
        assert_eq!(cfg.prompt_steer_queue.list("thread").len(), 1);
    }

    #[test]
    fn steer_retry_after_drain_and_restart_does_not_requeue() {
        let dir = TempDir::new("receipt-steer");
        let config = || {
            let mut cfg = WebHostConfig::new();
            cfg.core_dir = Some(dir.path().to_owned());
            cfg
        };
        let send = |cfg: &WebHostConfig, text| {
            let req = json!({"thread_id":"thread","message":text,"client_request_id":"same"});
            respond_prompt_steer(
                "POST",
                None,
                req.to_string().as_bytes(),
                Some(cfg),
                chrono::Utc::now(),
            )
        };
        let cfg = config();
        let first = send(&cfg, "first");
        assert_eq!(first.status, 200);
        assert_eq!(cfg.prompt_steer_queue.drain("thread").len(), 1);
        drop(cfg);
        let cfg = config();
        let replay = send(&cfg, "first");
        assert_eq!(replay.header("X-Orbis-Idempotent-Replay"), Some("true"));
        assert_eq!(
            serde_json::from_slice::<Value>(&first.body).unwrap()["steer_id"],
            serde_json::from_slice::<Value>(&replay.body).unwrap()["steer_id"]
        );
        assert_eq!(send(&cfg, "changed").status, 409);
        assert!(cfg.prompt_steer_queue.list("thread").is_empty());
    }
}
