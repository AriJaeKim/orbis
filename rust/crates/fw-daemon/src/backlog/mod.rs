#![forbid(unsafe_code)]

//! Local queue authority. Reconciliation accepts observations, never infers completion from absence.
mod authority;
pub(crate) use authority::{forward, forwards, receive};
mod distributed_claims;
pub(crate) mod fencing;
pub use fencing::StaleFenceEpoch;
pub(crate) use distributed_claims::is_lease_path;
pub(crate) mod file_scope;
mod intake;
#[cfg(test)]
mod intake_tests;
mod queue;
pub(crate) mod replication;
#[cfg(test)]
pub(crate) use replication::seam;
pub(crate) use queue::QueueSync;
pub(crate) use replication::pending_records;
mod routes;
pub(crate) mod scheduled_actions;
mod scheduled_work;
mod schema;
mod snapshot;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod hardening_tests;
pub(crate) use routes::{respond, save_prompt};
pub use scheduled_work::{Backlogged, enqueue_scheduled, schedule_source};
pub use snapshot::{Document, backlog_documents};
pub(crate) use snapshot::{ACTIVE_ROWS_FILTER, ActiveBacklogRow};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

#[derive(Debug, PartialEq)]
pub enum Error {
    Invalid,
    Conflict,
    Missing,
    Unavailable,
    StaleFenceEpoch(StaleFenceEpoch),
    StaleFencingToken,
}
impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        if err.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
            Self::Conflict
        } else {
            Self::Unavailable
        }
    }
}
type Result<T> = std::result::Result<T, Error>;

pub use fw_contract::work::BacklogEntry as Entry;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalReceipt {
    #[serde(deserialize_with = "schema::receipt_kind")]
    pub kind: String,
    pub reference: String,
    pub at: DateTime<Utc>,
    pub note: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
    // Only unclaimed rows accept an operator receipt without a lease epoch.
    claim_fence_epoch: Option<i64>,
    status: String,
    #[serde(alias = "terminal_receipt", alias = "terminal_receipt_json")]
    receipt: TerminalReceipt,
}

fn valid_priority(s: &str) -> bool {
    matches!(s, "P0" | "P1" | "P2" | "P3")
}
fn active(s: &str) -> bool {
    matches!(
        s,
        "orphan_no_pr"
            | "in_progress"
            | "in_review"
            | "proposed"
            | "todo"
            | "blocked"
            | "pr_closed_unmerged"
            | "worktree_missing"
    )
}
fn blank(s: &str) -> bool {
    s.trim().is_empty() || s.contains('\0')
}

const MAX_TITLE_BYTES: usize = crate::feature_requests::MAX_PROMPT_BYTES;
const SCHEDULE_NOTES_HEADER_OVERHEAD_BYTES: usize = 512;
const MAX_NOTES_BYTES: usize =
    crate::schedules::MAX_PROMPT_BYTES + SCHEDULE_NOTES_HEADER_OVERHEAD_BYTES;
const MAX_REPO_BYTES: usize = 256;
const MAX_OWNER_BYTES: usize = 128;
const MAX_SOURCE_BYTES: usize = 256;
const MAX_BRANCH_BYTES: usize = 512;
const MAX_WORKTREE_BYTES: usize = 1024;
const MAX_HEAD_SHA_BYTES: usize = 64;
const MAX_SLICE_BYTES: usize = 128;
const MAX_RECEIPT_NOTE_BYTES: usize = 2048;
const MAX_RECEIPT_REFERENCE_BYTES: usize = 1024;
const MAX_ACTIVE_BACKLOG_ITEMS: i64 = 10_000;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CACHED_LEDGERS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileIdentity {
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(not(any(unix, windows)))]
    len: u64,
}

struct CachedLedger {
    ledger: Arc<Mutex<Ledger>>,
    identity: FileIdentity,
    last_used: u64,
}

#[derive(Default)]
struct LedgerCache {
    entries: HashMap<PathBuf, CachedLedger>,
    tick: u64,
}

impl LedgerCache {
    fn lock(cache: &Mutex<Self>) -> std::sync::MutexGuard<'_, Self> {
        cache.lock().unwrap_or_else(|poisoned| {
            let mut guard = poisoned.into_inner();
            guard.entries.clear();
            cache.clear_poison();
            guard
        })
    }

    fn lookup(&mut self, key: &Path, identity: Option<FileIdentity>) -> Option<Arc<Mutex<Ledger>>> {
        let entry = self.entries.get_mut(key)?;
        if Some(entry.identity) != identity || entry.ledger.is_poisoned() {
            return None;
        }
        self.tick = self.tick.wrapping_add(1);
        entry.last_used = self.tick;
        Some(Arc::clone(&entry.ledger))
    }
}

