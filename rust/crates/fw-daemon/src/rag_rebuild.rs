//! Recreate the FTS projection from the active local symbol inventory.
use crate::{
    http::{Head, Response, error, json_response},
    live_routes::LiveServices,
    rag_sqlite::{SQLITE_BUSY_TIMEOUT_MS, SQLITE_PROGRESS_VM_STEPS, validate_sidecars_no_reparse},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub(crate) const MAX_BODY_BYTES: usize = 64;
const REBUILD_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(crate) struct Rebuild(Mutex<Job>);

#[derive(Default)]
struct Job {
    id: u64,
    running: bool,
    result: Option<Result<usize, &'static str>>,
}

pub(crate) fn respond(head: &Head<'_>, live: Option<&LiveServices>) -> Response {
    let Some(live) = live else {
        return error(503, "rag_unavailable");
    };
    if head.query.is_some()
        || (!head.body.is_empty() && serde_json::from_slice(head.body).ok() != Some(json!({})))
    {
        return error(400, "invalid_request");
    }
    let mut job = live.rebuild.0.lock().unwrap_or_else(|e| e.into_inner());
    if head.method == "POST" && !job.running {
        let Some(path) = live
            .rag
            .as_ref()
            .and_then(|r| r.symbol_rebuild_path())
            .map(Path::to_owned)
        else {
            return error(503, "symbol_index_unavailable");
        };
        let state = Arc::clone(&live.rebuild);
        let worker = std::thread::Builder::new()
            .name("rag-rebuild".into())
            .spawn(move || {
                let result =
                    std::panic::catch_unwind(|| rebuild(&path)).unwrap_or(Err("worker_failed"));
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
        "symbols":job.result.and_then(Result::ok),"error":job.result.and_then(Result::err)}),
    )
}

fn rebuild(path: &Path) -> Result<usize, &'static str> {
    let deadline = Instant::now() + REBUILD_TIMEOUT;
    write_index(path, deadline, "rebuild_timeout", |tx| {
        // Keep the same rowids and token fields used by the symbol producer.
        tx.execute("DELETE FROM symbols_fts", [])?;
        let rows = tx.execute("INSERT INTO symbols_fts(rowid,name,signature,doc_summary,path)
        SELECT id,name_words || ' ' || alias_words,signature || ' ' || decorators,doc_summary,file FROM symbols", [])?;
        if rows == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
        tx.execute(
            "INSERT INTO symbols_fts(symbols_fts) VALUES('integrity-check')",
            [],
        )?;
        Ok(rows)
    })
}

pub(crate) fn write_index<T>(
    path: &Path,
    deadline: Instant,
    timeout: &'static str,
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
    db.progress_handler(
        SQLITE_PROGRESS_VM_STEPS,
        Some(move || Instant::now() >= deadline),
    )
    .map_err(|_| "index_setup_failed")?;
    let fail = |_: rusqlite::Error| {
        if Instant::now() >= deadline {
            timeout
        } else {
            "index_write_failed"
        }
    };
    let tx = db
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| "index_busy_or_unwritable")?;
    let supported: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='symbols_fts'
         AND replace(lower(sql),' ','')='createvirtualtablesymbols_ftsusingfts5(name,signature,doc_summary,path)')
         AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger')",
            [],
            |r| r.get(0),
        )
        .map_err(fail)?;
    if !supported {
        return Err("unsupported_symbol_index");
    }
    let result = update(&tx).map_err(|err| match err {
        rusqlite::Error::QueryReturnedNoRows => "empty_symbol_inventory",
        other => fail(other),
    })?;
    if Instant::now() >= deadline {
        return Err(timeout);
    }
    tx.commit().map_err(fail)?;
    Ok(result)
}
