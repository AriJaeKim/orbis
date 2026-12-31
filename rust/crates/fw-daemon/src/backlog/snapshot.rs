use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct Item {
    #[serde(skip)]
    seq: i64,
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    dedupe_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    routine: Option<bool>,
    #[serde(flatten)]
    pub(super) entry: Entry,
    created_at: String,
    updated_at: String,
    terminal_receipt_json: Option<TerminalReceipt>,
    #[serde(flatten)]
    claim: Claim,
}
/// Never includes the lease ID, which would let any reader act as the holder.
#[derive(Default, Serialize)]
struct Claim {
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_fence_epoch: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_owner_host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_worker_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_pr_url: Option<String>,
}
const SELECT: &str = "SELECT id,repo,title,priority,status,owner,source,branch,worktree,pr_number,head_sha,notes,created_at,updated_at,terminal_receipt_json,\
        slice_id,parent_id,file_scope,claim_owner_host,claim_worker_id,claim_expires_at,claim_pr_url,dedupe_key,tags,routine,seq,claim_fence_epoch FROM backlog_items";
fn read(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        seq: r.get(25)?,
        id: r.get(0)?,
        dedupe_key: r.get(22)?,
        tags: r.get::<_, Option<String>>(23)?.map(|raw| serde_json::from_str(&raw))
            .transpose().map_err(|_| rusqlite::Error::InvalidQuery)?,
        routine: r.get(24)?,
        entry: Entry {
            repo: r.get(1)?,
            title: r.get(2)?,
            priority: r.get(3)?,
            status: r.get(4)?,
            owner: r.get(5)?,
            source: r.get(6)?,
            branch: r.get(7)?,
            worktree: r.get(8)?,
            pr_number: r.get(9)?,
            head_sha: r.get(10)?,
            notes: r.get(11)?,
            slice_id: r.get(15)?,
            parent_id: r.get(16)?,
            file_scope: file_scope::parse(r.get(17)?).map_err(|_| rusqlite::Error::InvalidQuery)?,
        },
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
        terminal_receipt_json: r
            .get::<_, Option<String>>(14)?
            .map(|s| {
                serde_json::from_str(&s).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        14,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })
            })
            .transpose()?,
        claim: Claim {
            claim_fence_epoch: Some(r.get(26)?).filter(|epoch| *epoch != 0),
            claim_owner_host: r.get(18)?,
            claim_worker_id: r.get(19)?,
            claim_expires_at: r.get::<_, Option<i64>>(20)?.map(distributed_claims::timestamp).transpose()
                .map_err(|_| rusqlite::Error::InvalidQuery)?,
            claim_pr_url: r.get(21)?,
        },
    })
}
pub(super) fn item(db: &Connection, id: &str) -> Result<Item> {
    Ok(db.query_row(&format!("{SELECT} WHERE id=?"), [id], read)?)
}
#[derive(Default)]
pub(super) struct Filter {
    pub status: Option<String>,
    pub priority: Option<String>,
    pub repo: Option<String>,
    pub source: Option<String>,
    pub limit: Option<u32>,
    pub offset: Option<i64>,
    pub cursor: Option<Cursor>,
}
pub(super) const DEFAULT_LIST_LIMIT: u32 = 100;
pub(super) const MAX_LIST_LIMIT: u32 = 250;
pub(super) const MAX_RAG_BACKLOG_DOCS: u32 = 500;
pub(super) const MAX_LIST_OFFSET: i64 = 10_000;
pub(super) const MAX_SUMMARY_ITEMS: i64 = 32;
pub(super) const MAX_SUMMARY_P0_ITEMS: i64 = 16;
pub(super) const MAX_SUMMARY_BYTES: usize = 4096;
const SUMMARY_TITLE_CHARS: usize = 100;
const SUMMARY_REPO_CHARS: usize = 48;
const SUMMARY_BRANCH_CHARS: usize = 48;
const SUMMARY_TIMESTAMP_CHARS: usize = 64;
const SUMMARY_REASON_CHARS: usize = 100;
// Two continuation lines, each with up to 20 decimal digits.
const CONTINUATION_BYTES: usize = 64;

