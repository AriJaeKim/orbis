use super::*;
use crate::rag_rebuild::sync_index;

pub(super) fn sync(
    path: &Path,
    store: &RagPolicyStore,
    state: &SyncJob,
    fw_dir: Option<&Path>,
) -> Result<Progress, &'static str> {
    run(path, store, state, fw_dir, false)
}

pub(crate) fn reindex(
    path: &Path,
    store: &RagPolicyStore,
    fw_dir: Option<&Path>,
) -> Result<(), &'static str> {
    run(path, store, &SyncJob::default(), fw_dir, true).map(|_| ())
}

fn run(
    path: &Path,
    store: &RagPolicyStore,
    state: &SyncJob,
    fw_dir: Option<&Path>,
    force: bool,
) -> Result<Progress, &'static str> {
    let deadline = Instant::now() + SYNC_TIMEOUT;
    let policy = purge::Policy::load(store)?;
    let mut progress = Progress::default();

    let docs = path.with_file_name("docs.sqlite3");
    if path == docs {
        progress.files_pruned = purge::documents(
            &docs,
            &Default::default(),
            &BTreeSet::new(),
            deadline,
            &policy,
            fw_dir,
        )?;
        return Ok(progress);
    }
    let (repos, edges, removed, pruned, active) = sync_index(path, deadline, |tx| {
        policy.revalidate()?;
        let active = projects::register(tx, store.state_dir(), &policy)?;
        let repos = file_policy::registered_roots(tx, "repos")?;
        let edges: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='edges')",
            [],
            |r| r.get(0),
        )?;
        if edges {
            tx.execute_batch("CREATE INDEX IF NOT EXISTS edges_source ON edges(repo,caller_file)")?;
        }
        if !purge::has_column(tx, "symbols", "embed_digest")? {
            tx.execute_batch("ALTER TABLE symbols ADD COLUMN embed_digest TEXT")?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS rag_pending_vector_purge(
             project TEXT NOT NULL, digest TEXT NOT NULL, PRIMARY KEY(project,digest))",
        )?;
        let (pruned, removed) = purge::unregistered(tx, edges)?;
        policy.revalidate()?;
        Ok((repos, edges, removed, pruned, active))
    })?;
    progress.files_pruned = pruned;
    let mut failure = None;
    for (repo, root) in &repos {
        let deadline = Instant::now() + SYNC_TIMEOUT;
        let result = sync_index(path, deadline, |tx| {
            policy.revalidate()?;
            if file_policy::registered_roots(tx, "repos")?.get(repo) != Some(root) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let mut progress = Progress::default();
            let mut entries = 0;
            let mut bytes = 0;
            let mut last_report = Instant::now();
            let mut document_schema_ready = false;

            let mut insert_file = tx.prepare(
                "INSERT INTO files(repo,file,language,sha,mtime_ns,size,is_test) VALUES(?,?,?,?,?,?,?)",
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO symbols(repo,file,name,qualname,kind,start_line,end_line,signature,is_private,is_test,sha,name_words,embed_digest)
             VALUES(?1,?2,?3,?3,?4,?5,?6,?7,?8,?9,?10,?3,?11)"
            )?;
            // Empty inventories can leave stale FTS rows whose IDs SQLite reuses.
            let mut project = tx.prepare(
                "INSERT OR REPLACE INTO symbols_fts(rowid,name,signature,doc_summary,path)
                 SELECT id,name_words,signature,doc_summary,file FROM symbols WHERE repo COLLATE BINARY=? AND file COLLATE BINARY=?",
            )?;

            if storage::verify_dir_no_reparse(root).is_err() {
                // Skip a replaced root, but retain the rollback guard for unsafe ancestors.
                if let Some(parent) = root.parent() {
                    storage::verify_dir_no_reparse(parent).map_err(io_error)?;
                }
                return Ok(Progress::default());
            }
            if !root.is_dir() {
                return Ok(Progress::default());
            }
            let allowed = |p: &Path| policy.allows(p, root);
            let mut old = tx
                .prepare("SELECT file,CASE WHEN file IN (
                     SELECT file FROM symbols WHERE repo COLLATE BINARY=?1 AND coalesce(embed_digest,'')=''
                 ) THEN '' ELSE sha END FROM files WHERE repo COLLATE BINARY=?1 LIMIT ?2")?
                .query_map(params![repo, (MAX_ENTRIES + 1) as i64], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<HashMap<_, _>>>()?;
            if old.len() > MAX_ENTRIES {
                return Err(rusqlite::Error::InvalidQuery);
            }
            let mut current_docs = None;
            let mut dirs = Vec::new();
            if allowed(root)? {
                dirs.push(root.to_owned());
            }
            while let Some(dir) = dirs.pop() {
                if !allowed(&dir)? {
                    continue;
                }
                storage::verify_dir_no_reparse(&dir).map_err(io_error)?;
                for entry in fs::read_dir(&dir).map_err(io_error)? {
                    entries += 1;
                    if entries > MAX_ENTRIES || Instant::now() >= deadline {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    let path = entry.map_err(io_error)?.path();
                    if !allowed(&path)? {
                        continue;
                    }
                    let meta = fs::symlink_metadata(&path).map_err(io_error)?;
                    if storage::is_reparse_or_symlink(&meta) {
                        continue;
                    }
                    if meta.is_dir() {
                        dirs.push(path);
                        continue;
                    }
                    let Some(lang) = language(&path) else {
                        continue;
                    };
                    if !meta.is_file() || meta.len() > MAX_FILE as u64 {
                        continue;
                    }
                    let file = path
                        .strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/");
                    let data = storage::read(&path, MAX_FILE).map_err(io_error)?;
                    if !allowed(&path)?
                        || !storage::regular_exists_no_follow(&path).map_err(io_error)?
                    {
                        continue;
                    }
                    bytes += data.len();
                    if bytes > MAX_BYTES {
                        return Err(rusqlite::Error::InvalidQuery);
                    }
                    progress.files_scanned += 1;
                    progress.languages.insert(lang);
                    if progress.files_scanned == 1
                        || last_report.elapsed() >= Duration::from_millis(100)
                    {
                        state.0.lock().unwrap_or_else(|e| e.into_inner()).progress =
                            progress.clone();
                        last_report = Instant::now();
                    }
                    let hash = format!("blake3:{}", blake3::hash(&data).to_hex());
                    if lang == "markdown" && !document_schema_ready {
                        documents::ensure_schema(tx)?;
                        document_schema_ready = true;
                    }
                    if lang == "markdown" && current_docs.is_none() {
                        current_docs = Some(documents::current(tx, repo)?);
                    }
                    if !force
                        && old.get(&file) == Some(&hash)
                        && (lang != "markdown"
                            || current_docs.as_ref().and_then(|d| d.get(&file)) == Some(&hash))
                    {
                        old.remove(&file);
                        progress.files_skipped_unchanged += 1;
                        continue;
                    }
                    let Ok(text) = std::str::from_utf8(&data) else {
                        continue;
                    };
                    if text.contains('\0') {
                        continue;
                    }
                    if old.remove(&file).is_some() {
                        remove(tx, repo, &file, edges)?;
                    }
                    let remaining = MAX_SYMBOLS - progress.symbols_indexed;
                    let symbols = if lang == "markdown" {
                        documents::index(tx, repo, &file, &hash, text, remaining)?
                    } else {
                        extract(text, lang, remaining)?
                    };
                    let test = file.split('/').any(|part| {
                        matches!(part, "test" | "tests")
                            || part.starts_with("test_")
                            || part.contains(".test.")
                            || part.ends_with("_test.py")
                    });
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos() as i64);
                    insert_file.execute(params![
                        repo,
                        file,
                        lang,
                        hash,
                        modified,
                        data.len() as i64,
                        test
                    ])?;
                    progress.files_updated += 1;
                    progress.symbols_indexed += symbols.len();
                    for sym in symbols {
                        insert.execute(params![
                            repo,
                            file,
                            sym.name,
                            sym.kind,
                            sym.start as i64,
                            sym.end as i64,
                            sym.signature,
                            sym.name.starts_with('_'),
                            test,
                            hash,
                            blake3::hash(
                                format!("{hash}:{}:{}:{}", sym.start, sym.name, sym.signature)
                                    .as_bytes()
                            )
                            .to_hex()
                            .to_string()
                        ])?;
                    }
                    project.execute(params![repo, file])?;
                }
            }
            storage::verify_dir_no_reparse(root).map_err(io_error)?;
            if !root.is_dir() {
                return Err(rusqlite::Error::InvalidQuery);
            }
            // Only prune after successfully enumerating this entire repository.
            for file in old.keys() {
                let target = root.join(file);
                // A failed probe aborts enumeration above. Remaining supported
                // files are absent or excluded, including below redirects.
                if language(Path::new(file)).is_some()
                    || !allowed(&target)?
                    || (Path::new(file)
                        .components()
                        .all(|c| matches!(c, std::path::Component::Normal(_)))
                        && storage::verify_parent_no_reparse(&target).is_ok()
                        && !storage::regular_exists_no_follow(&target).map_err(io_error)?)
                {
                    remove(tx, repo, file, edges)?;
                    progress.files_pruned += 1;
                }
            }

            policy.revalidate()?;
            #[cfg(test)]
            if let Some(change) = document_tests::AFTER_DISCOVERY.take() {
                change();
            }
            Ok(progress)
        });
        match result {
            Ok(done) => {
                progress.files_scanned += done.files_scanned;
                progress.files_updated += done.files_updated;
                progress.files_skipped_unchanged += done.files_skipped_unchanged;
                progress.files_pruned += done.files_pruned;
                progress.symbols_indexed += done.symbols_indexed;
                progress.languages.extend(done.languages);
            }
            Err(e) => failure = Some(e),
        }
    }
    let pending: bool = sync_index(path, Instant::now() + SYNC_TIMEOUT, |tx| {
        tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM rag_pending_vector_purge)",
            [],
            |r| r.get(0),
        )
    })?;
    let documents = purge::sync_documents(
        path,
        &docs,
        &removed,
        Instant::now() + SYNC_TIMEOUT,
        &policy,
        fw_dir,
    );
    if pending {
        purge::prune_vectors(path, Instant::now() + SYNC_TIMEOUT, true, fw_dir)?;
    }
    progress.files_pruned += documents?;
    if let Some(dir) = fw_dir {
        crate::rag_collections::register_projects(
            &dir.join(crate::rag_vector_provider::VECTORS_SUBDIR),
            &active,
        )?;
    }
    let binary_store = crate::rag_binary_compact::BinaryCompactStore::for_state_dir(store.state_dir());
    let binary_active = crate::modular_choices::ModularChoicesStore::new(store.state_dir())
        .load_rag_engine()
        .is_ok_and(|cfg| cfg.engine == crate::modular_choices::RagEngineType::BinaryCompact1Bit);
    if binary_active || binary_store.db_path().exists() {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let _ = binary_store.sync_from_symbols_db(path, now_ms);
    }
    failure.map_or(Ok(progress), Err)
}
