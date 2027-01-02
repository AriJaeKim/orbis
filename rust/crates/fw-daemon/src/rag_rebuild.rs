//! Recreate the FTS projection from the active local symbol inventory.
use self::IndexKind::{Docs, Symbols, Vectors};
use crate::{
    dynamic_rag::RagPolicyStore,
    live_routes::LiveServices,
    rag_sqlite::{SQLITE_BUSY_TIMEOUT_MS, SQLITE_PROGRESS_VM_STEPS, validate_sidecars_no_reparse},
    storage::regular_exists_no_follow,
};
use fw_http_proto::{Head, Response, error, json_response};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) const MAX_BODY_BYTES: usize = 64;
const REBUILD_TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound on post-commit maintenance (`PRAGMA optimize` + passive WAL checkpoint), in
/// addition to the caller's own deadline. Maintenance is best-effort and never worth a long stall.
const MAINTENANCE_BUDGET: Duration = Duration::from_secs(2);
const WORD_INDEXES: [&str; 3] = ["symbols_fts", "fw_doc_fts", "chunks_fts"];
/// Present while removed text still has to be merged out of the word indexes.
const ERASE_PENDING: &str = "rag_pending_text_erase";

#[derive(Default)]
pub(crate) struct Rebuild(Mutex<Job>);

#[derive(Default)]
struct Job {
    id: u64,
    running: bool,
    result: Option<Result<(usize, usize), &'static str>>,
}

pub(crate) fn respond(
    head: &Head<'_>,
    live: Option<&LiveServices>,
    policy: Option<&RagPolicyStore>,
) -> Response {
    let Some(live) = live else {
        return error(503, "rag_unavailable");
    };
    #[derive(Default, serde::Deserialize)]
    #[serde(deny_unknown_fields, default)]
    struct Request {
        reindex: bool,
    }
    let request = if head.body.is_empty() {
        Request::default()
    } else {
        let Ok(value) = serde_json::from_slice::<Request>(head.body) else {
            return error(400, "invalid_request");
        };
        value
    };
    if head.query.is_some() {
        return error(400, "invalid_request");
    }
    let mut job = live.rebuild.0.lock().unwrap_or_else(|e| e.into_inner());
    if head.method == "POST" && !job.running {
        let Some(dir) = live
            .daemon_dir
            .as_deref()
            .or_else(|| policy.map(RagPolicyStore::state_dir))
        else {
            return error(503, "estop_unavailable");
        };
        if crate::estop::active(dir) {
            return error(503, crate::estop::BLOCKED);
        }
        let Some(path) = live
            .rag
            .as_ref()
            .and_then(|r| r.symbol_rebuild_path())
            .map(Path::to_owned)
        else {
            return error(503, "symbol_index_unavailable");
        };
        let policy = policy.cloned();
        let fw_dir = live.rag_root().map(Path::to_owned);
        let state = Arc::clone(&live.rebuild);
        let wave_guard = live
            .resource_telemetry
            .as_ref()
            .map(|telemetry| telemetry.inhibit_wave());
        let worker = std::thread::Builder::new()
            .name("rag-rebuild".into())
            .spawn(move || {
                let _wave_guard = wave_guard;
                let result = std::panic::catch_unwind(|| {
                    rebuild(&path, policy.as_ref(), fw_dir.as_deref(), request.reindex)
                })
                .unwrap_or(Err("worker_failed"));
                let mut job = state.0.lock().unwrap_or_else(|e| e.into_inner());
                job.running = false;
                job.result = Some(result);
            });
        if worker.is_err() {
            return error(503, "worker_unavailable");
        }
        job.id += 1;
        job.running = true;
        job.result = None;
    }
    let state = match job.result {
        Some(Ok(_)) => "complete",
        Some(Err(_)) => "failed",
        None if job.running => "running",
        None => "idle",
    };
    json_response(
        200,
        &json!({"id":job.id,"state":state,
        "symbols":job.result.and_then(Result::ok).map(|r|r.0),"docs":job.result.and_then(Result::ok).map(|r|r.1),"error":job.result.and_then(Result::err)}),
    )
}

