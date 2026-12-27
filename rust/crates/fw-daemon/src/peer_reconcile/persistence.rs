//! Commit the clock and just the changed winners in one durable transaction.
use super::*;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::Path;

pub(crate) fn database() -> &'static str {
    crate::store_registry::active_stores()
        .find(|s| s.id == "peer_reconciliation")
        .expect("replica store must be registered")
        .rel_path
}

pub(crate) fn maintain_store(dir: &Path) -> crate::ports::maintenance::StoreOutcome {
    crate::ports::maintenance::maintain_with_opener(dir, database(), fw_core::coach_sqlite::open)
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let db =
        fw_core::coach_sqlite::open(path, OpenFlags::default() | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    // The persisted big-endian suffix is the exact LWW version (HLC including
    // replica, then value). Expose it without duplicating state or rewriting
    // legacy winners. Origin is an opaque tie-breaker, never authorization.
    db.execute_batch("PRAGMA trusted_schema=OFF;
        PRAGMA synchronous=FULL;
        CREATE TABLE IF NOT EXISTS state (scope BLOB PRIMARY KEY, clock BLOB NOT NULL);
        CREATE TABLE IF NOT EXISTS winners (scope BLOB NOT NULL, id BLOB NOT NULL, winner BLOB NOT NULL, local INTEGER, PRIMARY KEY(scope,id)) WITHOUT ROWID;
        CREATE VIEW IF NOT EXISTS winner_metadata AS
            SELECT scope, id, substr(winner,17,13) AS version,
                   substr(winner,17,12) AS hlc, substr(winner,27,2) AS origin
            FROM winners WHERE typeof(winner)='blob' AND length(winner)=29;")?;
    Ok(db)
}

impl View {
    pub(crate) fn load(path: &Path, scope: &[u8; 32], origin: &str) -> Result<Self, Error> {
        let db = open(path).map_err(|_| Error::Storage)?;
        let tx = db.unchecked_transaction().map_err(|_| Error::Storage)?;
        let clock: Option<Vec<u8>> = tx
            .query_row("SELECT clock FROM state WHERE scope=?1", [scope], |r| {
                r.get(0)
            })
            .optional()
            .map_err(|_| Error::Storage)?;
        let mut saved = Saved::default();
        if let Some(bytes) = &clock {
            saved.clock = serde_json::from_slice(bytes).map_err(|_| Error::Storage)?;
        }
        let mut stmt = tx
            .prepare("SELECT id,winner,local FROM winners WHERE scope=?1")
            .map_err(|_| Error::Storage)?;
        let mut rows = stmt.query([scope]).map_err(|_| Error::Storage)?;
        while let Some(row) = rows.next().map_err(|_| Error::Storage)? {
            let r: Record = row.get(1).map_err(|_| Error::Storage)?;
            let id: [u8; 16] = row.get(0).map_err(|_| Error::Storage)?;
            if clock.is_none() || saved.winners.len() >= MAX_RECORDS || id != r[..16] {
                return Err(Error::Storage);
            }
            saved.winners.push(r);
            if let Some(value) = row.get::<_, Option<u8>>(2).map_err(|_| Error::Storage)? {
                saved.local.insert(key(&r), value);
            }
        }
        Self::restore(saved, origin)
    }

    pub(crate) fn persist(&mut self, path: &Path, scope: &[u8; 32]) -> rusqlite::Result<()> {
        let mut db = open(path)?;
        let tx = db.transaction()?;
        let clock = serde_json::to_vec(&self.replica.clock)
            .map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
        tx.execute(
            "INSERT OR REPLACE INTO state VALUES (?1,?2)",
            params![scope, clock],
        )?;
        {
            let mut put = tx.prepare("INSERT OR REPLACE INTO winners VALUES (?1,?2,?3,?4)")?;
            for id in &self.replica.pending {
                put.execute(params![
                    scope,
                    id.to_be_bytes(),
                    self.replica.records[id],
                    self.local.get(id)
                ])?;
            }
        }
        tx.commit()?;
        self.replica.pending.clear();
        Ok(())
    }
}