const FILTER: &str = "WHERE (?1 IS NULL OR status=?1) AND (?2 IS NULL OR priority=?2)
 AND (?3 IS NULL OR repo=?3) AND (?4=0 OR terminal_receipt_json IS NULL)";
const ACTIVE_COUNTS: &str = "SELECT status, priority, COUNT(*) FROM backlog_items
 WHERE terminal_receipt_json IS NULL GROUP BY status, priority";
// The cursor mirrors idx_backlog_list_order. Never depend on the anchor still existing.
const RANK: &str = "CASE WHEN priority='P0' THEN 0 WHEN status='orphan_no_pr' THEN 1 ELSE 2 END";

pub(super) struct Cursor {
    rank: u8,
    priority: String,
    seq: i64,
}

impl Cursor {
    pub(super) fn parse(raw: &str) -> Result<Self> {
        let mut parts = raw.split('.');
        let rank = match parts.next() {
            Some("0") => 0,
            Some("1") => 1,
            Some("2") => 2,
            _ => return Err(Error::Invalid),
        };
        let priority = parts.next().ok_or(Error::Invalid)?;
        let digits = parts.next().ok_or(Error::Invalid)?;
        let seq = digits.parse::<i64>().map_err(|_| Error::Invalid)?;
        if !valid_priority(priority) || (rank == 0) != (priority == "P0")
            || seq <= 0 || digits != seq.to_string() || parts.next().is_some()
        {
            return Err(Error::Invalid);
        }
        Ok(Self { rank, priority: priority.into(), seq })
    }
}

enum PageRange {
    Offset,
    SamePriority,
    LaterPriority,
    LaterRank,
}