fn sibling_docs_path(path: &Path) -> Option<PathBuf> {
    if path.file_name() == Some(OsStr::new("docs.sqlite3")) {
        return None;
    }
    let candidate = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|parent| parent.join("docs.sqlite3"))
        .filter(|p| p != path)?;
    match regular_exists_no_follow(&candidate) {
        Ok(true) if validate_sidecars_no_reparse(&candidate) => Some(candidate),
        _ => None,
    }
}

// Only explicit rebuilds create these indexes. Older lexical inventories lack
// embed_digest. Keep the key digest-only so shared digests retain rowid order.
pub(crate) fn index_previews(
    tx: &rusqlite::Transaction<'_>,
    table: &'static str,
) -> rusqlite::Result<()> {
    let columns = crate::rag_sqlite::load_table_columns(tx, table);
    if crate::rag_sqlite::first_col(&columns, &["embed_digest"]).is_some() {
        tx.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS {table}_embed_digest
             ON {table}(embed_digest COLLATE BINARY) WHERE embed_digest COLLATE BINARY <> ''"
        ))?;
    }
    Ok(())
}

pub(crate) fn supports_chunks(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<bool> {
    use rusqlite::OptionalExtension;
    tx.query_row(
        "SELECT sql FROM sqlite_schema WHERE name='chunks_fts'",
        [],
        |r| {
            let mut schema = r.get::<_, String>(0)?;
            schema.retain(|c| !c.is_ascii_whitespace());
            Ok(schema
                .eq_ignore_ascii_case("CREATEVIRTUALTABLEchunks_ftsUSINGfts5(heading,body,path)"))
        },
    )
    .optional()
    .map(|supported| supported.unwrap_or(false))
}

fn rebuild_docs(
    path: &Path,
    deadline: Instant,
    previews_only: bool,
) -> Result<usize, &'static str> {
    write_immediate(path, deadline, "rebuild_timeout", Docs, |tx| {
        if !supports_chunks(tx)? {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        index_previews(tx, "chunks")?;
        if previews_only {
            return Ok(0);
        }
        tx.execute("DELETE FROM chunks_fts", [])?;
        let rows = tx.execute(
            "INSERT INTO chunks_fts(rowid,heading,body,path)
             SELECT id,heading,text,file FROM chunks",
            [],
        )?;
        if rows == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.execute(
            "INSERT INTO chunks_fts(chunks_fts) VALUES('integrity-check')",
            [],
        )?;
        Ok(rows)
    })
}

fn project_symbols(path: &Path) -> Result<usize, &'static str> {
    let deadline = Instant::now() + REBUILD_TIMEOUT;
    let rows = write_immediate(path, deadline, "rebuild_timeout", Symbols, |tx| {
        // Keep the same rowids and token fields used by the symbol producer.
        tx.execute("DELETE FROM symbols_fts", [])?;
        let rows = tx.execute(
            &format!(
                "INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path) SELECT {} FROM symbols",
                crate::dynamic_rag::symbols_rank::SYMBOLS_FTS_PROJECTION_SELECT
            ),
            [],
        )?;
        if rows == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.execute(
            "INSERT INTO symbols_fts(symbols_fts) VALUES('integrity-check')",
            [],
        )?;
        index_previews(tx, "symbols")?;
        Ok(rows)
    })?;
    // A successful symbol projection normally bypasses the docs fallback.
    // Use only the remaining budget and keep an optional, busy or unsupported
    // sibling from failing an already committed symbol rebuild.
    if let Some(docs) = sibling_docs_path(path)
        && Instant::now() < deadline
    {
        let _ = rebuild_docs(&docs, deadline, true);
    }
    Ok(rows)
}

fn rebuild(
    path: &Path,
    policy: Option<&RagPolicyStore>,
    fw_dir: Option<&Path>,
    force: bool,
) -> Result<(usize, usize), &'static str> {
    if !force {
        match project_symbols(path) {
            Err("empty_symbol_inventory") => {}
            result => return result.map(|n| (n, 0)),
        }
    }
    if let Some(store) = policy {
        crate::rag_indexer::reindex(path, store, fw_dir)?;
        match project_symbols(path) {
            Err("empty_symbol_inventory") => {}
            result => return result.map(|n| (n, 0)),
        }
    } else if force {
        return Err("policy_unavailable");
    }
    let docs = sibling_docs_path(path).ok_or("empty_symbol_inventory")?;
    rebuild_docs(&docs, Instant::now() + REBUILD_TIMEOUT, false).map(|n| (0, n))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum IndexKind {
    Symbols,
    Docs,
    Vectors,
}

