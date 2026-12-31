//! Review research before it can enter the runnable queue.
use super::*;
use serde_json::{Value, json};

const MAX_KEY_BYTES: usize = 256;
const MAX_TAGS: usize = 32;
const MAX_TAG_BYTES: usize = 64;

pub(super) use fw_contract::work::{
    BacklogDismissal as Dismissal, BacklogPromotion as Promotion, BacklogProposal as Proposal,
};

pub(super) struct Metadata {
    pub key: String,
    pub tags: Option<String>,
    pub routine: Option<bool>,
}

// Intake has its own storage budget, independent of the configured runnable queue.
pub(super) const MAX_PROPOSALS: i64 = 10_000;

pub(super) fn admit_proposal(tx: &Transaction) -> Result<()> {
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM backlog_items WHERE status='proposed'",
        [],
        |row| row.get(0),
    )?;
    if count >= MAX_PROPOSALS {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) fn valid_source(s: &str) -> bool {
    matches!(s, "polymath" | "triage" | "online_research" | "manual")
}

fn normalized(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn duplicate(tx: &Transaction, repo: &str, title: &str, key: &str) -> Result<Option<String>> {
    let keyed = tx.query_row(
        "SELECT id FROM backlog_items WHERE dedupe_key=? AND status!='dropped' ORDER BY seq LIMIT 1",
        [key], |r| r.get(0),
    ).optional()?;
    if keyed.is_some() {
        return Ok(keyed);
    }
    // Include historical entries and custom keys. SQLite lower() only folds ASCII.
    let mut stmt = tx.prepare(
        "SELECT id,title FROM backlog_items WHERE repo=? AND status!='dropped' ORDER BY seq",
    )?;
    let mut rows = stmt.query([repo])?;
    while let Some(row) = rows.next()? {
        if normalized(&row.get::<_, String>(1)?) == title {
            return Ok(Some(row.get(0)?));
        }
    }
    Ok(None)
}

impl Ledger {
    pub(super) fn propose(&mut self, p: Proposal) -> Result<(u16, Value)> {
        if !valid_source(&p.source)
            || p.title.len() > MAX_TITLE_BYTES
            || p.description.as_ref().is_some_and(|d| d.contains('\0'))
            || p.tags.as_ref().is_some_and(|tags| {
                tags.len() > MAX_TAGS
                    || tags.iter().any(|t| {
                        blank(t) || t.len() > MAX_TAG_BYTES || t.chars().any(char::is_control)
                    })
            })
        {
            return Err(Error::Invalid);
        }
        let entry = Entry {
            repo: p.project.unwrap_or_else(|| "orbis".into()),
            title: p.title.trim().into(),
            notes: p.description,
            priority: p.priority,
            source: Some(p.source),
            status: Some("proposed".into()),
            file_scope: p.file_scope,
            ..Default::default()
        };
        let repo = validate_entry(&entry)?;
        file_scope::normalize(&entry.file_scope)?;
        let title = normalized(&entry.title);
        let key = match p.dedupe_key {
            Some(raw) if !blank(&raw) && raw.len() <= MAX_KEY_BYTES => normalized(&raw),
            Some(_) => return Err(Error::Invalid),
            None => format!("title:{}", replication::digest(&repo, &title)),
        };
        if key.len() > MAX_KEY_BYTES || key.chars().any(char::is_control) {
            return Err(Error::Invalid);
        }
        let metadata = Metadata {
            key,
            tags: p
                .tags
                .map(|tags| serde_json::to_string(&tags))
                .transpose()
                .map_err(|_| Error::Invalid)?,
            routine: p.routine,
        };
        self.write(|tx| {
            if let Some(id) = duplicate(tx, &repo, &title, &metadata.key)? {
                let item = snapshot::item(tx, &id)?;
                return Ok((
                    200,
                    json!({"ok":true,"deduped":true,"existing_id":id,
                    "existing_status":item.entry.status,"item":item}),
                ));
            }
            let id = merge_with_intake(
                tx,
                &entry,
                &Utc::now().to_rfc3339(),
                "propose",
                Some(&metadata),
            )?;
            Ok((
                201,
                json!({"ok":true,"deduped":false,"item":snapshot::item(tx,&id)?}),
            ))
        })
    }

    pub(super) fn promote(&mut self, id: &str, change: Promotion) -> Result<snapshot::Item> {
        if change
            .priority
            .as_deref()
            .is_some_and(|p| !valid_priority(p))
        {
            return Err(Error::Invalid);
        }
        self.write(|tx| {
            if status(tx, id)? == "proposed" {
                admit_active(tx)?;
            }
            let now = Utc::now().to_rfc3339();
            if tx.execute(
                "UPDATE backlog_items SET status='todo',priority=coalesce(?1,priority),updated_at=?2
                 WHERE id=?3 AND status='proposed'",
                params![change.priority, now, id],
            )? == 1 {
                event(tx, id, &now, "promote")?;
            } else if status(tx,id)? != "todo" {
                return Err(Error::Conflict);
            }
            snapshot::item(tx, id)
        })
    }

    pub(super) fn dismiss(&mut self, id: &str, change: Dismissal) -> Result<snapshot::Item> {
        if blank(&change.reason) || change.reason.len() > MAX_RECEIPT_NOTE_BYTES {
            return Err(Error::Invalid);
        }
        self.write(|tx| {
            if status(tx,id)? != "proposed" {
                return Err(Error::Conflict);
            }
            let at = Utc::now();
            let receipt = TerminalReceipt {
                kind: "dropped_by_owner".into(), reference: format!("backlog/{id}/dismiss"),
                at, note: change.reason,
            };
            let now = at.to_rfc3339();
            tx.execute(
                "UPDATE backlog_items SET status='dropped',terminal_receipt_json=?,updated_at=? WHERE id=?",
                params![serde_json::to_string(&receipt).map_err(|_| Error::Invalid)?, now, id],
            )?;
            event(tx, id, &now, "dismiss")?;
            snapshot::item(tx,id)
        })
    }
}

fn status(tx: &Transaction, id: &str) -> Result<String> {
    tx.query_row("SELECT status FROM backlog_items WHERE id=?", [id], |r| {
        r.get(0)
    })
    .optional()?
    .ok_or(Error::Missing)
}
