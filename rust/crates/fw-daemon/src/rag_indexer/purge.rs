//! Remove only file-backed inventory. A bare project label with no path mapping
//! is not proof that a document disappeared.
use super::*;
use crate::rag_rebuild::IndexKind;
use crate::{rag_collections, rag_rebuild, rag_sqlite};
use rusqlite::{Error, Result};
use std::path::Component;

pub(super) struct Policy<'a> {
    store: &'a RagPolicyStore,
    config: crate::dynamic_rag::RagPolicyConfig,
    visibility: fw_core::file_policy::FilePolicy,
    excluded: Vec<Vec<String>>,
    withdrawn: personal_rag::Withdrawals,
}

impl<'a> Policy<'a> {
    pub(super) fn load(store: &'a RagPolicyStore) -> std::result::Result<Self, &'static str> {
        let config = store.load().map_err(|_| "policy_unavailable")?;
        let excluded = personal_rag::exclusion_keys(&config.excluded_paths)
            .map_err(|_| "policy_unavailable")?;
        let withdrawn =
            personal_rag::Withdrawals::new(&config).map_err(|_| "policy_unavailable")?;
        let visibility =
            file_policy::load(Some(store.state_dir())).map_err(|_| "file_policy_blocked")?;
        Ok(Self {
            store,
            config,
            visibility,
            excluded,
            withdrawn,
        })
    }

    pub(super) fn allows(&self, path: &Path, root: &Path) -> Result<bool> {
        Ok(
            file_policy::index_visible(path, &self.visibility, &self.excluded).map_err(io_error)?
                && !self
                    .withdrawn
                    .contains(path, Some(root))
                    .map_err(io_error)?,
        )
    }

    pub(super) fn revalidate(&self) -> Result<()> {
        let current = self.store.load().map_err(|_| Error::InvalidQuery)?;
        let rules = file_policy::load(Some(self.store.state_dir())).map_err(io_error)?;
        if current != self.config || json!(rules) != json!(self.visibility) {
            return Err(Error::InvalidQuery);
        }
        Ok(())
    }

    pub(super) fn digest(&self) -> String {
        let mut h = blake3::Hasher::new();
        if let Ok(bytes) = serde_json::to_vec(&self.config) {
            h.update(&(bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
        if let Ok(bytes) = serde_json::to_vec(&self.visibility) {
            h.update(&(bytes.len() as u64).to_le_bytes());
            h.update(&bytes);
        }
        h.finalize().to_hex().to_string()
    }
}

const DELETE_BATCH_SIZE: usize = 200;

pub(super) fn remove(tx: &Transaction<'_>, repo: &str, file: &str, edges: bool) -> rusqlite::Result<()> {
    // Queue only changed files. prune_vectors rechecks shared and restored digests.
    tx.prepare_cached("INSERT OR IGNORE INTO rag_pending_vector_purge(project,digest)
        SELECT repo,embed_digest FROM symbols WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=? AND embed_digest<>''")?
        .execute(params![repo, file])?;
    // An older index may lose its last Markdown file before its first native doc sync.
    if language(Path::new(file)) == Some("markdown") && tx.table_exists(None, "fw_doc_files")? {
        super::documents::remove(tx, repo, file)?;
    }
    for sql in [
        "DELETE FROM symbols_fts WHERE rowid IN (SELECT id FROM symbols WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=?)",
        "DELETE FROM symbols WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=?",
        "DELETE FROM files WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=?",
    ] {
        tx.prepare_cached(sql)?.execute([repo, file])?;
    }
    if edges {
        tx.prepare_cached("DELETE FROM edges WHERE repo COLLATE BINARY=? AND caller_file COLLATE BINARY=?")?
            .execute([repo, file])?;
    }
    Ok(())
}

/// Remove multiple `(repo, file)` entries and their native doc projections in
/// bounded SQLite batches so multi-file sweeps avoid per-file delete storms.
pub(super) fn remove_many(
    tx: &Transaction<'_>,
    pairs: &[(&str, &str)],
    edges: bool,
) -> rusqlite::Result<()> {
    if pairs.is_empty() {
        return Ok(());
    }
    if pairs.len() == 1 {
        return remove(tx, pairs[0].0, pairs[0].1, edges);
    }
    let md_pairs: Vec<(&str, &str)> = pairs
        .iter()
        .copied()
        .filter(|(_, file)| language(Path::new(file)) == Some("markdown"))
        .collect();
    if !md_pairs.is_empty() && tx.table_exists(None, "fw_doc_files")? {
        super::documents::remove_many(tx, &md_pairs)?;
    }
    for chunk in pairs.chunks(DELETE_BATCH_SIZE) {
        let values = std::iter::repeat_n("(?,?)", chunk.len())
            .collect::<Vec<_>>()
            .join(",");
        let args = || rusqlite::params_from_iter(chunk.iter().flat_map(|(r, f)| [*r, *f]));
        tx.execute(
            &format!(
                "WITH wanted(repo,file) AS (VALUES {values})
                 INSERT OR IGNORE INTO rag_pending_vector_purge(project,digest)
                 SELECT s.repo,s.embed_digest FROM symbols s
                 JOIN wanted w ON s.repo COLLATE BINARY=w.repo AND s.file COLLATE BINARY=w.file
                 WHERE s.embed_digest<>''"
            ),
            args(),
        )?;
        tx.execute(
            &format!(
                "WITH wanted(repo,file) AS (VALUES {values})
                 DELETE FROM symbols_fts WHERE rowid IN (
                     SELECT s.id FROM symbols s
                     JOIN wanted w ON s.repo COLLATE BINARY=w.repo AND s.file COLLATE BINARY=w.file)"
            ),
            args(),
        )?;
        tx.execute(
            &format!(
                "WITH wanted(repo,file) AS (VALUES {values})
                 DELETE FROM symbols WHERE rowid IN (
                     SELECT s.rowid FROM symbols s
                     JOIN wanted w ON s.repo COLLATE BINARY=w.repo AND s.file COLLATE BINARY=w.file)"
            ),
            args(),
        )?;
        tx.execute(
            &format!(
                "WITH wanted(repo,file) AS (VALUES {values})
                 DELETE FROM files WHERE rowid IN (
                     SELECT f.rowid FROM files f
                     JOIN wanted w ON f.repo COLLATE BINARY=w.repo AND f.file COLLATE BINARY=w.file)"
            ),
            args(),
        )?;
        if edges {
            tx.execute(
                &format!(
                    "WITH wanted(repo,file) AS (VALUES {values})
                     DELETE FROM edges WHERE rowid IN (
                         SELECT e.rowid FROM edges e
                         JOIN wanted w ON e.repo COLLATE BINARY=w.repo AND e.caller_file COLLATE BINARY=w.file)"
                ),
                args(),
            )?;
        }
    }
    Ok(())
}

pub(super) fn unregistered(tx: &Transaction<'_>, edges: bool) -> Result<(usize, BTreeSet<String>)> {
    let files = tx
        .prepare(
            "SELECT repo,file FROM files WHERE repo COLLATE BINARY NOT IN (SELECT name FROM repos) LIMIT ?",
        )?
        .query_map([(MAX_ENTRIES + 1) as i64], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
        .collect::<Result<Vec<_>>>()?;
    if files.len() > MAX_ENTRIES {
        return Err(Error::InvalidQuery);
    }
    if files.is_empty() && !tx.table_exists(None, "rag_pending_doc_purge")? {
        return Ok((0, BTreeSet::new()));
    }
    // When docs has no registry of its own, the removed file inventory is the
    // only evidence linking its labels to a former repo. Preserve it for retry.
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS rag_pending_doc_purge(repo TEXT PRIMARY KEY);
         DELETE FROM rag_pending_doc_purge WHERE repo IN (SELECT name FROM repos);",
    )?;
    let mut remember = tx.prepare("INSERT OR IGNORE INTO rag_pending_doc_purge VALUES(?)")?;
    for (repo, _) in &files {
        remember.execute([repo])?;
    }
    let pairs: Vec<(&str, &str)> = files
        .iter()
        .map(|(repo, file)| (repo.as_str(), file.as_str()))
        .collect();
    remove_many(tx, &pairs, edges)?;
    let removed = tx
        .prepare("SELECT repo FROM rag_pending_doc_purge LIMIT ?")?
        .query_map([(MAX_ENTRIES + 1) as i64], |r| r.get(0))?
        .collect::<Result<BTreeSet<String>>>()?;
    if removed.len() > MAX_ENTRIES {
        return Err(Error::InvalidQuery);
    }
    Ok((files.len(), removed))
}

pub(super) fn has_column(tx: &Transaction<'_>, table: &str, col: &str) -> Result<bool> {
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
         SELECT {source} COLLATE BINARY AS project, embed_digest COLLATE BINARY AS digest FROM {table}
         WHERE embed_digest <> '';"
    ))?;
    Ok(true)
}

// Commit the purge work with the source edit. If any shard fails or the process
// stops, the next sync can retry even when there are no further file changes.
pub(super) fn stage_vectors(tx: &Transaction<'_>, table: &str, source: &str) -> Result<bool> {
    tx.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS rag_pending_vector_purge(
             project TEXT NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(project,digest)
         ) WITHOUT ROWID;
         INSERT OR IGNORE INTO rag_pending_vector_purge
         SELECT project,digest FROM temp.previous_embeddings
         EXCEPT SELECT {source} COLLATE BINARY,embed_digest COLLATE BINARY
         FROM {table} WHERE embed_digest <> '';"
    ))?;
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM rag_pending_vector_purge)",
        [],
        |r| r.get(0),
    )
}

