//! SQLite rows behind [`super::ProviderOutages`]. Every update compares the row version it read.
use crate::provider_outage_budget::{Breaker, Budget};
use crate::{rag_sqlite, storage};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use std::{path::{Path, PathBuf}, time::Duration};

const DATABASE: &str = "provider-outages.sqlite3";
/// Tries for one compare-and-swap before the caller has to fail closed.
pub(super) const CAS_MAX_TRIES: usize = 4;
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS outage_budgets (
    scope_id TEXT PRIMARY KEY NOT NULL, owner_kind TEXT NOT NULL, owner_id TEXT NOT NULL,
    route TEXT NOT NULL, first_failure_at_ms INTEGER NOT NULL,
    attempts_used INTEGER NOT NULL CHECK(attempts_used >= 0), next_attempt_at_ms INTEGER,
    parked INTEGER NOT NULL CHECK(parked IN (0,1)), deadline_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL, version INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS route_breakers (
    route TEXT PRIMARY KEY NOT NULL, failures INTEGER NOT NULL CHECK(failures >= 0),
    open_until_ms INTEGER, probe_until_ms INTEGER, last_failure_at_ms INTEGER NOT NULL,
    version INTEGER NOT NULL
) STRICT;
CREATE TABLE IF NOT EXISTS held_prompts (
    thread_id TEXT PRIMARY KEY NOT NULL, class TEXT NOT NULL, payload TEXT NOT NULL,
    due_at_ms INTEGER NOT NULL, version INTEGER NOT NULL
) STRICT;";
const BUDGET_COLUMNS: &str = "scope_id, owner_kind, owner_id, route, first_failure_at_ms,
    attempts_used, next_attempt_at_ms, parked, deadline_at_ms, updated_at_ms, version";
const BREAKER_COLUMNS: &str =
    "route, failures, open_until_ms, probe_until_ms, last_failure_at_ms, version";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Error {
    /// Other writers won every try.
    Contended,
    /// The persisted row for this scope cannot be decoded.
    Corrupt,
    Unavailable,
}
type Result<T> = std::result::Result<T, Error>;

impl From<rusqlite::Error> for Error {
    fn from(err: rusqlite::Error) -> Self {
        match err {
            rusqlite::Error::SqliteFailure(ffi, _)
                if ffi.code == rusqlite::ErrorCode::DatabaseCorrupt =>
            {
                Self::Corrupt
            }
            _ => Self::Unavailable,
        }
    }
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Unavailable
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct BudgetRow {
    pub(super) scope_id: String,
    pub(super) owner_kind: String,
    pub(super) owner_id: String,
    pub(super) route: String,
    pub(super) budget: Budget,
    pub(super) updated_at_ms: i64,
}

#[derive(Debug, Default)]
pub(super) struct Loaded {
    pub(super) budgets: Vec<BudgetRow>,
    pub(super) breakers: Vec<(String, Breaker)>,
    /// Thread id and payload.
    pub(super) held: Vec<(String, String)>,
    pub(super) skipped_budgets: usize,
    pub(super) corrupt_scopes: std::collections::BTreeSet<String>,
}

fn budget_row(row: &Row<'_>) -> rusqlite::Result<(BudgetRow, i64)> {
    Ok((
        BudgetRow {
            scope_id: row.get(0)?,
            owner_kind: row.get(1)?,
            owner_id: row.get(2)?,
            route: row.get(3)?,
            budget: Budget {
                first_failure_at_ms: row.get(4)?,
                attempts_used: row.get(5)?,
                next_attempt_at_ms: row.get(6)?,
                parked: row.get(7)?,
                deadline_at_ms: row.get(8)?,
            },
            updated_at_ms: row.get(9)?,
        },
        row.get(10)?,
    ))
}

fn breaker_row(row: &Row<'_>) -> rusqlite::Result<(String, Breaker, i64)> {
    Ok((
        row.get(0)?,
        Breaker {
            failures: row.get(1)?,
            open_until_ms: row.get(2)?,
            probe_until_ms: row.get(3)?,
            last_failure_at_ms: row.get(4)?,
        },
        row.get(5)?,
    ))
}

#[derive(Debug)]
pub(super) struct Store(PathBuf);

impl Store {
    pub(super) fn new(state: &Path) -> Self {
        Self(state.join(DATABASE))
    }

    /// `None` when the database does not exist and `create` is false.
    fn open(&self, create: bool) -> Result<Option<Connection>> {
        let dir = self.0.parent().ok_or(Error::Unavailable)?;
        if create {
            storage::ensure_dir_no_reparse(dir)?;
        }
        storage::verify_dir_no_reparse(dir)?;
        if !storage::regular_exists_no_follow(&self.0)? && !create {
            return Ok(None);
        }
        if !rag_sqlite::validate_sidecars_no_reparse(&self.0) {
            return Err(Error::Unavailable);
        }
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        if create {
            flags |= OpenFlags::SQLITE_OPEN_CREATE;
        }
        let db = Connection::open_with_flags(&self.0, flags)?;
        db.busy_timeout(Duration::from_millis(rag_sqlite::SQLITE_BUSY_TIMEOUT_MS))?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.execute_batch("PRAGMA secure_delete=ON; PRAGMA temp_store=MEMORY;")?;
        db.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
        if create {
            db.pragma_update(None, "journal_mode", "WAL")?;
            db.execute_batch(SCHEMA)?;
        } else if !db.table_exists(None, "held_prompts")? {
            return Ok(None);
        }
        Ok(Some(db))
    }

    fn create(&self) -> Result<Connection> {
        self.open(true)?.ok_or(Error::Unavailable)
    }

    /// Read everything kept, after dropping budgets last touched before `expired_before_ms`.
    pub(super) fn load(&self, expired_before_ms: i64) -> Result<Loaded> {
        let Some(db) = self.open(false)? else {
            return Ok(Loaded::default());
        };
        db.execute("DELETE FROM outage_budgets WHERE updated_at_ms < ?1", [expired_before_ms])?;
        let mut budgets = Vec::new();
        let mut skipped_budgets = 0usize;
        let mut corrupt_scopes = std::collections::BTreeSet::new();
        let mut stmt = db.prepare(&format!("SELECT {BUDGET_COLUMNS} FROM outage_budgets"))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            match budget_row(row) {
                Ok((budget, _)) => budgets.push(budget),
                Err(_) => {
                    skipped_budgets += 1;
                    if let Ok(scope_id) = row.get::<_, String>(0) {
                        corrupt_scopes.insert(scope_id);
                    }
                }
            }
        }
        if skipped_budgets > 0 {
            eprintln!(
                "warning: skipped {skipped_budgets} undecodable provider outage budget row(s)"
            );
        }
        let breakers = db
            .prepare(&format!("SELECT {BREAKER_COLUMNS} FROM route_breakers"))?
            .query_map([], |row| breaker_row(row).map(|(route, breaker, _)| (route, breaker)))?
            .collect::<rusqlite::Result<_>>()?;
        let held = db
            .prepare("SELECT thread_id, payload FROM held_prompts ORDER BY due_at_ms")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Loaded { budgets, breakers, held, skipped_budgets, corrupt_scopes })
    }

    /// Replace the budget of `scope_id` with what `update` makes of the stored one.
    pub(super) fn update_budget(
        &self,
        scope_id: &str,
        mut update: impl FnMut(Option<&Budget>) -> BudgetRow,
    ) -> Result<BudgetRow> {
        let db = self.create()?;
        for _ in 0..CAS_MAX_TRIES {
            let stored = match db
                .query_row(
                    &format!("SELECT {BUDGET_COLUMNS} FROM outage_budgets WHERE scope_id = ?1"),
                    [scope_id],
                    |row| Ok(budget_row(row)),
                )
                .optional()?
            {
                None => None,
                Some(Ok(row)) => Some(row),
                Some(Err(_)) => return Err(Error::Corrupt),
            };
            let row = update(stored.as_ref().map(|(row, _)| &row.budget));
            let budget = &row.budget;
            let changed = match stored {
                Some((_, version)) => db.execute(
                    "UPDATE outage_budgets SET attempts_used = ?3, next_attempt_at_ms = ?4,
                     parked = ?5, updated_at_ms = ?6, version = version + 1
                     WHERE scope_id = ?1 AND version = ?2",
                    params![scope_id, version, budget.attempts_used, budget.next_attempt_at_ms,
                        budget.parked, row.updated_at_ms],
                )?,
                None => db.execute(
                    &format!("INSERT INTO outage_budgets ({BUDGET_COLUMNS})
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,1) ON CONFLICT DO NOTHING"),
                    params![scope_id, row.owner_kind, row.owner_id, row.route,
                        budget.first_failure_at_ms, budget.attempts_used, budget.next_attempt_at_ms,
                        budget.parked, budget.deadline_at_ms, row.updated_at_ms],
                )?,
            };
            if changed == 1 {
                return Ok(row);
            }
        }
        Err(Error::Contended)
    }

    /// Replace the breaker of `route`. `update` returns `None` to leave it as it is.
    /// Returns the breaker now stored.
    pub(super) fn update_breaker(
        &self,
        route: &str,
        mut update: impl FnMut(Option<&Breaker>) -> Option<Breaker>,
    ) -> Result<Option<Breaker>> {
        let db = self.create()?;
        for _ in 0..CAS_MAX_TRIES {
            let stored = db
                .query_row(
                    &format!("SELECT {BREAKER_COLUMNS} FROM route_breakers WHERE route = ?1"),
                    [route],
                    breaker_row,
                )
                .optional()?;
            let Some(next) = update(stored.as_ref().map(|(_, breaker, _)| breaker)) else {
                return Ok(stored.map(|(_, breaker, _)| breaker));
            };
            let changed = match stored {
                Some((_, _, version)) => db.execute(
                    "UPDATE route_breakers SET failures = ?3, open_until_ms = ?4,
                     probe_until_ms = ?5, last_failure_at_ms = ?6, version = version + 1
                     WHERE route = ?1 AND version = ?2",
                    params![route, version, next.failures, next.open_until_ms,
                        next.probe_until_ms, next.last_failure_at_ms],
                )?,
                None => db.execute(
                    &format!("INSERT INTO route_breakers ({BREAKER_COLUMNS})
                     VALUES (?1,?2,?3,?4,?5,1) ON CONFLICT DO NOTHING"),
                    params![route, next.failures, next.open_until_ms, next.probe_until_ms,
                        next.last_failure_at_ms],
                )?,
            };
            if changed == 1 {
                return Ok(Some(next));
            }
        }
        Err(Error::Contended)
    }

    pub(super) fn delete_breaker(&self, route: &str) -> Result<()> {
        if let Some(db) = self.open(false)? {
            db.execute("DELETE FROM route_breakers WHERE route = ?1", [route])?;
        }
        Ok(())
    }

    pub(super) fn delete_budgets(&self, owner_kind: &str, owner_id: &str) -> Result<()> {
        if let Some(db) = self.open(false)? {
            db.execute(
                "DELETE FROM outage_budgets WHERE owner_kind = ?1 AND owner_id = ?2",
                [owner_kind, owner_id],
            )?;
        }
        Ok(())
    }

    pub(super) fn save_held(
        &self,
        thread_id: &str,
        class: &str,
        payload: &str,
        due_at_ms: i64,
    ) -> Result<()> {
        self.create()?.execute(
            "INSERT INTO held_prompts (thread_id, class, payload, due_at_ms, version)
             VALUES (?1,?2,?3,?4,1) ON CONFLICT(thread_id) DO UPDATE SET class = excluded.class,
             payload = excluded.payload, due_at_ms = excluded.due_at_ms, version = version + 1",
            params![thread_id, class, payload, due_at_ms],
        )?;
        Ok(())
    }

    /// `true` when this call removed the row. Only one taker can get `true`.
    pub(super) fn delete_held(&self, thread_id: &str) -> Result<bool> {
        match self.open(false)? {
            Some(db) => {
                Ok(db.execute("DELETE FROM held_prompts WHERE thread_id = ?1", [thread_id])? == 1)
            }
            None => Ok(false),
        }
    }
}

pub(crate) fn maintain_store(dir: &Path) -> crate::db_maintenance::StoreOutcome {
    crate::db_maintenance::maintain_with_opener(dir, DATABASE, |path, flags| {
        Connection::open_with_flags(path, flags)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_outage_budget::{breaker_failed, charge};

    const NOW: i64 = 1_792_411_200_000;

    #[test]
    fn deleted_rows_leave_no_bytes_on_disk() {
        const CANARY: &str = "canary-held-prompt-5d1f0c";
        let dir = std::env::temp_dir().join(format!("fw-outage-{}", getrandom::u64().unwrap()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Store::new(&dir);
        let copies = || -> usize {
            ["", "-wal", "-journal"]
                .iter()
                .filter_map(|suffix| std::fs::read(dir.join(format!("{DATABASE}{suffix}"))).ok())
                .map(|bytes| {
                    bytes
                        .windows(CANARY.len())
                        .filter(|window| *window == CANARY.as_bytes())
                        .count()
                })
                .sum()
        };
        // Closing the only connection checkpoints the WAL into the database file.
        let db = store.create().unwrap();
        db.execute_batch("CREATE TABLE canary(value TEXT)").unwrap();
        for index in 0..100 {
            db.execute(
                "INSERT INTO canary VALUES(?1)",
                [format!("{CANARY}-{index}")],
            )
            .unwrap();
        }
        drop(db);
        assert_eq!(copies(), 100);
        let db = store.create().unwrap();
        db.execute("DELETE FROM canary", []).unwrap();
        drop(db);
        assert_eq!(copies(), 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn row(budget: Budget) -> BudgetRow {
        BudgetRow {
            scope_id: "s".into(), owner_kind: "thread".into(), owner_id: "t".into(),
            route: "claude|m".into(), budget, updated_at_ms: NOW,
        }
    }

    #[test]
    fn reading_a_missing_database_never_creates_it() {
        let dir = storage::tests::temp_root("outage-missing");
        let store = Store::new(&dir);
        assert!(store.load(0).unwrap().budgets.is_empty());
        assert!(!store.delete_held("t").unwrap());
        assert!(!dir.join(DATABASE).exists());
    }

    #[test]
    fn a_lost_update_is_recomputed_from_the_winning_row() {
        let dir = storage::tests::temp_root("outage-cas");
        let (one, two) = (Store::new(&dir), Store::new(&dir));
        let next = |old: Option<&Budget>| row(charge(old, "s", None, 3_600_000, NOW));
        let mut interfered = false;
        let saved = one
            .update_budget("s", |old| {
                if !std::mem::replace(&mut interfered, true) {
                    two.update_budget("s", next).unwrap();
                }
                next(old)
            })
            .unwrap();
        assert_eq!(saved.budget.attempts_used, 2);
        assert_eq!(one.load(0).unwrap().budgets, [saved]);
    }

    #[test]
    fn endless_contention_is_reported() {
        let dir = storage::tests::temp_root("outage-contended");
        let (one, two) = (Store::new(&dir), Store::new(&dir));
        let mut tries = 0;
        let result = one.update_breaker("r", |old| {
            tries += 1;
            two.update_breaker("r", |old| Some(breaker_failed(old, NOW))).unwrap();
            Some(breaker_failed(old, NOW))
        });
        assert_eq!((result, tries), (Err(Error::Contended), CAS_MAX_TRIES));
    }

    #[test]
    fn held_rows_survive_reopening_and_are_taken_once() {
        let dir = storage::tests::temp_root("outage-held");
        Store::new(&dir).save_held("t", "provider_outage", "{}", NOW).unwrap();
        Store::new(&dir).save_held("t", "provider_outage", "{\"a\":1}", NOW).unwrap();
        let store = Store::new(&dir);
        assert_eq!(store.load(0).unwrap().held, [("t".to_owned(), "{\"a\":1}".to_owned())]);
        assert!(store.delete_held("t").unwrap());
        assert!(!store.delete_held("t").unwrap());
    }

    #[test]
    fn tables_are_strict_and_wal_is_on() {
        let dir = storage::tests::temp_root("outage-strict");
        let db = Store::new(&dir).create().unwrap();
        let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        let outcome = maintain_store(&dir);
        assert!(matches!(outcome, crate::db_maintenance::StoreOutcome::Maintained(_)));
        assert!(db.execute(
            "INSERT INTO held_prompts VALUES ('t','c','p','not a number',1)", [],
        ).is_err());
    }
}
