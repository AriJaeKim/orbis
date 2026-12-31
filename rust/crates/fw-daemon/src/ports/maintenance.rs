// Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.)
//! Bounded maintenance for caller-owned writable SQLite databases.
//!
//! Each pass checkpoints passively, which never blocks a reader or writer. It escalates
//! to `RESTART` when the WAL stays pinned, or to `TRUNCATE` when the WAL grows too large
//! or still holds deleted data. Both hold the write lock while they wait for readers, so
//! a pass runs at most one of them, for less than `sqlite_pool::MIN_BUSY_TIMEOUT`. A
//! reader that never finishes still pins the WAL: no checkpoint can shrink it then, and
//! the pass reports [`Checkpoint::Busy`].
#![forbid(unsafe_code)]

use fw_core::coach_sqlite::{self, Health, JOURNAL_SIZE_LIMIT_BYTES};
use rusqlite::{Connection, OpenFlags, Result, ffi};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
/// Must stay below `sqlite_pool::MIN_BUSY_TIMEOUT`, or a waiting checkpoint could make
/// a writer give up.
pub(crate) const MAINTENANCE_BUSY_TIMEOUT: Duration = Duration::from_millis(250);
/// Also the smallest free list worth a write transaction. 1 MiB at 4 KiB pages.
pub(crate) const RECLAIM_PAGES_PER_PASS: i64 = 256;
/// Free pages in a database that cannot reclaim them before the log mentions it.
pub(crate) const LEGACY_FREE_PAGES_NOTICE: i64 = 2_560;
/// A smaller WAL file is left to SQLite's own checkpoints.
pub(crate) const WAL_FLOOR_BYTES: u64 = 1024 * 1024;
/// A WAL file larger than this after a passive checkpoint is cut.
pub(crate) const WAL_STEADY_BYTES: u64 = JOURNAL_SIZE_LIMIT_BYTES as u64;
/// A WAL file this large is cut at once and reported.
pub(crate) const WAL_CEILING_BYTES: u64 = 32 * 1024 * 1024;
/// Passes in a row that a reader may hold back the WAL before the pass waits for it.
pub(crate) const PINNED_PASSES_LIMIT: u32 = 3;
/// Time limit for the integrity check that each store gets once per daemon run.
pub(crate) const QUICK_CHECK_BUDGET: Duration = Duration::from_millis(150);

/// What a pass did about the WAL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checkpoint {
    /// Not a WAL database.
    NoWal,
    /// The WAL file is under the floor. Nothing was done.
    Small,
    /// Every frame is in the database file, so the next writer reuses the WAL.
    Passive,
    /// A reader still needs some frames.
    Pinned,
    /// Waited for readers. The next writer starts at the beginning of the WAL.
    Restarted,
    /// The WAL file is empty.
    Truncated,
    /// A reader or writer did not finish within the wait.
    Busy,
}

/// What this process remembers about a database between passes.
#[derive(Default)]
pub(crate) struct StoreState {
    integrity_checked: bool,
    pinned_passes: u32,
    legacy_noted: bool,
    /// The WAL may hold deleted data, so the next pass cuts it whatever its size.
    truncate_pending: bool,
}

pub(crate) fn with_state<T>(path: &Path, f: impl FnOnce(&mut StoreState) -> T) -> T {
    static STATES: Mutex<BTreeMap<PathBuf, StoreState>> = Mutex::new(BTreeMap::new());
    let mut states = STATES.lock().unwrap_or_else(|e| e.into_inner());
    f(states.entry(path.to_owned()).or_default())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreOutcome {
    Maintained(Checkpoint),
    SkippedMissing,
    Failed { hint: &'static str },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreReport {
    pub id: &'static str,
    pub rel_path: &'static str,
    pub outcome: StoreOutcome,
}

pub(crate) fn hint_for(code: std::ffi::c_int) -> &'static str {
    let err = rusqlite::Error::SqliteFailure(ffi::Error::new(code), None);
    crate::user_facing_errors::database_error(&err)
}

pub(crate) fn cannot_open_hint() -> &'static str {
    hint_for(ffi::SQLITE_CANTOPEN)
}

pub(crate) fn sidecar_path(path: &Path, suffix: &str) -> PathBuf {
    let mut raw = OsString::from(path.as_os_str());
    raw.push(suffix);
    PathBuf::from(raw)
}