pub(super) fn prune_vectors(
    path: &Path,
    deadline: Instant,
    symbols: bool,
    fw_dir: Option<&Path>,
) -> std::result::Result<(), &'static str> {
    let vectors = fw_dir
        .ok_or("vector_root_unavailable")?
        .join(crate::rag_vector_provider::VECTORS_SUBDIR);
    let kind = if symbols {
        IndexKind::Symbols
    } else {
        IndexKind::Docs
    };
    rag_rebuild::write_immediate(path, deadline, "sync_timeout", kind, |tx| {
        let (table, source, domain) = if symbols {
            ("symbols", "repo", "symbols")
        } else {
            ("chunks", columns(tx, "chunks")?.0, "docs")
        };
        // Recheck references under the source write lock. A producer may have
        // restored a digest between commits or before retrying a failed shard.
        tx.execute_batch(&format!(
            "CREATE TEMP TABLE detached AS
             SELECT project,digest FROM rag_pending_vector_purge
             EXCEPT SELECT {source} COLLATE BINARY,embed_digest COLLATE BINARY
             FROM {table} WHERE embed_digest <> '';
             CREATE INDEX temp.detached_project ON detached(project);
             CREATE TEMP TABLE unused AS
             SELECT digest FROM temp.detached
             EXCEPT SELECT embed_digest COLLATE BINARY FROM {table} WHERE embed_digest <> '';"
        ))?;
        rag_collections::prune_shards(&vectors, domain, |shard, project| {
            prune_shard(tx, shard, project, deadline)
        })
        .map_err(|_| Error::InvalidQuery)?;
        tx.execute("DELETE FROM rag_pending_vector_purge", [])?;
        Ok(())
    })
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
    if !managed_shard(shard, deadline)? {
        return Ok(());
    }
    rag_rebuild::write_immediate(shard, deadline, "sync_timeout", IndexKind::Vectors, |db| {
        db.execute_batch("CREATE TEMP TABLE forgotten(digest TEXT PRIMARY KEY)")?;
        let mut insert = db.prepare("INSERT INTO temp.forgotten VALUES(?)")?;
        for digest in rows {
            insert.execute([digest?])?;
        }
        db.execute(
            "DELETE FROM vectors WHERE digest COLLATE BINARY IN (SELECT digest FROM temp.forgotten)",
            [],
        )?;
        Ok(())
    })
}