static SHARED_LEDGERS: OnceLock<Mutex<LedgerCache>> = OnceLock::new();

fn validate_ledger_dir(dir: &Path) -> Result<PathBuf> {
    crate::storage::ensure_dir_no_reparse(dir).map_err(|_| Error::Unavailable)?;
    for suffix in ["", "-wal", "-shm", "-journal"] {
        crate::storage::regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}")))
            .map_err(|_| Error::Unavailable)?;
    }
    Ok(dir.join("backlog.sqlite3"))
}

fn file_identity(path: &Path) -> Result<Option<FileIdentity>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if crate::storage::is_reparse_or_symlink(&meta) || !meta.is_file() {
                return Err(Error::Unavailable);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                Ok(Some(FileIdentity {
                    dev: meta.dev(),
                    ino: meta.ino(),
                }))
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                Ok(Some(FileIdentity {
                    creation_time: meta.creation_time(),
                }))
            }
            #[cfg(not(any(unix, windows)))]
            {
                Ok(Some(FileIdentity { len: meta.len() }))
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Unavailable),
    }
}

pub(crate) fn normalize_repo(repo: &str) -> Result<String> {
    if repo.len() > MAX_REPO_BYTES {
        return Err(Error::Invalid);
    }
    let lower = repo.trim().to_ascii_lowercase();
    let repo = lower.trim_end_matches(".git").trim_end().to_owned();
    if blank(&repo) || repo.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(repo)
}