pub(crate) fn maintain_with_opener(
    state_dir: &Path,
    rel_path: &str,
    opener: impl FnOnce(&Path, OpenFlags) -> Result<Connection>,
) -> StoreOutcome {
    let refused = StoreOutcome::Failed {
        hint: cannot_open_hint(),
    };
    let failed = |err: rusqlite::Error| StoreOutcome::Failed {
        hint: crate::user_facing_errors::database_error(&err),
    };
    let path = state_dir.join(rel_path);
    if crate::storage::verify_dir_no_reparse(state_dir).is_err() {
        return refused;
    }
    if let Some(parent) = path.parent()
        && parent != state_dir
        && crate::storage::verify_dir_no_reparse(parent).is_err()
    {
        return refused;
    }
    match crate::storage::regular_exists_no_follow(&path) {
        Ok(false) => return StoreOutcome::SkippedMissing,
        Ok(true) => {}
        Err(_) => return refused,
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        if crate::storage::regular_exists_no_follow(&sidecar_path(&path, suffix)).is_err() {
            return refused;
        }
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let mut conn = match opener(&path, flags) {
        Ok(conn) => conn,
        Err(err) => return failed(err),
    };
    let checked = conn
        .busy_timeout(MAINTENANCE_BUSY_TIMEOUT)
        .and_then(|()| conn.pragma_update(None, "trusted_schema", "OFF"))
        .and_then(|()| first_visit_check(&mut conn, &path));
    match checked {
        Ok(Health::Damaged) => {
            let probe = conn.pragma_query_value(None, "schema_version", |r| r.get::<_, i64>(0));
            let not_a_database = probe
                .is_err_and(|e| e.sqlite_error_code() == Some(rusqlite::ErrorCode::NotADatabase));
            StoreOutcome::Failed {
                hint: hint_for(if not_a_database {
                    ffi::SQLITE_NOTADB
                } else {
                    ffi::SQLITE_CORRUPT
                }),
            }
        }
        Ok(Health::Healthy | Health::Unchecked) => {
            maintain(&conn).map_or_else(failed, StoreOutcome::Maintained)
        }
        Err(err) => failed(err),
    }
}

/// Check each database once per daemon run. A damaged one is checked again on every
/// pass and is not written to until it is repaired.
pub(crate) fn first_visit_check(conn: &mut Connection, path: &Path) -> Result<Health> {
    if with_state(path, |state| state.integrity_checked) {
        return Ok(Health::Healthy);
    }
    let health = coach_sqlite::quick_check(conn, QUICK_CHECK_BUDGET)?;
    if health == Health::Unchecked {
        eprintln!(
            "db-maintenance: {} is too large to check within {} ms. Its integrity is unknown.",
            path.display(),
            QUICK_CHECK_BUDGET.as_millis()
        );
    }
    with_state(path, |state| {
        state.integrity_checked = health != Health::Damaged
    });
    Ok(health)
}

// Only the dedicated, single-pass worker installs this. All registered store
// owners call maintain synchronously on that thread. Manual callers stay independent.
thread_local! {
    pub(crate) static RECLAIM_BUDGET: std::cell::OnceCell<crate::resource_telemetry::Background> =
        const { std::cell::OnceCell::new() };
}

/// Run outside a transaction. The caller selects WAL and sets its busy timeout.
pub fn maintain(conn: &Connection) -> Result<Checkpoint> {
    if !conn.is_autocommit() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    conn.pragma_update(Some("main"), "journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES)?;
    RECLAIM_BUDGET.with(|slot| {
        if let Some(budget) = slot.get() {
            let Some(_permit) = budget.acquire() else { return Ok(()) };
            reclaim(conn)
        } else {
            reclaim(conn)
        }
    })?;
    checkpoint(conn)
}

/// Return up to [`RECLAIM_PAGES_PER_PASS`] free pages to the file system. A database
/// created without incremental auto-vacuum cannot do this. Only a full `VACUUM` would
/// change that, and it can renumber rows that other tables point to, so none is run.
pub(crate) fn reclaim(conn: &Connection) -> Result<()> {
    const INCREMENTAL: i64 = 2;
    let number = |name| conn.pragma_query_value(Some("main"), name, |row| row.get::<_, i64>(0));
    let (mode, free) = (number("auto_vacuum")?, number("freelist_count")?);
    if mode != INCREMENTAL {
        let path = Path::new(conn.path().unwrap_or_default());
        if free >= LEGACY_FREE_PAGES_NOTICE
            && !with_state(path, |state| {
                std::mem::replace(&mut state.legacy_noted, true)
            })
        {
            eprintln!(
                "db-maintenance: {} has {free} free pages. It predates incremental vacuum, \
                 so only a manual VACUUM can shrink it.",
                path.display()
            );
        }
        return Ok(());
    }
    if free < RECLAIM_PAGES_PER_PASS {
        return Ok(());
    }
    let run = || {
        // Consume every row: SQLite advances incremental vacuum as the VM is stepped.
        let sql = format!("PRAGMA main.incremental_vacuum({RECLAIM_PAGES_PER_PASS})");
        let mut vacuum = conn.prepare(&sql)?;
        let mut rows = vacuum.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    };
    // A busy store keeps its free pages until the next pass.
    run().or_else(|e| {
        if coach_sqlite::is_busy(&e) {
            Ok(())
        } else {
            Err(e)
        }
    })
}

/// Run one checkpoint. `true` when it did everything its mode promises.
pub(crate) fn run_checkpoint(conn: &Connection, mode: &str) -> Result<bool> {
    conn.query_row(&format!("PRAGMA main.wal_checkpoint({mode})"), [], |row| {
        let (busy, frames, copied): (bool, i64, i64) = (row.get(0)?, row.get(1)?, row.get(2)?);
        Ok(!busy && frames == copied)
    })
}

/// Cut the WAL to zero bytes. If that fails while the cut is `owed`, it stays pending.
pub(crate) fn truncate_wal(conn: &Connection, path: &Path, owed: bool) -> Result<bool> {
    // Cleared first, so a delete that is blocked while this runs is not forgotten.
    let owed = with_state(path, |state| std::mem::take(&mut state.truncate_pending)) || owed;
    let done = run_checkpoint(conn, "TRUNCATE");
    if owed && !matches!(done, Ok(true)) {
        with_state(path, |state| state.truncate_pending = true);
    }
    done
}

/// Remove deleted data from the WAL now, or have the next pass do it if a reader or
/// writer is in the way. Waits no longer than a pass does, so other writers do not fail.
pub(crate) fn truncate_wal_or_defer(conn: &Connection) {
    let path = Path::new(conn.path().unwrap_or_default());
    let run = || {
        let busy_ms: i64 = conn.pragma_query_value(None, "busy_timeout", |row| row.get(0))?;
        conn.busy_timeout(MAINTENANCE_BUSY_TIMEOUT)?;
        let done = truncate_wal(conn, path, true);
        conn.pragma_update(None, "busy_timeout", busy_ms)?;
        done
    };
    if run().is_err() {
        with_state(path, |state| state.truncate_pending = true);
    }
}

#[cfg(test)]
pub(crate) fn truncate_pending(conn: &Connection) -> bool {
    with_state(Path::new(conn.path().unwrap()), |state| {
        state.truncate_pending
    })
}

pub(crate) fn checkpoint(conn: &Connection) -> Result<Checkpoint> {
    let mode: String = conn.pragma_query_value(Some("main"), "journal_mode", |row| row.get(0))?;
    let Some(path) = conn.path().map(Path::new).filter(|_| mode == "wal") else {
        return Ok(Checkpoint::NoWal);
    };
    let wal = sidecar_path(path, "-wal");
    let set_pinned = |passes| with_state(path, |state| state.pinned_passes = passes);
    let cut = || {
        if !truncate_wal(conn, path, false)? {
            return Ok(Checkpoint::Busy);
        }
        set_pinned(0);
        Ok(Checkpoint::Truncated)
    };

    let before = std::fs::metadata(&wal).map_or(0, |meta| meta.len());
    if with_state(path, |state| state.truncate_pending) {
        return cut();
    }
    if before < WAL_FLOOR_BYTES {
        set_pinned(0);
        return Ok(Checkpoint::Small);
    }
    let copied = run_checkpoint(conn, "PASSIVE")?;
    let pinned = if copied {
        0
    } else {
        with_state(path, |state| state.pinned_passes) + 1
    };
    set_pinned(pinned);
    if before <= WAL_STEADY_BYTES {
        if pinned < PINNED_PASSES_LIMIT {
            return Ok(if copied {
                Checkpoint::Passive
            } else {
                Checkpoint::Pinned
            });
        }
        if !run_checkpoint(conn, "RESTART")? {
            return Ok(Checkpoint::Busy);
        }
        set_pinned(0);
        return Ok(Checkpoint::Restarted);
    }
    if before >= WAL_CEILING_BYTES {
        eprintln!(
            "db-maintenance: the WAL of {} reached {} MiB. Cutting it now.",
            path.display(),
            before / (1024 * 1024)
        );
    }
    cut()
}
