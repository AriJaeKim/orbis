//! `schedule-state.sqlite3`: per-schedule notepad rows, monitor baselines and incidents.
//!
//! `schedules.json` stays the authority for which schedules exist. Notepad
//! writes and cascade deletes run under its writer lock, so no row can appear
//! for a schedule that a concurrent delete has already removed.
use super::*;
use crate::sqlite_pool;
use rusqlite::{Connection, ErrorCode, OpenFlags, TransactionBehavior};
use std::collections::BTreeMap;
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

/// Tables whose rows go away with their schedule.
fn job_tables(conn: &Connection) -> rusqlite::Result<Vec<&'static str>> {
    let mut tables = vec!["schedule_notepad", "schedule_monitor_state"];
    if incidents::table_exists(conn)? {
        tables.push(incidents::TABLE);
    }
    Ok(tables)
}

/// Connection of a store that has no file. Unused by file-backed stores.
#[derive(Debug, Default)]
pub(super) struct MemoryState(Mutex<Option<Connection>>);

fn db_error(err: rusqlite::Error) -> ScheduleError {
    ScheduleError::Io(format!(
        "schedule state database: {}",
        crate::user_facing_errors::database_error(&err)
    ))
}

/// How a transaction uses the database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// Changes no row.
    Read,
    /// Changes rows of an existing database.
    Edit,
    /// Like `Edit`, and creates a missing or empty database first.
    Create,
}

impl Access {
    fn flags(self) -> OpenFlags {
        let mode = match self {
            // A read-only connection that closes last would leave the WAL file behind.
            Self::Read | Self::Edit => OpenFlags::SQLITE_OPEN_READ_WRITE,
            Self::Create => OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        };
        mode | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW
    }

    fn behavior(self) -> TransactionBehavior {
        match self {
            Self::Read => TransactionBehavior::Deferred,
            Self::Edit | Self::Create => TransactionBehavior::Immediate,
        }
    }
}

enum StateError {
    /// The database cannot be used: damaged, written by another version, or
    /// not an accessible file. Waiting does not help.
    Unreadable(ScheduleError),
    Failed(ScheduleError),
}

impl From<rusqlite::Error> for StateError {
    fn from(err: rusqlite::Error) -> Self {
        match err.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Failed(db_error(err)),
            _ => Self::Unreadable(db_error(err)),
        }
    }
}

impl From<ScheduleError> for StateError {
    fn from(err: ScheduleError) -> Self {
        Self::Failed(err)
    }
}

impl From<StateError> for ScheduleError {
    fn from(err: StateError) -> Self {
        match err {
            StateError::Unreadable(err) | StateError::Failed(err) => err,
        }
    }
}

fn unreadable<E>(err: E) -> StateError
where
    ScheduleError: From<E>,
{
    StateError::Unreadable(err.into())
}

fn needs_schema(conn: &Connection, access: Access) -> Result<bool, StateError> {
    let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let create = version == 0 && access == Access::Create;
    if version != SCHEMA_VERSION && !create {
        return Err(StateError::Unreadable(ScheduleError::Io(format!(
            "schedule state database has unsupported version {version}"
        ))));
    }
    if !create {
        // A database without its tables is damaged. Fail before the journal switch writes to it.
        conn.prepare("SELECT 1 FROM schedule_notepad, schedule_monitor_state")?;
    }
    Ok(create)
}

fn initialize(conn: &mut Connection, access: Access) -> Result<(), StateError> {
    let create = needs_schema(conn, access)?;
    if access != Access::Read {
        sqlite_pool::enable_wal(conn, BUSY_TIMEOUT)?;
    }
    if create {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Another opener may have initialized or upgraded the file during the WAL switch.
        if needs_schema(&tx, access)? {
            tx.execute_batch(SCHEMA)?;
        }
        tx.commit()?;
    }
    Ok(())
}

/// Open the database next to `schedules.json`. `None` when it is missing or
/// empty and `access` does not create it.
fn open(path: &Path, access: Access) -> Result<Option<Connection>, StateError> {
    static OPENS: OnceLock<crate::concurrency::FileMutationQueue> = OnceLock::new();
    let create = access == Access::Create;
    if let Some(dir) = path.parent() {
        if create {
            crate::storage::ensure_dir_no_reparse(dir).map_err(unreadable)?;
        } else if !dir.exists() {
            return Ok(None);
        }
        crate::storage::verify_dir_no_reparse(dir).map_err(unreadable)?;
    }
    let _guard = OPENS
        .get_or_init(Default::default)
        .lock_file(path)
        .map_err(|_| ScheduleError::Io("schedule state database is busy".into()))?;
    let exists = crate::storage::regular_exists_no_follow(path).map_err(unreadable)?;
    // An empty file holds nothing yet, so only `Create` writes to it.
    if !create && (!exists || std::fs::symlink_metadata(path).map_err(unreadable)?.len() == 0) {
        return Ok(None);
    }
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_owned();
        sidecar.push(suffix);
        crate::storage::regular_exists_no_follow(Path::new(&sidecar)).map_err(unreadable)?;
    }
    let mut conn = Connection::open_with_flags(path, access.flags())?;
    sqlite_pool::configure(&conn, BUSY_TIMEOUT, sqlite_pool::Durability::Full)?;
    initialize(&mut conn, access)?;
    if access == Access::Read {
        conn.pragma_update(None, "query_only", true)?;
    }
    Ok(Some(conn))
}

