//! Recreate the FTS projection from the active local symbol inventory.
use crate::{
    dynamic_rag::RagPolicyStore,
    http::{Head, Response, error, json_response},
    live_routes::LiveServices,
    rag_sqlite::{SQLITE_BUSY_TIMEOUT_MS, SQLITE_PROGRESS_VM_STEPS, validate_sidecars_no_reparse},
    storage::regular_exists_no_follow,
};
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
        let Some(dir) = live.daemon_dir.as_deref().or_else(|| policy.map(RagPolicyStore::state_dir)) else {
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
        let fw_dir = live.fw_dir.clone();
        let state = Arc::clone(&live.rebuild);
        let worker = std::thread::Builder::new()
            .name("rag-rebuild".into())
            .spawn(move || {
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

fn rebuild_docs(
    path: &Path,
    deadline: Instant,
    previews_only: bool,
) -> Result<usize, &'static str> {
    write_immediate(path, deadline, "rebuild_timeout", false, |tx| {
        let supported: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='chunks_fts'
             AND replace(lower(sql),' ','')='createvirtualtablechunks_ftsusingfts5(heading,body,path)')",
            [],
            |r| r.get(0),
        )?;
        if !supported {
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
    let rows = write_immediate(path, deadline, "rebuild_timeout", true, |tx| {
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

pub(crate) fn write_immediate<T>(
    path: &Path,
    deadline: Instant,
    timeout: &'static str,
    symbols: bool,
    update: impl FnOnce(&rusqlite::Transaction<'_>) -> rusqlite::Result<T>,
) -> Result<T, &'static str> {
    write_index(
        path,
        deadline,
        timeout,
        symbols,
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
    match write_index(path, deadline, "sync_timeout", true, Deferred, &mut update) {
        Err("sync_snapshot_busy") => write_immediate(path, deadline, "sync_timeout", true, update),
        result => result,
    }
}

fn write_index<T>(
    path: &Path,
    deadline: Instant,
    timeout: &'static str,
    symbols: bool,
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
    db.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))
        .map_err(|_| "index_setup_failed")?;
    db.pragma_update(None, "trusted_schema", false)
        .map_err(|_| "index_setup_failed")?;
    // Withdrawn projects must not stay readable in free pages. Low-memory tiers keep FILE.
    let temp_store = crate::rag_sqlite::memory_profile::active_profile().temp_store;
    db.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;")
        .and_then(|()| db.pragma_update(None, "temp_store", temp_store.pragma_value()))
        .map_err(|_| "index_setup_failed")?;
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
    let (table, columns) = if symbols { ("files", "repo,file") } else { ("chunks_fts_docsize", "id") };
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
    let removed = format!("SELECT EXISTS(SELECT * FROM temp.indexed_before EXCEPT {indexed})");
    if tracked && tx.query_row(&removed, [], |r| r.get(0)).map_err(fail)? {
        tx.execute_batch(&format!("CREATE TABLE IF NOT EXISTS {ERASE_PENDING}(pending)"))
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
            tx.execute(&format!("INSERT INTO {index}({index}) VALUES('optimize')"), [])?;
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
mod tests {
    use super::*;
    use crate::{
        rag_sqlite::{regular_file_bytes_no_follow, sqlite_db_and_wal_bytes},
        storage::tests::{RedirectGuard, temp_root},
    };

    /// Minimal valid inventory: schema plus one symbol mirrored into the FTS table.
    fn seeded_index(dir: &Path) -> std::path::PathBuf {
        let path = dir.join("symbols.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
            .unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL;").ok();
        path
    }

    fn fts_rows(path: &Path) -> i64 {
        Connection::open(path)
            .unwrap()
            .query_row("SELECT count(*) FROM symbols_fts", [], |r| r.get(0))
            .unwrap()
    }

    fn insert_fts(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<usize> {
        tx.execute(
            "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
            [],
        )
    }

    #[test]
    fn sync_allows_a_competing_writer_during_discovery_and_retries_a_stale_snapshot() {
        let root = crate::storage::tests::temp_root("sync-writer");
        let path = seeded_index(&root);
        let other = Connection::open(&path).unwrap();
        other.pragma_update(None, "journal_mode", "WAL").unwrap();
        other.busy_timeout(Duration::ZERO).unwrap();
        let mut attempts = 0;
        sync_index(&path, Instant::now() + Duration::from_secs(5), |tx| {
            attempts += 1;
            if attempts == 1 {
                other.execute_batch("CREATE TABLE concurrent_change(x)")?;
            }
            tx.execute_batch("CREATE TABLE committed_change(x)")
        })
        .unwrap();
        assert_eq!(attempts, 2);
        drop(other);
        assert!(
            Connection::open(&path)
                .unwrap()
                .table_exists(None, "committed_change")
                .unwrap()
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn write_index_commits_then_maintains_without_locking_the_db() {
        let dir = temp_root("rag-maintain-commit");
        let path = seeded_index(&dir);
        let deadline = Instant::now() + Duration::from_secs(30);
        let wrote = write_immediate(&path, deadline, "t", true, insert_fts).unwrap();
        assert_eq!(wrote, 1);
        assert_eq!(fts_rows(&path), 1);
        // A second writer must get the lock immediately after maintenance returned.
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(Duration::from_millis(0)).unwrap();
        other
            .execute_batch("BEGIN IMMEDIATE; COMMIT;")
            .expect("db must not stay locked after maintenance");
    }

    #[test]
    fn maintenance_runs_optimize_and_passive_checkpoint_on_wal_db() {
        let dir = temp_root("rag-maintain-steps");
        let path = seeded_index(&dir);
        let mut db = Connection::open(&path).unwrap();
        let mode: String = db
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        db.execute(
            "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
            [],
        )
        .unwrap();
        let outcome =
            run_post_commit_maintenance(&mut db, Instant::now() + Duration::from_secs(30));
        assert_eq!(
            outcome,
            MaintenanceOutcome {
                optimized: true,
                checkpointed: true
            }
        );
        let (busy, _log, _done): (i64, i64, i64) = db
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(busy, 0, "no reader should block a passive checkpoint");
    }

    #[test]
    fn maintenance_is_skipped_once_the_deadline_has_passed() {
        let dir = temp_root("rag-maintain-skip");
        let path = seeded_index(&dir);
        let mut db = Connection::open(&path).unwrap();
        let outcome = run_post_commit_maintenance(&mut db, Instant::now());
        assert_eq!(outcome, MaintenanceOutcome::default());
    }

    #[test]
    fn write_index_succeeds_with_a_tight_deadline() {
        let dir = temp_root("rag-maintain-tight");
        let path = seeded_index(&dir);
        // Plenty for the tiny write, but nowhere near the maintenance budget.
        let deadline = Instant::now() + Duration::from_millis(250);
        let result = write_immediate(&path, deadline, "t", true, insert_fts);
        // Either the write finished (maintenance best-effort) or it hit its own timeout;
        // maintenance itself must never turn a committed write into an error.
        match result {
            Ok(1) => assert_eq!(fts_rows(&path), 1),
            Err("t") => assert_eq!(fts_rows(&path), 0),
            other => panic!("unexpected result: {other:?}"),
        }
    }

    #[test]
    fn maintenance_tolerates_a_reader_holding_the_wal() {
        let dir = temp_root("rag-maintain-reader");
        let path = seeded_index(&dir);
        let mut writer = Connection::open(&path).unwrap();
        writer
            .query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
            .unwrap();
        writer
            .execute(
                "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
                [],
            )
            .unwrap();
        let reader = Connection::open(&path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM symbols_fts;")
            .unwrap();
        // Passive checkpoint must return promptly and leave both connections usable.
        let started = Instant::now();
        run_post_commit_maintenance(&mut writer, Instant::now() + Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(5));
        reader.execute_batch("COMMIT;").unwrap();
    }

    #[test]
    fn db_and_wal_bytes_report_real_sizes_and_none_when_unavailable() {
        let dir = temp_root("rag-maintain-bytes");
        let db = dir.join("symbols.sqlite3");
        assert_eq!(
            sqlite_db_and_wal_bytes(&db),
            (None, None),
            "missing is not 0"
        );
        std::fs::write(&db, b"0123456789").unwrap();
        assert_eq!(sqlite_db_and_wal_bytes(&db), (Some(10), None));
        let wal = dir.join("symbols.sqlite3-wal");
        std::fs::write(&wal, b"").unwrap();
        assert_eq!(
            sqlite_db_and_wal_bytes(&db),
            (Some(10), Some(0)),
            "a real empty WAL is a genuine zero"
        );
        std::fs::write(&wal, vec![0u8; 4096]).unwrap();
        assert_eq!(sqlite_db_and_wal_bytes(&db), (Some(10), Some(4096)));
    }

    #[test]
    fn db_and_wal_bytes_ignore_redirects_and_non_files() {
        let dir = temp_root("rag-maintain-redirect");
        let target = dir.join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.join("symbols.sqlite3");
        let _guard = RedirectGuard::new(link.clone(), &target);
        assert_eq!(regular_file_bytes_no_follow(&link), None);
        assert_eq!(regular_file_bytes_no_follow(&target), None, "directory");
        let wal_link = dir.join("other.sqlite3-wal");
        let _wal_guard = RedirectGuard::new(wal_link, &target);
        std::fs::write(dir.join("other.sqlite3"), b"abc").unwrap();
        assert_eq!(
            sqlite_db_and_wal_bytes(&dir.join("other.sqlite3")),
            (Some(3), None)
        );
    }

    #[test]
    fn rebuild_refills_empty_inventory_even_with_unchanged_hashes() {
        let dir = temp_root("rebuild-source");
        let path = seeded_index(&dir);
        let fixture = crate::rag_indexer::Fixture::new();
        let root = fixture.0.join("src");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("lib.rs"), "pub fn recovered() {}").unwrap();
        let db = Connection::open(&path).unwrap();
        db.execute(
            "INSERT OR REPLACE INTO repos VALUES('demo',?)",
            [root.to_str().unwrap()],
        )
        .unwrap();
        let store = RagPolicyStore::new(&dir);
        let docs = Connection::open(dir.join("docs.sqlite3")).unwrap();
        docs.execute_batch(
            "CREATE TABLE chunks(file TEXT, root TEXT, embed_digest TEXT);
             CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
             INSERT INTO chunks_fts(body) VALUES('retained');",
        )
        .unwrap();
        for force in [true, false] {
            db.execute("DELETE FROM symbols", []).unwrap();
            assert_eq!(rebuild(&path, Some(&store), Some(&dir), force), Ok((1, 0)));
            assert_eq!(fts_rows(&path), 1);
            for (conn, index) in [
                (&db, "symbols_embed_digest"),
                (&docs, "chunks_embed_digest"),
            ] {
                assert!(
                    conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?)",
                        [index],
                        |row| row.get::<_, bool>(0),
                    )
                    .unwrap()
                );
            }
            let body: String = docs
                .query_row("SELECT body FROM chunks_fts", [], |r| r.get(0))
                .unwrap();
            assert_eq!(body, "retained");
        }
    }

    const CANARY: &str = "canarywithdrawn7be2a9";

    fn canary_copies(path: &Path) -> usize {
        ["", "-wal", "-journal"]
            .iter()
            .flat_map(|suffix| std::fs::read(format!("{}{suffix}", path.display())))
            .map(|bytes| bytes.windows(CANARY.len()).filter(|w| *w == CANARY.as_bytes()).count())
            .sum()
    }

    #[test]
    fn withdrawn_project_and_deleted_file_leave_no_bytes_on_disk() {
        let dir = temp_root("rebuild-withdrawn");
        let path = seeded_index(&dir);
        let fixture = crate::rag_indexer::Fixture::new();
        let root = fixture.0.join("src");
        std::fs::create_dir(&root).unwrap();
        let write = |name: &str, word: &str| {
            let code: String = (0..50).map(|n| format!("pub fn {word}_{n}() {{}}\n")).collect();
            std::fs::write(root.join(format!("{name}.rs")), code).unwrap();
            let text: String = (0..50).map(|n| format!("# {word} {n}\n\n{word}{n}\n\n")).collect();
            std::fs::write(root.join(format!("{name}.md")), text).unwrap();
        };
        write("kept", "kept");
        write("gone", CANARY);
        let register = |sql: &str, args: &[&str]| {
            let db = Connection::open(&path).unwrap();
            db.execute(sql, rusqlite::params_from_iter(args)).unwrap()
        };
        let add = "INSERT OR REPLACE INTO repos VALUES('demo',?)";
        register(add, &[root.to_str().unwrap()]);
        let store = RagPolicyStore::new(&dir);
        let reindex = || crate::rag_indexer::reindex(&path, &store, Some(&dir)).unwrap();

        reindex();
        assert!(canary_copies(&path) >= 100);
        // One file goes while the same sync adds more text than it removes.
        for name in ["gone.rs", "gone.md"] {
            std::fs::remove_file(root.join(name)).unwrap();
        }
        write("new_one", "newer");
        write("new_two", "newest");
        reindex();
        assert_eq!(canary_copies(&path), 0);

        write("gone", CANARY);
        reindex();
        assert!(canary_copies(&path) >= 100);
        assert_eq!(register("DELETE FROM repos WHERE name='demo'", &[]), 1);
        reindex();
        assert_eq!(canary_copies(&path), 0);
    }

    #[test]
    fn interrupted_erase_keeps_the_removal_and_the_next_write_finishes_it() {
        let dir = temp_root("rebuild-erase-retry");
        let path = dir.join("docs.sqlite3");
        let mut db = Connection::open(&path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let write = |sql: &'static str| {
            write_immediate(&path, deadline, "t", false, |tx| tx.execute(sql, [])).unwrap()
        };
        // `table_exists` trusts the schema a connection has already read, so use a new one.
        let pending = || Connection::open(&path).unwrap().table_exists(None, ERASE_PENDING).unwrap();

        db.execute_batch(&format!(
            "PRAGMA secure_delete=ON; CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000)
             INSERT INTO chunks_fts SELECT '','{CANARY}'||i,'' FROM n;
             DELETE FROM chunks_fts; CREATE TABLE {ERASE_PENDING}(pending)"
        ))
        .unwrap();
        db.progress_handler(1, Some(|| true)).unwrap();
        assert!(erase_removed_text(&mut db).is_err());
        db.progress_handler(0, None::<fn() -> bool>).unwrap();
        assert!(pending());
        assert!(canary_copies(&path) > 0);
        write("INSERT INTO chunks_fts VALUES('','other','')");
        assert!(!pending());
        assert_eq!(canary_copies(&path), 0);

        // A write that removes nothing leaves no marker and does not merge.
        let segments = |db: &Connection| {
            let sql = "SELECT count(DISTINCT segid) FROM chunks_fts_idx";
            db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
        };
        write("INSERT INTO chunks_fts VALUES('','more','')");
        assert_eq!(segments(&db), 2);
        assert_eq!(write("DELETE FROM chunks_fts WHERE body='more'"), 1);
        assert!(!pending());
        assert_eq!(segments(&db), 1);
    }

    #[test]
    fn rebuild_falls_back_to_sibling_docs_when_symbols_empty() {
        let dir = temp_root("rag-rebuild-docs-fallback");
        let sym_path = seeded_index(&dir);
        let sym_db = Connection::open(&sym_path).unwrap();
        sym_db.execute("DELETE FROM symbols", []).unwrap();

        let docs_path = dir.join("docs.sqlite3");
        let docs_db = Connection::open(&docs_path).unwrap();
        docs_db
            .execute_batch(
                "CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, heading TEXT, text TEXT);
                 CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);
                 INSERT INTO chunks VALUES (1, 'docs', 'guide.md', 'Intro', 'hello world');
                 INSERT INTO chunks VALUES (2, 'docs', 'notes.txt', 'Notes', 'second chunk');
                 INSERT INTO chunks_fts(heading, body, path) VALUES ('stale', 'obsolete', 'old.md');",
            )
            .unwrap();

        let rebuilt = rebuild(&sym_path, None, None, false)
            .expect("sibling docs.sqlite3 fallback should succeed");
        assert_eq!(rebuilt, (0, 2));

        let hits: i64 = docs_db
            .query_row(
                "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'hello'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);
        let stale: i64 = docs_db
            .query_row(
                "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'obsolete'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stale, 0);
    }
}