fn managed_shard(shard: &Path, deadline: Instant) -> std::result::Result<bool, &'static str> {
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
    Ok(managed)
}

// A lost pending queue cannot enumerate orphaned digests. Compare every managed
// shard against the current source under the same lock order as prune_vectors.
// Keep shared global digests and leave custom or opaque collections alone.
pub(super) fn reconcile_vectors(
    symbols: &Path,
    docs: &Path,
    fw_dir: &Path,
) -> std::result::Result<(), &'static str> {
    let vectors = fw_dir.join(crate::rag_vector_provider::VECTORS_SUBDIR);
    for (path, kind, table) in [
        (symbols, IndexKind::Symbols, "symbols"),
        (docs, IndexKind::Docs, "chunks"),
    ] {
        if !storage::regular_exists_no_follow(path).map_err(|_| "unsafe_index")? {
            if kind == IndexKind::Symbols {
                return Err("missing_symbol_index");
            }
            // Missing document inventory is not permission to discard a shard.
            require_no_managed_docs(&vectors, Instant::now() + SYNC_TIMEOUT)?;
            continue;
        }
        let deadline = Instant::now() + SYNC_TIMEOUT;
        rag_rebuild::write_immediate(path, deadline, "sync_timeout", kind, |tx| {
            let (source, domain) = if kind == IndexKind::Symbols {
                ("repo", "symbols")
            } else {
                if !has_column(tx, table, "embed_digest")? {
                    return require_no_managed_docs(&vectors, deadline).map_err(|_| Error::InvalidQuery);
                }
                (columns(tx, table)?.0, "docs")
            };
            let mut live = tx.prepare(&format!(
                "SELECT embed_digest FROM {table} WHERE embed_digest <> ''
                 AND (?1 IS NULL OR {source} COLLATE BINARY=?1)"
            ))?;
            rag_collections::prune_shards(&vectors, domain, |shard, project| {
                if !managed_shard(shard, deadline)? {
                    return Ok(());
                }
                rag_rebuild::write_immediate(shard, deadline, "sync_timeout", IndexKind::Vectors, |db| {
                    db.execute_batch("CREATE TEMP TABLE retained(digest TEXT PRIMARY KEY) WITHOUT ROWID")?;
                    let mut insert = db.prepare("INSERT OR IGNORE INTO temp.retained VALUES(?)")?;
                    for digest in live.query_map([project], |row| row.get::<_, String>(0))? {
                        insert.execute([digest?])?;
                    }
                    db.execute("DELETE FROM vectors WHERE digest COLLATE BINARY NOT IN (SELECT digest FROM temp.retained)", [])?;
                    Ok(())
                })
            }).map_err(|_| Error::InvalidQuery)
        })?;
    }
    Ok(())
}

