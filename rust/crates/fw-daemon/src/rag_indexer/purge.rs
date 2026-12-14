//! Remove only file-backed inventory. A bare project label with no path mapping
//! is not proof that a document disappeared.
use super::*;
use crate::{dynamic_rag::RagPolicyConfig, rag_collections, rag_rebuild};
use rusqlite::{Error, Result};
use std::path::Component;

pub(super) fn withdrawals(policy: &RagPolicyConfig) -> impl Fn(&Path) -> bool {
    let key = |s: &String| personal_rag::path_key(Path::new(s));
    let removed: Vec<_> = policy.withdrawn_roots.iter().map(key).collect();
    let selected: Vec<_> = policy.pc_roots.iter().map(key).collect();
    move |path| {
        if removed.is_empty() {
            return false;
        }
        let path = personal_rag::path_key(path);
        // A narrower selection overrides a withdrawn parent. Keep its ancestors
        // traversable, but do not re-admit a removed child via a broader root.
        removed.iter().any(|root| {
            path.starts_with(root)
                && !selected.iter().any(|live| {
                    live.len() > root.len() && (path.starts_with(live) || live.starts_with(&path))
                })
        })
    }
}

pub(super) fn unregistered(tx: &Transaction<'_>, edges: bool) -> Result<(usize, BTreeSet<String>)> {
    let files = tx
        .prepare(
            "SELECT repo,file FROM files WHERE repo NOT IN (SELECT name FROM repos) LIMIT 100001",
        )?
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>>>()?;
    if files.len() > MAX_ENTRIES {
        return Err(Error::InvalidQuery);
    }
    let mut removed = BTreeSet::new();
    for (repo, file) in &files {
        remove(tx, repo, file, edges)?;
        removed.insert(repo.clone());
    }
    Ok((files.len(), removed))
}

fn has_column(tx: &Transaction<'_>, table: &str, col: &str) -> Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info(?) WHERE name=?)",
        [table, col],
        |r| r.get(0),
    )
}

// Capture the source as well as the digest. A global embedding can be shared
// by several projects, whereas a project shard belongs to that project alone.
pub(super) fn capture(tx: &Transaction<'_>, table: &str, source: &str) -> Result<bool> {
    if !has_column(tx, table, "embed_digest")? {
        return Ok(false);
    }
    tx.execute_batch(&format!(
        "CREATE TEMP TABLE previous_embeddings AS
         SELECT {source} AS project, embed_digest AS digest FROM {table}
         WHERE embed_digest <> '';"
    ))?;
    Ok(true)
}

pub(super) fn prune_vectors(
    tx: &Transaction<'_>,
    path: &Path,
    deadline: Instant,
    symbols: bool,
) -> Result<()> {
    let (table, source, domain) = if symbols {
        ("symbols", "repo", "symbols")
    } else {
        ("chunks", "root", "docs")
    };
    // Stream the difference through SQLite instead of collecting every digest
    // in daemon memory. Only the last reference releases a shared vector.
    tx.execute_batch(&format!(
        "CREATE TEMP TABLE detached AS
         SELECT project,digest FROM temp.previous_embeddings
         EXCEPT SELECT {source},embed_digest FROM {table} WHERE embed_digest <> '';
         CREATE INDEX temp.detached_project ON detached(project);
         CREATE TEMP TABLE unused AS
         SELECT digest FROM temp.detached
         EXCEPT SELECT embed_digest FROM {table} WHERE embed_digest <> '';"
    ))?;
    // Shards commit first. If a shard fails, the source transaction rolls back
    // and the next sync still has the digest evidence needed to retry.
    let vectors = path.with_file_name("vectors");
    rag_collections::prune_shards(&vectors, domain, |shard, project| {
        prune_shard(tx, shard, project, deadline)
    })
    .map_err(|_| Error::InvalidQuery)
}

fn prune_shard(
    tx: &Transaction<'_>,
    shard: &Path,
    project: Option<&str>,
    deadline: Instant,
) -> std::result::Result<(), &'static str> {
    let mut query = tx
        .prepare(
            "SELECT digest FROM temp.unused WHERE ?1 IS NULL
         UNION ALL SELECT digest FROM temp.detached WHERE project=?1",
        )
        .map_err(|_| "digest_query_failed")?;
    let mut rows = query
        .query_map([project], |r| r.get::<_, String>(0))
        .map_err(|_| "digest_query_failed")?
        .peekable();
    if rows.peek().is_none() {
        return Ok(());
    }
    // Legacy caches use opaque scopes and belong to their producer.
    let managed: bool = crate::rag_sqlite::open_readonly_sqlite(shard, deadline)
        .ok_or("unsafe_vector_index")?
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
             WHERE name='collection_info' AND type IN ('table','view'))",
            [],
            |r| r.get(0),
        )
        .map_err(|_| "invalid_vector_index")?;
    if !managed {
        return Ok(());
    }
    rag_rebuild::write_index(shard, deadline, "sync_timeout", false, |db| {
        db.execute_batch("CREATE TEMP TABLE forgotten(digest TEXT PRIMARY KEY)")?;
        let mut insert = db.prepare("INSERT INTO temp.forgotten VALUES(?)")?;
        for digest in rows {
            insert.execute([digest?])?;
        }
        db.execute(
            "DELETE FROM vectors WHERE digest IN (SELECT digest FROM temp.forgotten)",
            [],
        )?;
        Ok(())
    })
}

