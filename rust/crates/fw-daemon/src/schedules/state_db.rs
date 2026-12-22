//! `schedule-state.sqlite3`: per-schedule notepad rows and monitor baselines.
//!
//! `schedules.json` stays the authority for which schedules exist. Notepad
//! writes and cascade deletes run under its writer lock, so no row can appear
//! for a schedule that a concurrent delete has already removed.
use super::*;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const STATE_DB_FILE_NAME: &str = "schedule-state.sqlite3";
const BUSY_TIMEOUT: Duration = Duration::from_secs(2);
const SCHEMA_VERSION: i64 = 1;
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS schedule_notepad (
    job_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (job_id, key)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS schedule_monitor_state (
    job_id TEXT PRIMARY KEY,
    config_sha256 TEXT NOT NULL,
    output_sha256 TEXT NOT NULL,
    excerpt TEXT NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;
PRAGMA user_version = 1;
";
const JOB_TABLES: [&str; 2] = ["schedule_notepad", "schedule_monitor_state"];

/// Connection of a store that has no file. Unused by file-backed stores.
#[derive(Debug, Default)]
pub(super) struct MemoryState(Mutex<Option<Connection>>);

fn db_error(err: rusqlite::Error) -> ScheduleError {
    ScheduleError::Io(format!(
        "schedule state database: {}",
        crate::user_facing_errors::database_error(&err)
    ))
}

fn initialize(conn: &Connection) -> Result<(), ScheduleError> {
    let version: i64 = conn
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(db_error)?;
    match version {
        SCHEMA_VERSION => Ok(()),
        0 => conn
            .execute_batch(&format!("BEGIN IMMEDIATE;{SCHEMA}COMMIT;"))
            .map_err(db_error),
        newer => Err(ScheduleError::Io(format!(
            "schedule state database has unsupported version {newer}"
        ))),
    }
}

/// Open the database next to `schedules.json`. `None` when it does not exist
/// and `create` is false, so reads never create a file.
fn open(path: &Path, create: bool) -> Result<Option<Connection>, ScheduleError> {
    static OPENS: OnceLock<crate::concurrency::FileMutationQueue> = OnceLock::new();
    if let Some(dir) = path.parent() {
        if create {
            crate::storage::ensure_dir_no_reparse(dir)?;
        } else if !dir.exists() {
            return Ok(None);
        }
        crate::storage::verify_dir_no_reparse(dir)?;
    }
    if !crate::storage::regular_exists_no_follow(path)? && !create {
        return Ok(None);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        crate::storage::regular_exists_no_follow(Path::new(&sidecar))?;
    }
    let _guard = OPENS
        .get_or_init(Default::default)
        .lock_file(path)
        .map_err(|_| ScheduleError::Io("schedule state database is busy".into()))?;
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(db_error)?;
    conn.busy_timeout(BUSY_TIMEOUT).map_err(db_error)?;
    initialize(&conn)?;
    Ok(Some(conn))
}

impl ScheduleStore {
    fn state_db_path(&self) -> Option<PathBuf> {
        self.path
            .as_deref()
            .map(|path| path.with_file_name(STATE_DB_FILE_NAME))
    }

    /// Run `f` in one transaction. Returns `None` without calling `f` when no
    /// database exists yet and `create` is false.
    pub(super) fn with_state_db<T>(
        &self,
        create: bool,
        f: impl FnOnce(&Connection) -> Result<T, ScheduleError>,
    ) -> Result<Option<T>, ScheduleError> {
        fn run<T>(
            conn: &mut Connection,
            f: impl FnOnce(&Connection) -> Result<T, ScheduleError>,
        ) -> Result<T, ScheduleError> {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(db_error)?;
            let value = f(&tx)?;
            tx.commit().map_err(db_error)?;
            Ok(value)
        }
        if let Some(path) = self.state_db_path() {
            return open(&path, create)?
                .map(|mut conn| run(&mut conn, f))
                .transpose();
        }
        let mut memory = self.memory_state.0.lock().unwrap_or_else(|e| e.into_inner());
        if memory.is_none() {
            if !create {
                return Ok(None);
            }
            let conn = Connection::open_in_memory().map_err(db_error)?;
            initialize(&conn)?;
            *memory = Some(conn);
        }
        memory.as_mut().map(|conn| run(conn, f)).transpose()
    }

    /// Delete every row owned by `removed` and clear monitor baselines for
    /// `reset_monitors`, then run `persist`. The rows and the schedules go
    /// together: a failed delete stops `persist`, and a failed `persist` rolls
    /// the delete back.
    pub(super) fn cascade_state<'a>(
        &self,
        removed: impl Iterator<Item = &'a String>,
        reset_monitors: impl Iterator<Item = &'a String>,
        persist: impl FnOnce() -> Result<(), ScheduleError>,
    ) -> Result<(), ScheduleError> {
        let removed: Vec<&String> = removed.collect();
        let reset_monitors: Vec<&String> = reset_monitors.collect();
        if removed.is_empty() && reset_monitors.is_empty() {
            return persist();
        }
        let mut persist = Some(persist);
        self.with_state_db(false, |conn| {
            if !removed.is_empty() {
                for table in JOB_TABLES {
                    let mut statement = conn
                        .prepare(&format!("DELETE FROM {table} WHERE job_id = ?1"))
                        .map_err(db_error)?;
                    for id in &removed {
                        statement.execute([id.as_str()]).map_err(db_error)?;
                    }
                }
            }
            if !reset_monitors.is_empty() {
                let mut statement = conn
                    .prepare("DELETE FROM schedule_monitor_state WHERE job_id = ?1")
                    .map_err(db_error)?;
                for id in &reset_monitors {
                    statement.execute([id.as_str()]).map_err(db_error)?;
                }
            }
            persist.take().map_or(Ok(()), |persist| persist())
        })?;
        // No database, so there was nothing to cascade.
        persist.take().map_or(Ok(()), |persist| persist())
    }

    /// Reconcile `schedule-state.sqlite3` against `schedules.json` on open,
    /// removing rows whose schedule no longer exists and monitor baselines whose
    /// schedule has no monitor or a different one.
    pub(super) fn prune_orphan_state(&self) -> Result<(), ScheduleError> {
        let Some(db_path) = self.state_db_path() else {
            return Ok(());
        };
        if db_path.parent().is_some_and(|dir| !dir.exists())
            || !crate::storage::regular_exists_no_follow(&db_path)?
        {
            return Ok(());
        }
        self.mutate_and_persist(|live| {
            self.with_state_db(false, |conn| {
                for table in JOB_TABLES {
                    let mut select =
                        sql(conn.prepare(&format!("SELECT DISTINCT job_id FROM {table}")))?;
                    let ids: Vec<String> = sql(select
                        .query_map([], |row| row.get(0))
                        .and_then(Iterator::collect))?;
                    let orphans: Vec<&str> = ids
                        .iter()
                        .map(String::as_str)
                        .filter(|id| !live.contains_key(*id))
                        .collect();
                    if !orphans.is_empty() {
                        let mut delete =
                            sql(conn.prepare(&format!("DELETE FROM {table} WHERE job_id = ?1")))?;
                        for id in orphans {
                            sql(delete.execute([id]))?;
                        }
                    }
                }
                let mut select =
                    sql(conn.prepare("SELECT job_id, config_sha256 FROM schedule_monitor_state"))?;
                let baselines: Vec<(String, String)> = sql(select
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .and_then(Iterator::collect))?;
                for (id, config_sha256) in baselines {
                    let current = live
                        .get(&id)
                        .and_then(|record| record.monitor.as_ref())
                        .is_some_and(|monitor| monitor.fingerprint() == config_sha256);
                    if !current {
                        sql(conn.execute(
                            "DELETE FROM schedule_monitor_state WHERE job_id = ?1",
                            [&id],
                        ))?;
                    }
                }
                Ok(())
            })?;
            Ok((false, ()))
        })
    }
}

pub(super) fn sql<T>(result: rusqlite::Result<T>) -> Result<T, ScheduleError> {
    result.map_err(db_error)
}

pub(crate) fn maintain_store(dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(dir, STATE_DB_FILE_NAME, |path, flags| {
        Connection::open_with_flags(path, flags)
    })
}