fn require_no_managed_docs(vectors: &Path, deadline: Instant) -> std::result::Result<(), &'static str> {
    rag_collections::prune_shards(vectors, "docs", |shard, _| {
        if managed_shard(shard, deadline)? {
            return Err("document_inventory_unavailable");
        }
        Ok(())
    })
}

fn columns(tx: &Transaction<'_>, table: &str) -> Result<(&'static str, &'static str)> {
    let cols = rag_sqlite::load_table_columns(tx, table);
    let source = rag_sqlite::first_col(&cols, &["root", "repo", "source"]);
    let file = rag_sqlite::first_col(&cols, &["file", "path"]);
    source.zip(file).ok_or(Error::InvalidQuery)
}

fn inventory(table: &str, (source, file): (&str, &str)) -> String {
    format!("SELECT DISTINCT {source} COLLATE BINARY,{file} COLLATE BINARY FROM {table}")
}

fn retired((source, file): (&str, &str)) -> String {
    format!(
        "({source} COLLATE BINARY,{file} COLLATE BINARY) IN (SELECT root,file FROM temp.withdrawn)"
    )
}

// Read-only discovery can commit a stale WAL snapshot without SQLITE_BUSY.
// Re-read the registry under the symbol writer lock and keep it stable until
// the independent docs transaction commits. A failed purge stays pending.
pub(super) fn sync_documents(
    symbols: &Path,
    docs: &Path,
    removed: &BTreeSet<String>,
    deadline: Instant,
    policy: &Policy<'_>,
    fw_dir: Option<&Path>,
) -> std::result::Result<usize, &'static str> {
    if removed.is_empty()
        && !storage::regular_exists_no_follow(docs).map_err(|_| "unsafe_doc_index")?
    {
        return Ok(0);
    }
    rag_rebuild::write_immediate(symbols, deadline, "sync_timeout", IndexKind::Symbols, |tx| {
        let repos = file_policy::registered_roots(tx, "repos")?;
        let result = documents(docs, &repos, removed, deadline, policy, fw_dir);
        if result.is_ok() && !removed.is_empty() {
            let mut done = tx.prepare("DELETE FROM rag_pending_doc_purge WHERE repo=?")?;
            for repo in removed {
                done.execute([repo])?;
            }
        }
        Ok(result)
    })?
}

