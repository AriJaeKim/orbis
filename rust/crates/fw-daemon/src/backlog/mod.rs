//! Local queue authority. Reconciliation accepts observations, never infers completion from absence.
mod routes;
pub(crate) mod scheduled_actions;
mod scheduled_work;
mod schema;
mod snapshot;
#[cfg(test)]
mod tests;
pub(crate) use routes::{respond, save_prompt};
pub use scheduled_work::{Backlogged, enqueue_scheduled, schedule_source};
pub use snapshot::{Document, backlog_documents};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{path::Path, time::Duration};

#[derive(Debug, PartialEq)]
pub enum Error {
    Invalid,
    Conflict,
    Missing,
    Unavailable,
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

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    #[serde(alias = "project_id")]
    pub repo: String,
    #[serde(alias = "prompt")]
    pub title: String,
    pub priority: Option<String>,
    pub status: Option<String>,
    pub owner: Option<String>,
    pub source: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub pr_number: Option<i64>,
    pub head_sha: Option<String>,
    pub notes: Option<String>,
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TerminalReceipt {
    pub kind: String,
    pub reference: String,
    pub at: DateTime<Utc>,
    pub note: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Close {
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
const MAX_RECEIPT_NOTE_BYTES: usize = 2048;
const MAX_RECEIPT_REFERENCE_BYTES: usize = 1024;
const MAX_ACTIVE_BACKLOG_ITEMS: i64 = 10_000;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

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

pub struct Ledger(Connection);
mod slot_refill_dispatch;
impl Ledger {
    pub fn open(dir: &Path) -> Result<Self> {
        crate::storage::ensure_dir_no_reparse(dir).map_err(|_| Error::Unavailable)?;
        let path = dir.join("backlog.sqlite3");
        for suffix in ["", "-wal", "-shm", "-journal"] {
            crate::storage::regular_exists_no_follow(&dir.join(format!("backlog.sqlite3{suffix}")))
                .map_err(|_| Error::Unavailable)?;
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::default() | rusqlite::OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA journal_mode=WAL; PRAGMA recursive_triggers=ON;",
        )?;
        conn.execute_batch(schema::SCHEMA)?;
        Ok(Self(conn))
    }
    fn write<T>(&mut self, action: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let tx = self
            .0
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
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
            tx.execute(
                "INSERT INTO backlog_sync VALUES(1,?1,?2)
                 ON CONFLICT(singleton) DO UPDATE SET last_reconciled_at=?1,degraded=?2",
                params![now, degraded],
            )?;
            Ok(())
        })
    }
    fn close(&mut self, id: &str, c: Close) -> Result<()> {
        let r = c.receipt;
        if !matches!(
            (c.status.as_str(), r.kind.as_str()),
            ("done", "merged_pr" | "already_merged_history")
                | ("dropped", "dropped_by_ariel" | "superseded_by")
        ) || blank(&r.reference)
            || r.reference.len() > MAX_RECEIPT_REFERENCE_BYTES
            || r.note.len() > MAX_RECEIPT_NOTE_BYTES
            || blank(&r.note)
            || r.reference.trim() == id
        {
            return Err(Error::Invalid);
        }
        self.write(|tx| {
            let now = Utc::now().to_rfc3339();
            if r.kind == "superseded_by"
                && !tx
                    .prepare("SELECT 1 FROM backlog_items WHERE id=?")?
                    .exists([&r.reference])?
            {
                return Err(Error::Invalid);
            }
            let receipt = serde_json::to_string(&r).map_err(|_| Error::Invalid)?;
            let changed = tx.execute(
                "UPDATE backlog_items SET status=?1,terminal_receipt_json=?2,updated_at=?3
                 WHERE id=?4 AND terminal_receipt_json IS NULL",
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
fn event(tx: &Transaction, id: &str, now: &str, kind: &str) -> Result<()> {
    let detail = serde_json::to_string(&snapshot::item(tx, id)?).map_err(|_| Error::Unavailable)?;
    tx.execute(
        "INSERT INTO backlog_events(item_id,at,event_kind,detail_json) VALUES(?,?,?,?)",
        params![id, now, kind, detail],
    )?;
    Ok(())
}
fn merge(tx: &Transaction, e: &Entry, now: &str, kind: &str) -> Result<String> {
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
    {
        return Err(Error::Invalid);
    }
    let mut stmt = tx.prepare(
        "SELECT id,pr_number FROM backlog_items WHERE repo=?1 AND terminal_receipt_json IS NULL
         AND (pr_number=?2 OR branch=?3) ORDER BY pr_number=?2 DESC",
    )?;
    let mut matches = stmt.query(params![repo, e.pr_number, e.branch])?;
    let id = if let Some(row) = matches.next()? {
        let id: String = row.get(0)?;
        let old: Option<i64> = row.get(1)?;
        if matches.next()?.is_some() || old.zip(e.pr_number).is_some_and(|(a, b)| a != b) {
            return Err(Error::Conflict);
        }
        tx.execute(
            "UPDATE backlog_items SET title=?1, priority=coalesce(?2,priority),
             status=coalesce(?3,status), owner=coalesce(?4,owner), source=coalesce(?5,source),
             branch=coalesce(?6,branch), worktree=coalesce(?7,worktree),
             pr_number=coalesce(?8,pr_number), head_sha=coalesce(?9,head_sha),
             notes=coalesce(?10,notes), updated_at=?11 WHERE id=?12",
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
                id
            ],
        )?;
        id
    } else {
        if tx
            .prepare(
                "SELECT 1 FROM backlog_items WHERE terminal_receipt_json IS NULL LIMIT 1 OFFSET ?",
            )?
            .exists([MAX_ACTIVE_BACKLOG_ITEMS - 1])?
        {
            return Err(Error::Conflict);
        }
        tx.query_row(
            "INSERT INTO backlog_items(repo,title,priority,status,owner,source,branch,worktree,
             pr_number,head_sha,notes,created_at,updated_at)
             VALUES(?1,?2,coalesce(?3,'P2'),coalesce(?4,'todo'),?5,?6,?7,?8,?9,?10,?11,?12,?12)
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
                now
            ],
            |r| r.get(0),
        )?
    };
    event(tx, &id, now, kind)?;
    Ok(id)
}