fn page_sql(range: PageRange) -> String {
    // Ordering by a constant CASE expression can force a temporary sort.
    let (predicate, order, offset) = match range {
        PageRange::Offset => (String::new(), format!("{RANK},"), "OFFSET ?7"),
        PageRange::SamePriority => (
            format!("AND {RANK}=?7 AND priority=?8 AND seq>?9"), String::new(), "",
        ),
        PageRange::LaterPriority => (
            format!("AND {RANK}=?7 AND priority>?8"), String::new(), "",
        ),
        PageRange::LaterRank => (format!("AND {RANK}>?7"), format!("{RANK},"), ""),
    };
    format!("{SELECT} {FILTER} AND (?5 IS NULL OR source=?5) {predicate}
             ORDER BY {order}priority,seq LIMIT ?6 {offset}")
}

fn items(db: &Connection, f: &Filter, limit: u32) -> Result<Vec<Item>> {
    let mut rows = Vec::new();
    let mut fetch = |range, keys: &[&dyn rusqlite::ToSql]| -> Result<bool> {
        let remaining = limit - rows.len() as u32;
        let mut values: Vec<&dyn rusqlite::ToSql> =
            vec![&f.status, &f.priority, &f.repo, &false, &f.source, &remaining];
        values.extend_from_slice(keys);
        let mut stmt = db.prepare(&page_sql(range))?;
        for row in stmt.query_map(values.as_slice(), read)? {
            rows.push(row?);
        }
        Ok(rows.len() == limit as usize)
    };
    if let Some(c) = &f.cursor {
        // SQLite cannot reliably seek through a tuple starting with an expression.
        // Read disjoint suffixes in index order, stopping as soon as the page is full.
        if !fetch(PageRange::SamePriority, &[&c.rank, &c.priority, &c.seq])?
            && !fetch(PageRange::LaterPriority, &[&c.rank, &c.priority])?
            && c.rank < 2
        {
            fetch(PageRange::LaterRank, &[&c.rank])?;
        }
    } else {
        let offset = f.offset.unwrap_or_default();
        if !(0..=MAX_LIST_OFFSET).contains(&offset) {
            return Err(Error::Invalid);
        }
        fetch(PageRange::Offset, &[&offset])?;
    }
    Ok(rows)
}

#[derive(Default, Serialize)]
struct Counts {
    total: i64,
    #[serde(skip)]
    urgent_work: i64,
    by_status: BTreeMap<String, i64>,
    by_priority: BTreeMap<String, i64>,
}
fn counts(db: &Connection, f: &Filter, active_only: bool) -> Result<Counts> {
    let active_summary =
        active_only && f.status.is_none() && f.priority.is_none() && f.repo.is_none() && f.source.is_none();
    let mut stmt = if active_summary {
        db.prepare(ACTIVE_COUNTS)?
    } else {
        db.prepare(&format!(
            "SELECT status, priority, COUNT(*) FROM backlog_items {FILTER} AND (?5 IS NULL OR source=?5) GROUP BY status, priority"
        ))?
    };
    let mut rows = if active_summary {
        stmt.query([])?
    } else {
        stmt.query(params![f.status, f.priority, f.repo, active_only, f.source])?
    };
    let mut counts = Counts::default();
    while let Some(row) = rows.next()? {
        let n: i64 = row.get(2)?;
        counts.total += n;
        let status: String = row.get(0)?;
        let priority: String = row.get(1)?;
        if priority == "P0" && status != "proposed" {
            counts.urgent_work += n;
        }
        *counts.by_status.entry(status).or_default() += n;
        *counts.by_priority.entry(priority).or_default() += n;
    }
    Ok(counts)
}
pub(super) fn list(db: &mut Connection, f: Filter) -> Result<Value> {
    let tx = db.transaction()?;
    let counts = counts(&tx, &f, false)?;
    let limit = f.limit.unwrap_or(DEFAULT_LIST_LIMIT).min(MAX_LIST_LIMIT);
    let mut rows = items(&tx, &f, limit + 1)?;
    let next_cursor = if rows.len() > limit as usize {
        rows.pop();
        let last = rows.last().ok_or(Error::Invalid)?;
        Some(tx.query_row::<String, _, _>(
            &format!("SELECT printf('%d.%s.%d',{RANK},priority,seq) FROM backlog_items WHERE seq=?"),
            [last.seq], |r| r.get(0),
        )?)
    } else {
        None
    };
    tx.commit()?;
    Ok(json!({"items":rows,"counts":counts,"next_cursor":next_cursor}))
}
fn compact(s: &str, n: usize) -> String {
    let mut escaped = String::new();
    for c in s.chars().take(n) {
        if c.is_control() || c.is_whitespace() {
            escaped.push(' ');
        } else {
            if "[]()<>*_|\\&!~#`".contains(c) {
                escaped.push('\\');
            }
            escaped.push(c);
        }
    }
    escaped
}

fn append_slice(db: &Connection, out: &mut String, urgent: bool, limit: i64) -> Result<i64> {
    let mut stmt = db.prepare(
        "SELECT priority,id,status,repo,title,branch FROM backlog_items
         WHERE terminal_receipt_json IS NULL AND (priority='P0' AND status!='proposed')=?1
         ORDER BY CASE WHEN status IN ('orphan_no_pr','pr_closed_unmerged','worktree_missing','blocked') THEN 0
                       WHEN status='todo' THEN 2 WHEN status='proposed' THEN 3 ELSE 1 END,priority,seq LIMIT ?2"
    )?;
    let mut rows = stmt.query(params![urgent, limit])?;
    let mut shown = 0;
    while let Some(row) = rows.next()? {
        let line = format!(
            "- {} {} [{}] {} {} {}\n",
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            compact(&row.get::<_, String>(3)?, SUMMARY_REPO_CHARS),
            compact(
                &row.get::<_, Option<String>>(5)?.unwrap_or_default(),
                SUMMARY_BRANCH_CHARS
            ),
            compact(&row.get::<_, String>(4)?, SUMMARY_TITLE_CHARS)
        );
        if out.len() + line.len() + CONTINUATION_BYTES > MAX_SUMMARY_BYTES {
            break;
        }
        out.push_str(&line);
        shown += 1;
    }
    Ok(shown)
}

impl Ledger {
    pub fn summary(&mut self) -> Result<String> {
        let tx = self.0.transaction()?;
        let counts = counts(&tx, &Filter::default(), true)?;
        let sync = tx
            .query_row(
                "SELECT last_reconciled_at,degraded FROM backlog_sync WHERE singleton=1",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        let (at, degraded) =
            sync.unwrap_or_else(|| ("never".into(), Some("no reconciliation yet".into())));
        let at = compact(&at, SUMMARY_TIMESTAMP_CHARS);
        let mut out = format!(
            "## Backlog\nCounts: {}\nlast_reconciled_at: {at}\n",
            json!(counts)
        );
        if let Some(reason) = degraded {
            out.push_str(&format!(
                "**degraded** {}\n",
                compact(&reason, SUMMARY_REASON_CHARS)
            ));
        }
        let urgent = counts.urgent_work;
        let shown = append_slice(&tx, &mut out, true, MAX_SUMMARY_P0_ITEMS)?;
        if urgent > shown {
            out.push_str(&format!("+{} more P0\n", urgent - shown));
        }
        let other = append_slice(&tx, &mut out, false, MAX_SUMMARY_ITEMS - shown)?;
        let remaining = counts.total - urgent - other;
        if remaining > 0 {
            out.push_str(&format!("+{remaining} more\n"));
        }
        tx.commit()?;
        Ok(out)
    }
}
/// Recall-only projection for the indexer. Re-read the ledger for live status.
#[derive(Serialize)]
pub struct Document {
    pub source: &'static str,
    pub id: String,
    pub text: String,
}

/// Rows that still need work. Shared, so every view counts the same queue.
pub(crate) const ACTIVE_ROWS_FILTER: &str = "terminal_receipt_json IS NULL
    AND LOWER(COALESCE(status, 'todo')) NOT IN ('proposed', 'done', 'dropped', 'cancelled', 'completed')";

#[derive(Debug, Clone)]
pub(crate) struct ActiveBacklogRow {
    pub id: String,
    pub title: String,
    pub repo: String,
    pub worktree: Option<String>,
}

impl Ledger {
    pub(crate) fn active_rows_readonly(
        dir: &std::path::Path,
        busy_timeout_ms: u64,
    ) -> Result<Vec<ActiveBacklogRow>> {
        let conn = Self::open_readonly(dir, busy_timeout_ms)?;
        let mut stmt = conn.prepare(&format!(
            "SELECT id, title, repo, worktree FROM backlog_items
             WHERE {ACTIVE_ROWS_FILTER}",
        ))?;
        let rows = stmt.query_map([], |row| {
            Ok(ActiveBacklogRow {
                id: row.get(0)?,
                title: row.get(1)?,
                repo: row.get(2)?,
                worktree: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
pub fn backlog_documents(ledger: &Ledger) -> Result<Vec<Document>> {
    items(&ledger.0, &Filter::default(), MAX_RAG_BACKLOG_DOCS)?
        .into_iter()
        .map(|mut row| {
            // Heartbeats would re-index the document, and recall must not name a holder.
            row.claim = Claim { claim_pr_url: row.claim.claim_pr_url, ..Default::default() };
            let text = serde_json::to_string(&row).map_err(|_| Error::Unavailable)?;
            Ok(Document {
                source: "backlog",
                id: row.id,
                text,
            })
        })
        .collect()
}

#[cfg(test)]
mod plan_tests;