pub(super) fn documents(
    path: &Path,
    repos: &std::collections::BTreeMap<String, PathBuf>,
    removed: &BTreeSet<String>,
    deadline: Instant,
    policy: &Policy<'_>,
    fw_dir: Option<&Path>,
) -> std::result::Result<usize, &'static str> {
    if !storage::regular_exists_no_follow(path).map_err(|_| "unsafe_doc_index")? {
        return Ok(0);
    }
    let (count, pending) = rag_rebuild::write_immediate(path, deadline, "sync_timeout", IndexKind::Docs, |tx| {
        // Project memories can precede the first document import. Only skip an
        // otherwise empty database, never a partial or broken document index.
        if tx.table_exists(None, crate::project_memory::TABLE)?
            && !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table'
                 AND name NOT IN (?,?) AND name NOT GLOB 'sqlite_*')",
                [crate::project_memory::TABLE, crate::project_memory::routine::TABLE_NAME],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Ok((0, false));
        }
        let registry = tx.table_exists(None, "roots")?;
        let recovering = storage::regular_exists_no_follow(&path.with_file_name(crate::store_quarantine::RECONCILE))
            .map_err(io_error)?;
        let registered;
        let roots = if registry {
            registered = file_policy::registered_roots(tx, "roots")?;
            &registered
        } else {
            repos
        };
        let chunks = columns(tx, "chunks")?;
        let files = tx
            .table_exists(None, "files")?
            .then(|| columns(tx, "files"))
            .transpose()?;
        let mut sql = inventory("chunks", chunks);
        if let Some(cols) = files {
            sql.push_str(" UNION ");
            sql.push_str(&inventory("files", cols));
        }
        sql.push_str(" LIMIT ?");
        tx.execute_batch(
            "CREATE TEMP TABLE withdrawn(root TEXT,file TEXT,PRIMARY KEY(root,file))",
        )?;
        let mut insert = tx.prepare("INSERT INTO temp.withdrawn VALUES(?,?)")?;
        let mut stmt = tx.prepare(&sql)?;
        let mut count = 0;
        for (n, row) in stmt
            .query_map([(MAX_ENTRIES + 1) as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .enumerate()
        {
            if n >= MAX_ENTRIES || Instant::now() >= deadline {
                return Err(Error::InvalidQuery);
            }
            let (source, file) = row?;
            let root = roots.get(&source).map(PathBuf::as_path);
            if root.is_none() && (removed.contains(&source) || registry) {
                count += insert.execute([source, file])?;
                continue;
            }
            let target = if personal_rag::valid_path(&file) {
                PathBuf::from(&file)
            } else {
                let Some(base) =
                    root.or_else(|| personal_rag::valid_path(&source).then(|| Path::new(&source)))
                else {
                    // A manual registration may have been lost. Never infer
                    // deletion from an unresolvable label or claim a clean sync.
                    if recovering {
                        return Err(Error::InvalidQuery);
                    }
                    continue;
                };
                if !Path::new(&file)
                    .components()
                    .all(|c| matches!(c, Component::Normal(_)))
                {
                    return Err(Error::InvalidQuery);
                }
                base.join(&file)
            };
            // External docs have their own inclusion policy. A failed stat or
            // unsafe parent isn't evidence of deletion. Only NotFound is.
            if personal_rag::try_explicitly_excluded(&target, &policy.excluded).map_err(io_error)?
                || policy.withdrawn.contains(&target, root).map_err(io_error)?
                || (storage::verify_file_no_reparse(&target)
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
                    && root.is_none_or(Path::is_dir))
            {
                count += insert.execute([source, file])?;
            }
        }
        if count == 0 {
            let pending = tx.table_exists(None, "rag_pending_vector_purge")?
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM rag_pending_vector_purge)",
                    [],
                    |r| r.get::<_, bool>(0),
                )?;
            return Ok((0, pending));
        }
        let vectors = capture(tx, "chunks", chunks.0)?;
        if tx.table_exists(None, "chunks_fts")? {
            if !rag_rebuild::supports_chunks(tx)? {
                return Err(Error::InvalidQuery);
            }
            tx.execute(
                &format!(
                    "DELETE FROM chunks_fts WHERE rowid IN (
                    SELECT id FROM chunks WHERE {})",
                    retired(chunks)
                ),
                [],
            )?;
        }
        tx.execute(&format!("DELETE FROM chunks WHERE {}", retired(chunks)), [])?;
        if let Some(cols) = files {
            tx.execute(&format!("DELETE FROM files WHERE {}", retired(cols)), [])?;
        }
        let pending = vectors && stage_vectors(tx, "chunks", chunks.0)?;
        policy.revalidate()?;
        Ok((count, pending))
    })?;
    if pending {
        prune_vectors(path, deadline, false, fw_dir)?;
    }
    Ok(count)
}