// Segments per level. Start incremental work one segment before SQLite's default
// of four. Keep the default crisis threshold to avoid extra synchronous merges.
const AUTOMERGE_SEGMENTS: i64 = 3;

fn tune_fts(tx: &rusqlite::Transaction<'_>, table: &str) -> rusqlite::Result<()> {
    // FTS5 persists this setting. Avoid upgrading unchanged syncs to writers.
    let configured: bool = tx.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM {table}_config WHERE k='automerge' AND v=?)"),
        [AUTOMERGE_SEGMENTS],
        |r| r.get(0),
    )?;
    if !configured {
        tx.execute(
            &format!("INSERT INTO {table}({table},rank) VALUES('automerge',?)"),
            [AUTOMERGE_SEGMENTS],
        )?;
    }
    Ok(())
}

pub(crate) fn write_immediate<T>(
    path: &Path,
    deadline: Instant,
    timeout: &'static str,
    kind: IndexKind,
    update: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
) -> Result<T, &'static str> {
    write_index(
        path,
        deadline,
        timeout,
        kind,
        rusqlite::TransactionBehavior::Immediate,
        update,
    )
}

/// During incremental discovery hold a read snapshot until a real change needs
/// the writer. SQLite rejects a stale snapshot upgrade. Retry once under the
/// original writer transaction so roots and inventory are read afresh.
pub(crate) fn sync_index<T>(
    path: &Path,
    deadline: Instant,
    mut update: impl FnMut(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
) -> Result<T, &'static str> {
    use rusqlite::TransactionBehavior::Deferred;
    match write_index(
        path,
        deadline,
        "sync_timeout",
        Symbols,
        Deferred,
        &mut update,
    ) {
        Err("sync_snapshot_busy") => {
            write_immediate(path, deadline, "sync_timeout", Symbols, update)
        }
        result => result,
    }
}

fn write_index<T>(
    path: &Path,
    deadline: Instant,
    timeout: &'static str,
    kind: IndexKind,
    behavior: rusqlite::TransactionBehavior,
    update: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
) -> Result<T, &'static str> {
    if !validate_sidecars_no_reparse(path) {
        return Err("unsafe_sidecar");
    }
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| "index_open_failed")?;
    let symbols = kind == Symbols;
    if kind == Vectors {
        crate::rag_collections::configure_vector_writer(&db).map_err(|_| "index_setup_failed")?;
    } else {
        db.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
            .map_err(|_| "index_setup_failed")?;
        db.pragma_update(None, "trusted_schema", false)
            .map_err(|_| "index_setup_failed")?;
        // Withdrawn projects must not stay readable in free pages. Low-memory tiers keep FILE.
        let temp_store = crate::rag_sqlite::memory_profile::active_profile().temp_store;
        db.execute_batch("PRAGMA secure_delete=ON;")
            .and_then(|()| db.pragma_update(None, "temp_store", temp_store.pragma_value()))
            .map_err(|_| "index_setup_failed")?;
    }
    db.progress_handler(
        SQLITE_PROGRESS_VM_STEPS,
        Some(move || Instant::now() >= deadline),
    )
    .map_err(|_| "index_setup_failed")?;
    let deferred = matches!(behavior, rusqlite::TransactionBehavior::Deferred);
    let fail = |e: rusqlite::Error| {
        if Instant::now() >= deadline {
            timeout
        } else if deferred && e.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseBusy) {
            "sync_snapshot_busy"
        } else {
            "index_write_failed"
        }
    };
    let tx = db
        .transaction_with_behavior(behavior)
        .map_err(|_| "index_busy_or_unwritable")?;
    let supported: bool = tx
        .query_row(
            "SELECT (NOT ?1 OR EXISTS(SELECT 1 FROM sqlite_schema WHERE name='symbols_fts'
         AND replace(lower(sql),' ','')='createvirtualtablesymbols_ftsusingfts5(name,signature,doc_summary,path)'))
         AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger')",
            [symbols],
            |r| r.get(0),
        )
        .map_err(fail)?;
    if !supported {
        return Err(if symbols {
            "unsupported_symbol_index"
        } else {
            "unsupported_projection"
        });
    }
    // Compare what is indexed before and after, so a removal shows even when the write adds more.
    let (table, columns) = if symbols {
        ("files", "repo,file")
    } else {
        ("chunks_fts_docsize", "id")
    };
    let tracked = tx.table_exists(None, table).map_err(fail)?;
    let indexed = format!("SELECT {columns} FROM main.{table}");
    if tracked {
        tx.execute_batch(&format!("CREATE TEMP TABLE indexed_before AS {indexed}"))
            .map_err(fail)?;
    }
    let result = update(&tx).map_err(|err| match err {
        rusqlite::Error::QueryReturnedNoRows => "empty_symbol_inventory",
        other => fail(other),
    })?;
    // Let deferred sync finish discovery before the first configuration write.
    if symbols {
        tune_fts(&tx, "symbols_fts").map_err(fail)?;
    } else if kind == Docs && supports_chunks(&tx).map_err(fail)? {
        tune_fts(&tx, "chunks_fts").map_err(fail)?;
    }
    let removed = format!("SELECT EXISTS(SELECT * FROM temp.indexed_before EXCEPT {indexed})");
    if tracked && tx.query_row(&removed, [], |r| r.get(0)).map_err(fail)? {
        tx.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS {ERASE_PENDING}(pending)"
        ))
        .map_err(fail)?;
    }
    if Instant::now() >= deadline {
        return Err(timeout);
    }
    tx.commit().map_err(fail)?;
    if let Err(error) = erase_removed_text(&mut db) {
        eprintln!("removed index text is not erased yet: {error}");
    }
    // The write is durable; maintenance can only help and must never fail the caller.
    run_post_commit_maintenance(&mut db, deadline);
    Ok(result)
}