pub struct Ledger(Connection, Option<u64>);
mod slot_refill_dispatch;
pub(crate) use slot_refill_dispatch::{PeerEnd, refill_prompt, retry_allowed};
mod refill_claims;
pub(crate) use refill_claims::{
    begin_refill_launch, has_refill_work, record_refill_worker, reconcile_refills,
};
impl Ledger {
    fn open_validated(path: &Path) -> Result<Self> {
        // Concurrent first opens can race the journal-mode switch before WAL is active.
        // Serialize initialization per database without holding the shared cache lock.
        static OPENS: OnceLock<crate::concurrency::FileMutationQueue> = OnceLock::new();
        let _guard = OPENS.get_or_init(Default::default).lock_file(path)
            .map_err(|_| Error::Unavailable)?;
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // Distrust the stored schema before anything reads it.
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL;
             PRAGMA recursive_triggers=ON;",
        )?;
        schema::initialize(&conn)?;
        Ok(Self(conn, None))
    }
    pub fn open(dir: &Path) -> Result<Self> {
        let path = validate_ledger_dir(dir)?;
        Self::open_validated(&path)
    }
    /// Bind an independent writer to its lease. Never change the epoch of a
    /// cached shared connection on behalf of another caller.
    pub fn open_fenced(dir: &Path, incoming_epoch: u64) -> Result<Self> {
        let mut ledger = Self::open(dir)?;
        ledger.1 = Some(incoming_epoch);
        Ok(ledger)
    }
    pub(crate) fn open_readonly(dir: &Path, busy_timeout_ms: u64) -> Result<Connection> {
        crate::storage::verify_dir_no_reparse(dir).map_err(|_| Error::Unavailable)?;
        let path = dir.join("backlog.sqlite3");
        if !crate::storage::regular_exists_no_follow(&path).map_err(|_| Error::Unavailable)? {
            return Err(Error::Missing);
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            crate::storage::regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}")))
                .map_err(|_| Error::Unavailable)?;
        }
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(busy_timeout_ms))?;
        conn.execute_batch(
            "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; PRAGMA query_only=ON;",
        )?;
        Ok(conn)
    }
    pub fn shared(dir: &Path) -> Result<Arc<Mutex<Self>>> {
        Self::shared_in(
            dir,
            SHARED_LEDGERS.get_or_init(Mutex::default),
            Self::open_validated,
        )
    }
    fn shared_in(
        dir: &Path,
        cache_lock: &Mutex<LedgerCache>,
        open: impl FnOnce(&Path) -> Result<Self>,
    ) -> Result<Arc<Mutex<Self>>> {
        let path = validate_ledger_dir(dir)?;
        let key = std::path::absolute(dir).map_err(|_| Error::Unavailable)?;
        let current_identity = file_identity(&path)?;
        let stale = {
            let mut cache = LedgerCache::lock(cache_lock);
            if let Some(hit) = cache.lookup(&key, current_identity) {
                return Ok(hit);
            }
            cache.entries.remove(&key)
        };
        drop(stale);

        // SQLite can wait for a writer during initialization. Keep other paths available.
        let ledger = open(&path)?;
        let identity = file_identity(&path)?.ok_or(Error::Unavailable)?;
        let mut cache = LedgerCache::lock(cache_lock);
        if let Some(winner) = cache.lookup(&key, Some(identity)) {
            return Ok(winner);
        }
        cache.entries.remove(&key);
        while cache.entries.len() >= MAX_CACHED_LEDGERS {
            let Some(oldest_key) = cache
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(dir_key, _)| dir_key.clone())
            else {
                break;
            };
            cache.entries.remove(&oldest_key);
        }
        cache.tick = cache.tick.wrapping_add(1);
        let last_used = cache.tick;
        let shared = Arc::new(Mutex::new(ledger));
        cache.entries.insert(
            key,
            CachedLedger {
                ledger: Arc::clone(&shared),
                identity,
                last_used,
            },
        );
        Ok(shared)
    }
    fn write<T>(&mut self, action: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(epoch) = self.1 && let Some(stale) = fencing::advance(&tx, epoch)? {
            return Err(Error::StaleFenceEpoch(stale));
        }
        let result = action(&tx)?;
        tx.commit()?;
        Ok(result)
    }
    pub fn upsert(&mut self, e: &Entry) -> Result<String> {
        self.write(|tx| merge(tx, e, &Utc::now().to_rfc3339(), "upsert"))
    }
    /// Apply one collector pass atomically. Missing observations leave prior work intact.
    /// Collectors report partial coverage via degraded and supply explicit nonterminal states.
    pub fn reconcile(&mut self, observations: &[Entry], degraded: Option<&str>) -> Result<()> {
        if degraded.is_some_and(|value| value.len() > MAX_NOTES_BYTES) {
            return Err(Error::Invalid);
        }
        self.write(|tx| {
            let now = Utc::now().to_rfc3339();
            for e in observations {
                // Unkeyed observations would duplicate a todo on every collector pass.
                if e.pr_number.is_none() && e.branch.is_none() {
                    return Err(Error::Invalid);
                }
                merge(tx, e, &now, "reconcile")?;
            }
            record_sync(tx, &now, degraded)
        })
    }
    fn close(&mut self, id: &str, c: Close) -> Result<()> {
        let r = c.receipt;
        if !matches!(
            (c.status.as_str(), r.kind.as_str()),
            ("done", "merged_pr" | "already_merged_history")
                | ("dropped", "dropped_by_owner" | "superseded_by")
        ) || blank(&r.reference)
            || r.reference.len() > MAX_RECEIPT_REFERENCE_BYTES
            || r.note.len() > MAX_RECEIPT_NOTE_BYTES
            || blank(&r.note)
            || r.reference.trim() == id
        {
            return Err(Error::Invalid);
        }
        self.write(|tx| {
            let now = Utc::now();
            let tick = distributed_claims::clock_tick(tx, now)?;
            let (epoch, expires): (i64, Option<i64>) = tx.query_row(
                "SELECT claim_fence_epoch,claim_expires_at FROM backlog_items WHERE id=?",
                [id], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?.ok_or(Error::Missing)?;
            // The schema pairs claim_expires_at with claim_lease_id. Check under
            // the receipt's write lock so a replacement cannot race this decision.
            if (expires.is_some() || c.claim_fence_epoch.is_some())
                && (epoch <= 0 || c.claim_fence_epoch != Some(epoch)
                    || expires.is_none_or(|end| end <= tick.timestamp_millis()))
            {
                return Err(Error::StaleFencingToken);
            }
            let now = now.to_rfc3339();
            if r.kind == "superseded_by"
                && !tx
                    .prepare("SELECT 1 FROM backlog_items WHERE id=?")?
                    .exists([&r.reference])?
            {
                return Err(Error::Invalid);
            }
            // A refill worker can still be running. Only reconciliation can
            // release its reservation safely, so defer closure until then.
            if tx.prepare("SELECT 1 FROM refill_claims WHERE item_id=?")?.exists([id])? {
                return Err(Error::Conflict);
            }
            let receipt = serde_json::to_string(&r).map_err(|_| Error::Invalid)?;
            let changed = tx.execute(
                "UPDATE backlog_items SET status=?1,terminal_receipt_json=?2,updated_at=?3,
                 claim_owner_host=NULL,claim_worker_id=NULL,claim_lease_id=NULL,claim_expires_at=NULL
                 WHERE id=?4 AND terminal_receipt_json IS NULL AND status!='proposed'",
                params![c.status, receipt, now, id],
            )?;
            if changed == 0 {
                let exists = tx
                    .prepare("SELECT 1 FROM backlog_items WHERE id=?")?
                    .exists([id])?;
                return Err(if exists {
                    Error::Conflict
                } else {
                    Error::Missing
                });
            }
            event(tx, id, &now, "close")
        })
    }
}
fn record_sync(tx: &Transaction, now: &str, degraded: Option<&str>) -> Result<()> {
    tx.execute(
        "INSERT INTO backlog_sync VALUES(1,?1,?2)
         ON CONFLICT(singleton) DO UPDATE SET last_reconciled_at=?1,degraded=?2",
        params![now, degraded],
    )?;
    Ok(())
}
fn event(tx: &Transaction, id: &str, now: &str, kind: &str) -> Result<()> {
    let detail = serde_json::to_string(&snapshot::item(tx, id)?).map_err(|_| Error::Unavailable)?;
    tx.execute(
        "INSERT INTO backlog_events(item_id,at,event_kind,detail_json) VALUES(?,?,?,?)",
        params![id, now, kind, detail],
    )?;
    Ok(())
}
fn validate_entry(e: &Entry) -> Result<String> {
    let repo = normalize_repo(&e.repo)?;
    if blank(&e.title)
        || e.title.len() > MAX_TITLE_BYTES
        || [
            (&e.owner, MAX_OWNER_BYTES),
            (&e.source, MAX_SOURCE_BYTES),
            (&e.branch, MAX_BRANCH_BYTES),
            (&e.worktree, MAX_WORKTREE_BYTES),
            (&e.head_sha, MAX_HEAD_SHA_BYTES),
            (&e.notes, MAX_NOTES_BYTES),
        ]
        .iter()
        .any(|(field, max)| field.as_ref().is_some_and(|v| v.len() > *max))
        || e.branch
            .as_deref()
            .is_some_and(|b| blank(b) || b.trim() != b || b.chars().any(char::is_control))
        || e.priority.as_deref().is_some_and(|p| !valid_priority(p))
        || e.status.as_deref().is_some_and(|s| !active(s))
        || e.pr_number.is_some_and(|n| n <= 0)
        || [&e.slice_id, &e.parent_id].into_iter().flatten()
            .any(|v| blank(v) || v.trim() != v || v.len() > MAX_SLICE_BYTES || v.chars().any(char::is_control))
    {
        return Err(Error::Invalid);
    }
    Ok(repo)
}
fn admit_active(tx: &Transaction) -> Result<()> {
    // The immediate transaction serializes this count and the insert, including scheduled work.
    let dir = tx.path().and_then(|path| Path::new(path).parent()).ok_or(Error::Unavailable)?;
    let state = crate::toggles::ToggleStore::new(dir).load().map_err(|_| Error::Unavailable)?;
    let queued: i64 = tx.query_row(
        "SELECT count(*) FROM backlog_items WHERE terminal_receipt_json IS NULL AND status!='proposed'",
        [], |row| row.get(0),
    )?;
    if queued >= MAX_ACTIVE_BACKLOG_ITEMS
        || crate::engine_limits_gate::admit_backlog_item(&state, queued.try_into().ok()).is_err()
    {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn merge(tx: &Transaction, e: &Entry, now: &str, kind: &str) -> Result<String> {
    // Only intake can create proposals. Generic upserts must never bypass review.
    if e.status.as_deref() == Some("proposed") {
        return Err(Error::Invalid);
    }
    merge_with_intake(tx, e, now, kind, None)
}
fn merge_with_intake(
    tx: &Transaction, e: &Entry, now: &str, kind: &str, metadata: Option<&intake::Metadata>,
) -> Result<String> {
    let repo = validate_entry(e)?;
    let scope = file_scope::store(&file_scope::normalize(&e.file_scope)?)?;
    // Taking a reserved key would leave an unconfirmed completion impossible to undo.
    if let Some(done) = replication::reserved_key(tx, &repo, e.branch.as_deref(), e.pr_number)? {
        // A collector sees the work again on its next pass.
        return if kind == "reconcile" { Ok(done) } else { Err(Error::Conflict) };
    }
    let mut stmt = tx.prepare(
        "SELECT id,pr_number,claim_lease_id IS NOT NULL,file_scope,parent_id FROM backlog_items WHERE repo=?1 AND terminal_receipt_json IS NULL
         AND (pr_number=?2 OR branch=?3) ORDER BY pr_number=?2 DESC",
    )?;
    let mut matches = stmt.query(params![repo, e.pr_number, e.branch])?;
    let id = if let Some(row) = matches.next()? {
        let id: String = row.get(0)?;
        if kind == "queue_added" { return Err(Error::Conflict); }
        let old: Option<i64> = row.get(1)?;
        let (leased, old_scope, old_parent): (bool, Option<String>, Option<String>) =
            (row.get(2)?, row.get(3)?, row.get(4)?);
        if matches.next()?.is_some() || old.zip(e.pr_number).is_some_and(|(a, b)| a != b) {
            return Err(Error::Conflict);
        }
        // Other leases were checked against the stored scope. A new parent could form a cycle.
        if (leased && scope.is_some() && scope != old_scope)
            || (e.parent_id.is_some() && e.parent_id != old_parent)
        {
            return Err(Error::Conflict);
        }
        // Only the lease API reopens a leased task.
        tx.execute(
            "UPDATE backlog_items SET title=?1, priority=coalesce(?2,priority),
             status=CASE WHEN claim_lease_id IS NOT NULL AND ?3='todo' THEN status ELSE coalesce(?3,status) END,
             owner=coalesce(?4,owner), source=coalesce(?5,source),
             branch=coalesce(?6,branch), worktree=coalesce(?7,worktree),
             pr_number=coalesce(?8,pr_number), head_sha=coalesce(?9,head_sha),
             notes=coalesce(?10,notes), updated_at=?11,
             slice_id=coalesce(?13,slice_id), file_scope=coalesce(?14,file_scope) WHERE id=?12",
            params![
                e.title,
                e.priority,
                e.status,
                e.owner,
                e.source,
                e.branch,
                e.worktree,
                e.pr_number,
                e.head_sha,
                e.notes,
                now,
                id,
                e.slice_id,
                scope
            ],
        )?;
        id
    } else {
        if metadata.is_some() {
            intake::admit_proposal(tx)?;
        } else {
            admit_active(tx)?;
        }
        if let Some(parent) = &e.parent_id {
            // An active parent would be worked on twice, once by its own holder.
            let open: Option<bool> = tx.query_row(
                "SELECT status='todo' AND claim_lease_id IS NULL FROM backlog_items WHERE id=? AND repo=?",
                params![parent, repo], |row| row.get(0),
            ).optional()?;
            if !open.ok_or(Error::Invalid)? { return Err(Error::Conflict); }
        }
        tx.query_row(
            "INSERT INTO backlog_items(repo,title,priority,status,owner,source,branch,worktree,
             pr_number,head_sha,notes,created_at,updated_at,slice_id,parent_id,file_scope,identity_hash,dedupe_key,tags,routine)
             VALUES(?1,?2,coalesce(?3,'P2'),coalesce(?4,'todo'),?5,?6,?7,?8,?9,?10,?11,?12,?12,?13,?14,?15,?16,?17,?18,?19)
             RETURNING id",
            params![
                repo,
                e.title,
                e.priority,
                e.status,
                e.owner,
                e.source,
                e.branch,
                e.worktree,
                e.pr_number,
                e.head_sha,
                e.notes,
                now,
                e.slice_id,
                e.parent_id,
                scope,
                replication::digest(&repo, &e.title),
                metadata.map(|m| &m.key),
                metadata.and_then(|m| m.tags.as_ref()),
                metadata.and_then(|m| m.routine)
            ],
            |r| r.get(0),
        )?
    };
    event(tx, &id, now, kind)?;
    Ok(id)
}

pub(crate) fn maintain_store(dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(dir, "backlog.sqlite3", |path, flags| {
        let conn = Connection::open_with_flags(path, flags)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        Ok(conn)
    })
}
