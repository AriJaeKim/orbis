//! Import actionable entries only. External BL numbers and SQLite sequences are
//! independent namespaces. Never infer completion or override a local hold.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;

const FILE: &str = "backlog-queue.json";

#[derive(Default)]
pub(crate) struct QueueSync {
    pub root: Option<PathBuf>,
    last: Option<blake3::Hash>,
}

impl QueueSync {
    pub fn refresh(&mut self, dir: &Path, repos: &crate::worktrees::RefillRepos) -> Result<()> {
        let Some(root) = &self.root else {
            return Ok(());
        };
        let limits = fw_core::json::Limits::default();
        let path = root.join(FILE);
        let bytes = match crate::storage::read(&path, limits.max_bytes) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !crate::storage::regular_exists_no_follow(&dir.join("backlog.sqlite3"))
                    .map_err(|_| Error::Unavailable)?
                {
                    return Ok(());
                }
                Vec::new()
            }
            Err(_) => return Err(Error::Unavailable),
        };
        let digest = blake3::hash(&bytes);
        if self.last == Some(digest) {
            return Ok(());
        }
        let mut ledger = Ledger::open(dir)?;
        let entries = if bytes.is_empty()
            && !crate::storage::regular_exists_no_follow(&path).map_err(|_| Error::Unavailable)?
        {
            if !ledger.0.prepare("SELECT 1 FROM queue_links")?.exists([])? {
                self.last = Some(digest);
                return Ok(());
            }
            BTreeMap::new()
        } else {
            parse(
                repos,
                fw_core::json::parse_strict(&bytes, limits).map_err(|_| Error::Invalid)?,
            )?
        };
        // Partial writes also invalidate the previous snapshot if it returns.
        self.last = ledger.write(|tx| apply(tx, entries))?.then_some(digest);
        Ok(())
    }
}

fn parse(repos: &crate::worktrees::RefillRepos, doc: Value) -> Result<BTreeMap<String, Entry>> {
    let items = doc["items"].as_array().ok_or(Error::Invalid)?;
    if doc["schema_version"] != 1 {
        return Err(Error::Invalid);
    }
    let mut seen = std::collections::HashSet::new();
    let mut todos = BTreeMap::new();
    for row in items {
        let id = row["id"].as_str().ok_or(Error::Invalid)?;
        if !id.strip_prefix("BL-").is_some_and(|s| {
            !s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit())
        }) || !seen.insert(id)
        {
            return Err(Error::Invalid);
        }
        if row["status"] != "todo" || !row["terminal_receipt"].is_null() {
            continue;
        }
        let mut fields = serde_json::Map::new();
        for name in [
            "repo", "title", "priority", "owner", "branch", "source", "notes", "head_sha",
        ] {
            fields.insert(name.into(), row[name].clone());
        }
        fields.insert(
            "pr_number".into(),
            row.get("pr_number").unwrap_or(&row["pr"]).clone(),
        );
        // The collector's "worktree" is often just a display name.
        let path = row["worktree_path"]
            .as_str()
            .filter(|p| !p.trim().is_empty())
            .or_else(|| row["worktree"].as_str().filter(|p| !p.trim().is_empty()));
        if let Some(p) = path {
            if !Path::new(p).is_absolute() {
                continue;
            }
            fields.insert("worktree".into(), Value::String(p.into()));
        }
        let entry: Entry =
            serde_json::from_value(Value::Object(fields)).map_err(|_| Error::Invalid)?;
        let repo = validate_entry(&entry)?;
        if entry
            .worktree
            .as_deref()
            .is_some_and(|p| !repos.owns(&repo, Path::new(p)))
        {
            continue;
        }
        todos.insert(id.into(), entry);
    }
    Ok(todos)
}

fn apply(tx: &Transaction, mut todos: BTreeMap<String, Entry>) -> Result<bool> {
    let now = Utc::now().to_rfc3339();
    let mut links = tx.prepare(
        "SELECT queue_id,item_id,fingerprint,paused_at,status,updated_at,repo
        FROM queue_links JOIN backlog_items ON item_id=id",
    )?;
    let mut rows = links.query([])?;
    let mut degraded = None;
    let mut pending = false;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let id: String = row.get(1)?;
        let entry = todos.remove(&key);
        let status: String = row.get(4)?;
        let paused: Option<String> = row.get(3)?;
        let revision: String = row.get(5)?;
        if status != "todo" && !(status == "blocked" && paused.as_ref() == Some(&revision)) {
            // A failed worker can return to todo after this pass. Revisit a
            // changed or withdrawn observation before it becomes retryable.
            if status == "in_progress" {
                let previous: String = row.get(2)?;
                pending |= entry.as_ref().map(fingerprint).transpose()?.as_ref() != Some(&previous);
            }
            continue;
        }
        let Some(entry) = entry else {
            if status == "todo" {
                tx.execute(
                    "UPDATE backlog_items SET status='blocked',updated_at=? WHERE id=?",
                    params![now, id],
                )?;
                tx.execute(
                    "UPDATE queue_links SET paused_at=? WHERE item_id=?",
                    params![now, id],
                )?;
                event(tx, &id, &now, "queue_paused")?;
            }
            continue;
        };
        let digest = fingerprint(&entry)?;
        if paused.is_none() && digest == row.get::<_, String>(2)? {
            continue;
        }
        if normalize_repo(&entry.repo)? != row.get::<_, String>(6)? {
            return Err(Error::Conflict);
        }
        tx.execute(
            "UPDATE backlog_items SET title=?,priority=coalesce(?,'P2'),owner=?,source=?,notes=?,
            branch=?,worktree=?,pr_number=?,head_sha=?,status='todo',updated_at=? WHERE id=?",
            params![
                entry.title,
                entry.priority,
                entry.owner,
                entry.source,
                entry.notes,
                entry.branch,
                entry.worktree,
                entry.pr_number,
                entry.head_sha,
                now,
                id
            ],
        )?;
        tx.execute(
            "UPDATE queue_links SET fingerprint=?,paused_at=NULL WHERE item_id=?",
            params![digest, id],
        )?;
        event(tx, &id, &now, "queue_updated")?;
    }
    for (key, entry) in todos {
        // Never adopt an existing local row by a coincidental branch/PR match.
        let id = match merge(tx, &entry, &now, "queue_added") {
            Ok(id) => id,
            Err(Error::Conflict) => {
                degraded = Some("queue_conflict_or_capacity");
                continue;
            }
            Err(e) => return Err(e),
        };
        tx.execute(
            "INSERT INTO queue_links(queue_id,item_id,fingerprint) VALUES(?,?,?)",
            params![key, id, fingerprint(&entry)?],
        )?;
    }
    record_sync(tx, &now, degraded)?;
    Ok(degraded.is_none() && !pending)
}

fn fingerprint(entry: &Entry) -> Result<String> {
    Ok(
        blake3::hash(&serde_json::to_vec(entry).map_err(|_| Error::Invalid)?)
            .to_hex()
            .to_string(),
    )
}