impl ScheduleStore {
    fn state_db_path(&self) -> Option<PathBuf> {
        self.path
            .as_deref()
            .map(|path| path.with_file_name(STATE_DB_FILE_NAME))
    }

    /// Check both durable copies before a closure can change claim files.
    /// SQLite may be ahead after a state-only write or a restored JSON backup.
    /// This read never replaces the CAS in the IMMEDIATE write transaction.
    pub(super) fn check_writer(&self, snapshot_epoch: u64) -> Result<(), ScheduleError> {
        let epoch = self.fleet_epoch();
        let incoming = epoch.unwrap_or_default();
        let mut current = snapshot_epoch;
        if self.path.is_some() {
            let stored = self.transact(Access::Read, |conn| {
                if conn.table_exists(None, "writer_fence")? {
                    return Ok(sql(crate::backlog::fencing::current(conn))?);
                }
                Ok(0)
            });
            match stored {
                Ok(Some(epoch)) => current = current.max(epoch),
                // Legacy local schedules can operate without the optional notes DB.
                Err(StateError::Unreadable(_)) if epoch.is_none() => {}
                Err(err) => return Err(err.into()),
                Ok(None) => {}
            }
        }
        if incoming < current {
            return Err(ScheduleError::stale_epoch(crate::backlog::StaleFenceEpoch {
                incoming,
                current,
            }));
        }
        Ok(())
    }

    /// Run `f` in one transaction. Returns `None` without calling `f` when no
    /// database exists yet and `access` does not create it.
    pub(super) fn with_state_db<T>(
        &self,
        access: Access,
        f: impl FnOnce(&Connection) -> Result<T, ScheduleError>,
    ) -> Result<Option<T>, ScheduleError> {
        Ok(self.transact(access, |conn| Ok(f(conn)?))?)
    }

    fn transact<T>(
        &self,
        access: Access,
        f: impl FnOnce(&Connection) -> Result<T, StateError>,
    ) -> Result<Option<T>, StateError> {
        let run = |conn: &mut Connection| {
            let tx = conn.transaction_with_behavior(access.behavior())?;
            crate::db_maintenance::store_migration::verify_schema_version(&tx, SCHEMA_VERSION)
                .map_err(rusqlite::Error::from)?;
            if access != Access::Read
                && let Some(stale) = crate::backlog::fencing::advance(&tx, self.fleet_epoch().unwrap_or_default())?
            {
                return Err(StateError::Failed(ScheduleError::stale_epoch(stale)));
            }
            let value = f(&tx)?;
            tx.commit()?;
            Ok(value)
        };
        if let Some(path) = self.state_db_path() {
            return open(&path, access)?.as_mut().map(run).transpose();
        }
        let mut memory = self.memory_state.0.lock().unwrap_or_else(|e| e.into_inner());
        if memory.is_none() {
            if access != Access::Create {
                return Ok(None);
            }
            let mut conn = Connection::open_in_memory()?;
            initialize(&mut conn, access)?;
            *memory = Some(conn);
        }
        memory.as_mut().map(run).transpose()
    }