pub(super) fn documents(
    path: &Path,
    repos: &[(String, String)],
    removed: &BTreeSet<String>,
    deadline: Instant,
    allowed: impl Fn(&Path) -> bool,
) -> std::result::Result<usize, &'static str> {
    if !storage::regular_exists_no_follow(path).map_err(|_| "unsafe_doc_index")? {
        return Ok(0);
    }
    rag_rebuild::write_index(path, deadline, "sync_timeout", false, |tx| {
        let registry = tx.table_exists(None, "roots")?;
        let mut roots: HashMap<_, _> = if registry {
            HashMap::new()
        } else {
            repos.iter().cloned().collect()
        };
        if registry {
            let sql = if has_column(tx, "roots", "path")? {
                "SELECT name,path FROM roots LIMIT 65"
            } else {
                "SELECT name,root FROM roots LIMIT 65"
            };
            let mut stmt = tx.prepare(sql)?;
            for (n, row) in stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
                .enumerate()
            {
                let (name, root) = row?;
                if !personal_rag::valid_path(&root) || n >= file_policy::MAX_REPOS {
                    return Err(Error::InvalidQuery);
                }
                if roots.insert(name, root).is_some() {
                    return Err(Error::InvalidQuery);
                }
            }
        }
        let files = tx.table_exists(None, "files")?;
        let inventory = if files {
            "SELECT root,file FROM files UNION SELECT root,file FROM chunks LIMIT 100001"
        } else {
            "SELECT DISTINCT root,file FROM chunks LIMIT 100001"
        };
        tx.execute_batch(
            "CREATE TEMP TABLE withdrawn(root TEXT,file TEXT,PRIMARY KEY(root,file))",
        )?;
        let mut insert = tx.prepare("INSERT INTO temp.withdrawn VALUES(?,?)")?;
        let mut stmt = tx.prepare(inventory)?;
        let mut count = 0;
        for (n, row) in stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .enumerate()
        {
            if n >= MAX_ENTRIES || Instant::now() >= deadline {
                return Err(Error::InvalidQuery);
            }
            let (source, file) = row?;
            if !roots.contains_key(&source)
                && (removed.contains(&source) || (registry && !personal_rag::valid_path(&source)))
            {
                count += insert.execute([source, file])?;
                continue;
            }
            let target = if personal_rag::valid_path(&file) {
                PathBuf::from(&file)
            } else {
                let root = roots.get(&source).unwrap_or(&source);
                if !personal_rag::valid_path(root) {
                    continue;
                }
                if !Path::new(&file)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err(Error::InvalidQuery);
                }
                Path::new(root).join(&file)
            };
            if !allowed(&target)
                || storage::verify_parent_no_reparse(&target).is_err()
                || !storage::regular_exists_no_follow(&target).map_err(io_error)?
            {
                count += insert.execute([source, file])?;
            }
        }
        if count == 0 {
            return Ok(0);
        }
        let vectors = capture(tx, "chunks", "root")?;
        if tx.table_exists(None, "chunks_fts")? {
            let supported: bool = tx.query_row(
                "SELECT sql FROM sqlite_schema WHERE name='chunks_fts'",
                [],
                |r| {
                    let mut schema = r.get::<_, String>(0)?;
                    schema.retain(|c| !c.is_ascii_whitespace());
                    Ok(schema.eq_ignore_ascii_case(
                        "CREATEVIRTUALTABLEchunks_ftsUSINGfts5(heading,body,path)",
                    ))
                },
            )?;
            if !supported {
                return Err(Error::InvalidQuery);
            }
            tx.execute(
                "DELETE FROM chunks_fts WHERE rowid IN (
                SELECT id FROM chunks JOIN temp.withdrawn USING(root,file))",
                [],
            )?;
        }
        tx.execute(
            "DELETE FROM chunks WHERE (root,file) IN (SELECT root,file FROM temp.withdrawn)",
            [],
        )?;
        if files {
            tx.execute(
                "DELETE FROM files WHERE (root,file) IN (SELECT root,file FROM temp.withdrawn)",
                [],
            )?;
        }
        if vectors {
            prune_vectors(tx, path, deadline, false)?;
        }
        Ok(count)
    })
}
