//! Import actionable entries only. External BL numbers and SQLite sequences are
//! independent namespaces. Never infer completion or override a local hold.
use super::*;
use serde_json::Value;
use std::collections::BTreeMap;

const FILE: &str = "backlog-queue.json";

impl Ledger {
    // Queue traversal already has a reader on an initialized database. Never
    // run migrations, create a missing backlog or wait for a competing writer.
    pub(crate) fn open_refill_cache(dir: &Path) -> Result<Self> {
        use rusqlite::OpenFlags;
        let db = Connection::open_with_flags(
            validate_ledger_dir(dir)?,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::ZERO)?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON;")?;
        Ok(Self(db, None))
    }

    // Derived data only. A missing table, lock contention, or bad payload is a
    // cache miss. The claim still uses fresh policy and classification.
    pub(crate) fn refill_classification(&self, key: &[u8; 32]) -> Option<Vec<u8>> {
        let (bytes, digest) = self.0.query_row(
            "SELECT result,digest FROM refill_classifications
             WHERE fingerprint=? AND length(result)<=65536 AND length(digest)=32",
            [key], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, [u8; 32]>(1)?)),
        ).ok()?;
        (blake3::keyed_hash(key, &bytes).as_bytes() == &digest).then_some(bytes)
    }

    pub(crate) fn cache_refill_classification(&mut self, key: &[u8; 32], result: &[u8]) -> Result<()> {
        if result.len() > 65536 { return Ok(()); }
        self.write(|tx| {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS refill_classifications(
                fingerprint BLOB PRIMARY KEY, result BLOB NOT NULL, digest BLOB NOT NULL) STRICT")?;
            let digest = blake3::keyed_hash(key, result);
            tx.execute("INSERT OR REPLACE INTO refill_classifications VALUES (?,?,?)",
                (key, result, digest.as_bytes()))?;
            tx.execute("DELETE FROM refill_classifications WHERE rowid <=
                (SELECT rowid FROM refill_classifications ORDER BY rowid DESC LIMIT 1 OFFSET 4096)", [])?;
            Ok(())
        })
    }

    pub(crate) fn project_metadata(
        &self,
        repo: &str,
        mut visit: impl FnMut(&str, u8),
    ) -> Result<()> {
        let mut stmt = self.0.prepare(schema::REPLICA_METADATA)?;
        let mut rows = stmt.query([normalize_repo(repo)?])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let priority: String = row.get(1)?;
            let [b'P', digit @ b'0'..=b'3'] = priority.as_bytes() else {
                return Err(Error::Invalid);
            };
            visit(&id, digit - b'0');
        }
        Ok(())
    }
}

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
        let reserved = replication::reserved_key(
            tx, &normalize_repo(&entry.repo)?, entry.branch.as_deref(), entry.pr_number)?;
        if reserved.is_some() {
            degraded = Some("queue_conflict_or_capacity");
            continue;
        }
        match tx.execute(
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
        ) {
            Ok(_) => {}
            Err(err) => match Error::from(err) {
                Error::Conflict => {
                    eprintln!(
                        "fw-daemon: backlog queue sync skipped conflicting update for {key} ({id})"
                    );
                    let last_event: Option<String> = tx
                        .query_row(
                            "SELECT event_kind FROM backlog_events WHERE item_id=? ORDER BY event_id DESC LIMIT 1",
                            params![id],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if last_event.as_deref() != Some("queue_update_conflict") {
                        event(tx, &id, &now, "queue_update_conflict")?;
                    }
                    degraded = Some("queue_conflict_or_capacity");
                    continue;
                }
                other => return Err(other),
            },
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use serde_json::json;

    #[test]
    fn refill_cache_reopens_and_ignores_damaged_or_oversized_rows() {
        let dir = TempDir::new("refill-cache");
        let key = [7; 32];
        Ledger::open(dir.path()).unwrap().cache_refill_classification(&key, b"same").unwrap();
        let mut db = Ledger::open(dir.path()).unwrap();
        assert_eq!(db.refill_classification(&key).unwrap(), b"same");
        db.0.execute("UPDATE refill_classifications SET result=?", [b"edit"]).unwrap();
        assert!(db.refill_classification(&key).is_none());
        db.cache_refill_classification(&key, &vec![0; 65537]).unwrap();
        assert!(db.refill_classification(&key).is_none());
    }

    #[test]
    fn peer_reconcile_excludes_live_claims_and_other_repos() {
        let dir = TempDir::new("fw-replica-queue");
        let mut db = Ledger::open(dir.path()).unwrap();
        for repo in ["fw", "private"] {
            db.upsert(&Entry {
                repo: repo.into(),
                title: "test".into(),
                branch: Some("branch".into()),
                priority: Some("P2".into()),
                ..Default::default()
            })
            .unwrap();
        }
        db.0.execute(
            "UPDATE backlog_items SET claim_owner_host='host',claim_worker_id='worker',
             claim_lease_id='secret',claim_expires_at=42,claim_fence_epoch=3 WHERE repo='fw'",
            [],
        )
        .unwrap();
        let mut rows = Vec::new();
        db.project_metadata("fw", |id, p| rows.push((id.to_owned(), p)))
            .unwrap();
        assert_eq!(rows, [("BL-0001".to_owned(), 2)]);
    }

    fn write_queue(root: &Path, items: serde_json::Value) {
        std::fs::write(
            root.join(FILE),
            json!({ "schema_version": 1, "items": items }).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn linked_update_uniqueness_conflict_skips_item_without_rolling_back_healthy_items() {
        let dir = TempDir::new("queue-update-conflict");
        let repos = crate::worktrees::RefillRepos::default();
        let mut sync = QueueSync {
            root: Some(dir.path().to_path_buf()),
            last: None,
        };

        write_queue(
            dir.path(),
            json!([
                {
                    "id": "BL-0001",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "First item",
                    "branch": "feat/first",
                    "pr_number": 10
                },
                {
                    "id": "BL-0002",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Second item",
                    "branch": "feat/second",
                    "pr_number": 20
                },
                {
                    "id": "BL-0003",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Healthy item",
                    "branch": "feat/healthy"
                }
            ]),
        );
        sync.refresh(dir.path(), &repos).unwrap();

        // Update BL-0001 to collide with BL-0002's occupied branch and PR while
        // updating BL-0003 and adding BL-0004 in the same sync pass.
        write_queue(
            dir.path(),
            json!([
                {
                    "id": "BL-0001",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Conflicting update",
                    "branch": "feat/second",
                    "pr_number": 20
                },
                {
                    "id": "BL-0002",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Second item",
                    "branch": "feat/second",
                    "pr_number": 20
                },
                {
                    "id": "BL-0003",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Healthy item updated",
                    "branch": "feat/healthy"
                },
                {
                    "id": "BL-0004",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "New healthy item",
                    "branch": "feat/new"
                }
            ]),
        );
        sync.refresh(dir.path(), &repos).unwrap();
        // Repeat refresh while conflict persists; must still succeed and not spam conflict events.
        sync.refresh(dir.path(), &repos).unwrap();

        let db = Ledger::open(dir.path()).unwrap();
        let (first_title, first_branch, first_pr): (String, Option<String>, Option<i64>) = db
            .0
            .query_row(
                "SELECT b.title, b.branch, b.pr_number FROM queue_links q
                 JOIN backlog_items b ON q.item_id=b.id WHERE q.queue_id='BL-0001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(first_title, "First item");
        assert_eq!(first_branch.as_deref(), Some("feat/first"));
        assert_eq!(first_pr, Some(10));

        let healthy_title: String = db
            .0
            .query_row(
                "SELECT b.title FROM queue_links q JOIN backlog_items b ON q.item_id=b.id
                 WHERE q.queue_id='BL-0003'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(healthy_title, "Healthy item updated");

        let new_count: i64 = db
            .0
            .query_row(
                "SELECT count(*) FROM queue_links WHERE queue_id='BL-0004'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(new_count, 1);

        let degraded: Option<String> = db
            .0
            .query_row(
                "SELECT degraded FROM backlog_sync WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(degraded.as_deref(), Some("queue_conflict_or_capacity"));

        let conflict_events: i64 = db
            .0
            .query_row(
                "SELECT count(*) FROM backlog_events WHERE event_kind='queue_update_conflict'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(conflict_events, 1);

        // Once the conflict is resolved, a subsequent sync applies BL-0001 and clears degraded.
        write_queue(
            dir.path(),
            json!([
                {
                    "id": "BL-0001",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Resolved update",
                    "branch": "feat/first-v2",
                    "pr_number": 11
                },
                {
                    "id": "BL-0002",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Second item",
                    "branch": "feat/second",
                    "pr_number": 20
                },
                {
                    "id": "BL-0003",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "Healthy item updated",
                    "branch": "feat/healthy"
                },
                {
                    "id": "BL-0004",
                    "status": "todo",
                    "repo": "AriJaeKim/orbis",
                    "title": "New healthy item",
                    "branch": "feat/new"
                }
            ]),
        );
        sync.refresh(dir.path(), &repos).unwrap();
        let resolved_branch: Option<String> = db
            .0
            .query_row(
                "SELECT b.branch FROM queue_links q JOIN backlog_items b ON q.item_id=b.id
                 WHERE q.queue_id='BL-0001'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(resolved_branch.as_deref(), Some("feat/first-v2"));
        let cleared_degraded: Option<String> = db
            .0
            .query_row(
                "SELECT degraded FROM backlog_sync WHERE singleton=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cleared_degraded, None);
    }
}