    /// Delete the rows of schedules that `new` no longer has and the baselines of
    /// monitors it changed, then run `persist`. The rows and the schedules go
    /// together: a failed delete stops `persist`, and a failed `persist` rolls
    /// the delete back.
    ///
    /// An unreadable database must not trap a schedule. Removing one, or its
    /// monitor, goes ahead without it, and [`Self::prune_orphan_state`] drops the
    /// rows if the database is ever repaired. Adding or changing a monitor on an
    /// existing schedule is refused. Creating a schedule does not come here.
    pub(super) fn cascade_state(
        &self,
        old: &BTreeMap<String, ScheduleRecord>,
        new: &BTreeMap<String, ScheduleRecord>,
        persist: impl FnOnce() -> Result<(), ScheduleError>,
    ) -> Result<(), ScheduleError> {
        let removed: Vec<&String> = old.keys().filter(|id| !new.contains_key(*id)).collect();
        let reset: Vec<&ScheduleRecord> = old
            .iter()
            .filter_map(|(id, old)| new.get(id).filter(|new| new.monitor != old.monitor))
            .collect();
        let changes = incidents::changes(old, new);
        let fenced = self.fleet_epoch().is_some();
        if !fenced && removed.is_empty() && reset.is_empty() {
            return self.persist_with_incidents(&changes, persist);
        }
        let mut persist = Some(persist);
        // Fleet writes must never fall through the local best-effort path.
        let access = if fenced { Access::Create } else { Access::Edit };
        let cascaded = self.transact(access, |conn| {
            if fenced {
                incidents::apply(conn, &changes)?;
            }
            for table in job_tables(conn)? {
                let mut delete = conn.prepare(&format!("DELETE FROM {table} WHERE job_id = ?1"))?;
                for id in &removed {
                    delete.execute([id.as_str()])?;
                }
            }
            let mut delete = conn.prepare("DELETE FROM schedule_monitor_state WHERE job_id = ?1")?;
            for record in &reset {
                delete.execute([record.id.as_str()])?;
            }
            Ok(persist.take().map_or(Ok(()), |persist| persist())?)
        });
        if fenced {
            cascaded?;
            return Ok(());
        }
        match cascaded {
            Ok(_) => {}
            Err(StateError::Unreadable(err))
                if persist.is_some() && reset.iter().all(|record| record.monitor.is_none()) =>
            {
                eprintln!("warning: schedule notes and monitor rows were left behind: {err}");
            }
            Err(err) => return Err(err.into()),
        }
        // Still there when no database was changed.
        persist.take().map_or(Ok(()), |persist| persist())?;
        self.persist_with_incidents(&changes, || Ok(()))
    }

    /// Record the incidents `changes` open or resolve, together with `persist`.
    ///
    /// Losing a run's outcome is worse than losing an incident, so a database that
    /// cannot take the rows is a warning and `persist` runs without it.
    fn persist_with_incidents(
        &self,
        changes: &[incidents::Change],
        persist: impl FnOnce() -> Result<(), ScheduleError>,
    ) -> Result<(), ScheduleError> {
        if changes.is_empty() {
            return persist();
        }
        let create = changes.iter().any(incidents::Change::opens);
        let mut persist = Some(persist);
        let mut persisted = false;
        let recorded = self.transact(if create { Access::Create } else { Access::Edit }, |conn| {
            incidents::apply(conn, changes)?;
            if let Some(persist) = persist.take() {
                persist()?;
            }
            persisted = true;
            Ok(())
        });
        match recorded {
            Err(StateError::Failed(err)) if err.stale_fence_epoch().is_some() => return Err(err),
            Err(err) if persisted || persist.is_some() => {
                let err = ScheduleError::from(err);
                eprintln!("warning: schedule incidents were not recorded: {err}");
            }
            Err(err) => return Err(err.into()),
            Ok(_) => {}
        }
        persist.take().map_or(Ok(()), |persist| persist())
    }

    /// Reconcile `schedule-state.sqlite3` against `schedules.json` on open,
    /// removing rows whose schedule no longer exists and monitor baselines whose
    /// schedule has no monitor or a different one. A missing `schedules.json` says
    /// nothing about which schedules exist, so nothing is removed then.
    pub(super) fn prune_orphan_state(&self) -> Result<(), ScheduleError> {
        let (Some(path), Some(db_path)) = (self.path.as_deref(), self.state_db_path()) else {
            return Ok(());
        };
        if db_path.parent().is_some_and(|dir| !dir.exists())
            || !crate::storage::regular_exists_no_follow(&db_path)?
        {
            return Ok(());
        }
        self.mutate_and_persist(|live| {
            if !crate::storage::regular_exists_no_follow(path)? {
                return Ok((false, ()));
            }
            self.with_state_db(Access::Edit, |conn| {
                for table in sql(job_tables(conn))? {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reader_that_closes_last_removes_the_wal_file() {
        let dir = crate::storage::tests::TempDir::new("schedule-state-wal");
        let path = dir.path().join(STATE_DB_FILE_NAME);
        let open = |access| open(&path, access).ok().flatten().unwrap();
        let writer = open(Access::Create);
        let reader = open(Access::Read);
        assert!(reader.execute("DELETE FROM schedule_notepad", []).is_err());
        let wal = path.with_file_name(format!("{STATE_DB_FILE_NAME}-wal"));
        assert!(wal.exists());
        drop(writer);
        drop(reader);
        assert!(!wal.exists());
    }
}
