use super::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Serialize)]
pub(super) struct Item {
    id: String,
    #[serde(flatten)]
    entry: Entry,
    created_at: String,
    updated_at: String,
    terminal_receipt_json: Option<TerminalReceipt>,
}
const SELECT: &str = "SELECT id,repo,title,priority,status,owner,source,branch,worktree,pr_number,head_sha,notes,created_at,updated_at,terminal_receipt_json FROM backlog_items";
fn read(r: &rusqlite::Row) -> rusqlite::Result<Item> {
    Ok(Item {
        id: r.get(0)?,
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
}
fn items(db: &Connection, f: Filter, active_only: bool) -> Result<Vec<Item>> {
    let mut stmt = db.prepare(&format!(
        "{SELECT} WHERE (?1 IS NULL OR status=?1) AND (?2 IS NULL OR priority=?2)
 AND (?3 IS NULL OR repo=?3) AND (?4=0 OR terminal_receipt_json IS NULL)
 ORDER BY CASE WHEN priority='P0' THEN 0 WHEN status='orphan_no_pr' THEN 1 ELSE 2 END,priority,seq"
    ))?;
    Ok(stmt
        .query_map(params![f.status, f.priority, f.repo, active_only], read)?
        .collect::<rusqlite::Result<_>>()?)
}
fn counts(items: &[Item]) -> Value {
    let mut status = BTreeMap::new();
    let mut priority = BTreeMap::new();
    for i in items {
        *status
            .entry(i.entry.status.as_deref().unwrap())
            .or_insert(0usize) += 1;
        *priority
            .entry(i.entry.priority.as_deref().unwrap())
            .or_insert(0usize) += 1;
    }
    json!({"total":items.len(),"by_status":status,"by_priority":priority})
}
pub(super) fn list(db: &Connection, f: Filter) -> Result<Value> {
    let rows = items(db, f, false)?;
    Ok(json!({"items":rows,"counts":counts(&rows)}))
}
fn compact(s: &str, n: usize) -> String {
    s.chars()
        .take(n)
        .map(|c| {
            if c.is_control() || c.is_whitespace() {
                ' '
            } else {
                c
            }
        })
        .collect()
}
impl Ledger {
    /// The byte budget limits optional rows. Every active P0 gets a complete line even
    /// when their combined size alone exceeds the target.
    pub fn summary(&mut self) -> Result<String> {
        let tx = self.0.transaction()?;
        let rows = items(&tx, Filter::default(), true)?;
        let sync = tx
            .query_row(
                "SELECT last_reconciled_at,degraded FROM backlog_sync",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?;
        tx.commit()?;
        let (at, degraded) =
            sync.unwrap_or_else(|| ("never".into(), Some("no reconciliation yet".into())));
        let mut out = format!(
            "## Backlog\nCounts: {}\nlast_reconciled_at: {at}\n",
            counts(&rows)
        );
        if let Some(reason) = degraded {
            out.push_str(&format!("**degraded** {}\n", compact(&reason, 100)));
        }
        for (index, item) in rows.iter().enumerate() {
            let e = &item.entry;
            let priority = e.priority.as_deref().unwrap();
            let line = format!(
                "- {priority} {} [{}] {} {}\n",
                item.id,
                e.status.as_deref().unwrap(),
                compact(&e.repo, 48),
                compact(&e.title, 100)
            );
            if priority != "P0" && out.len() + line.len() + 32 > 4096 {
                out.push_str(&format!("+{} more\n", rows.len() - index));
                break;
            }
            out.push_str(&line);
        }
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
pub fn backlog_documents(ledger: &Ledger) -> Result<Vec<Document>> {
    items(&ledger.0, Filter::default(), false)?
        .into_iter()
        .map(|row| {
            let text = serde_json::to_string(&row).map_err(|_| Error::Unavailable)?;
            Ok(Document {
                source: "backlog",
                id: row.id,
                text,
            })
        })
        .collect()
}