/// FTS5 only marks a deleted row, so its words stay in the index until the segments merge and
/// `secure_delete` cannot reach them. `optimize` merges them all and keeps the file format, unlike
/// the FTS5 `secure-delete` option. The marker is committed with the removal and dropped with the
/// merge, so an interrupted merge never undoes a removal and the next write tries again.
fn erase_removed_text(db: &mut Connection) -> rusqlite::Result<()> {
    if !db.table_exists(None, ERASE_PENDING)? {
        return Ok(());
    }
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    for index in WORD_INDEXES {
        if tx.table_exists(None, index)? {
            tx.execute(
                &format!("INSERT INTO {index}({index}) VALUES('optimize')"),
                [],
            )?;
        }
    }
    tx.execute_batch(&format!("DROP TABLE IF EXISTS {ERASE_PENDING}"))?;
    tx.commit()
}

/// Which best-effort maintenance steps completed after a commit.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct MaintenanceOutcome {
    pub(crate) optimized: bool,
    pub(crate) checkpointed: bool,
}

/// Refresh planner statistics (`PRAGMA optimize`) and passively checkpoint the WAL so `-wal`
/// cannot grow without bound; PASSIVE never blocks concurrent readers or writers. Skipped when
/// `deadline` has passed and capped by [`MAINTENANCE_BUDGET`]; every error (busy lock, interrupt)
/// is swallowed because the committed rebuild/sync result must stand.
pub(crate) fn run_post_commit_maintenance(
    db: &mut Connection,
    deadline: Instant,
) -> MaintenanceOutcome {
    let mut outcome = MaintenanceOutcome::default();
    let now = Instant::now();
    if now >= deadline {
        return outcome;
    }
    let limit = deadline.min(now + MAINTENANCE_BUDGET);
    if db
        .progress_handler(
            SQLITE_PROGRESS_VM_STEPS,
            Some(move || Instant::now() >= limit),
        )
        .is_err()
    {
        return outcome;
    }
    outcome.optimized = db.execute_batch("PRAGMA optimize;").is_ok();
    if Instant::now() < limit {
        // Returns (busy, log frames, checkpointed frames); -1 frames outside WAL mode.
        outcome.checkpointed = db
            .query_row("PRAGMA wal_checkpoint(PASSIVE);", [], |_| Ok(()))
            .is_ok();
    }
    outcome
}

#[cfg(test)]
mod tests;
