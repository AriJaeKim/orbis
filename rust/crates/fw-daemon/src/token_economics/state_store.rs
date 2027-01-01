//! Versioned WAL stores for v0.9 snapshots. The original bytes and digest
//! never change. The live copy is separately checked on every load.
//! Owners hold their existing sidecar lock across read, change and export.
use crate::{
    sqlite_pool::{self, Durability, MIN_BUSY_TIMEOUT},
    storage,
    store_migration::{MigrationError, verify_schema_version},
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{io, path::Path};

const VERSION: i64 = 1;
pub(crate) type Result<T> = std::result::Result<T, MigrationError>;

pub(crate) fn open(path: &Path, flags: OpenFlags) -> rusqlite::Result<Connection> {
    let conn = fw_core::coach_sqlite::open(path, flags)?;
    sqlite_pool::configure_connection(&conn, MIN_BUSY_TIMEOUT, Durability::Full, VERSION)?;
    conn.pragma_update(None, "cache_size", -sqlite_pool::SNAPSHOT_KIB)?;
    Ok(conn)
}

pub(crate) fn transaction<T>(
    path: &Path,
    operation: impl FnOnce(&Connection, bool) -> Result<T>,
) -> io::Result<T> {
    fn run<T>(path: &Path, operation: impl FnOnce(&Connection, bool) -> Result<T>) -> Result<T> {
        storage::verify_parent_no_reparse(path)?;
        let mut conn = open(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
        )?;
        sqlite_pool::enable_wal(&conn, MIN_BUSY_TIMEOUT)?;
        let tx = sqlite_pool::write_transaction(&mut conn, VERSION)?;
        let fresh = verify_schema_version(&tx, VERSION)? == 0;
        if fresh {
            tx.execute_batch(
                "CREATE TABLE original(id TEXT PRIMARY KEY, body BLOB NOT NULL, digest BLOB NOT NULL) STRICT;
                 CREATE TABLE live(id TEXT PRIMARY KEY, body BLOB NOT NULL, digest BLOB NOT NULL) STRICT;
                 CREATE TABLE pending(id TEXT PRIMARY KEY, digest BLOB NOT NULL) STRICT;",
            )?;
        }
        let value = operation(&tx, fresh)?;
        if fresh {
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        tx.commit()?;
        Ok(value)
    }
    run(path, operation).map_err(|err| match err {
        MigrationError::Io(err) => err,
        other => io::Error::other(other),
    })
}

/// Compare the rollback export in bounded chunks. Keep exact original bytes
/// for imports and strict JSON decoding, but never allocate a second copy of a
/// matching SQLite snapshot. Check the stream as well as the initial size.
pub(crate) fn export<'a>(
    path: &Path,
    limit: usize,
    saved: Option<&'a [u8]>,
) -> io::Result<std::borrow::Cow<'a, [u8]>> {
    let (file, meta) = storage::regular(path, std::fs::OpenOptions::new().read(true))?;
    if meta.len() > limit as u64 {
        return Err(storage::invalid("file exceeds size limit"));
    }
    compare(file, limit, saved)
}

fn compare(
    mut reader: impl io::Read,
    limit: usize,
    saved: Option<&[u8]>,
) -> io::Result<std::borrow::Cow<'_, [u8]>> {
    use std::borrow::Cow;
    let mut buf = [0; 16384];
    let mut offset = 0;
    let mut changed = None;
    loop {
        let take = buf.len().min((limit - offset).saturating_add(1));
        let n = match reader.read(&mut buf[..take]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        if n == 0 {
            break;
        }
        if n > limit - offset {
            return Err(storage::invalid("file exceeds size limit"));
        }
        if changed.is_some() || saved.and_then(|s| s.get(offset..offset + n)) != Some(&buf[..n]) {
            changed
                .get_or_insert_with(|| saved.unwrap_or_default()[..offset].to_vec())
                .extend_from_slice(&buf[..n]);
        }
        offset += n;
    }
    Ok(match changed {
        Some(bytes) => Cow::Owned(bytes),
        None => Cow::Borrowed(&saved.unwrap_or_default()[..offset]),
    })
}

pub(crate) fn legacy(path: &Path, limit: usize) -> io::Result<Option<Vec<u8>>> {
    match export(path, limit, None) {
        Ok(bytes) => Ok(Some(bytes.into_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(crate) fn put(db: &Connection, id: &str, bytes: &[u8], import: bool) -> Result<()> {
    let digest = blake3::hash(bytes);
    let values = (id, bytes, digest.as_bytes());
    if import {
        db.execute("INSERT INTO original VALUES (?1,?2,?3)", values)?;
    }
    db.execute("INSERT OR REPLACE INTO live VALUES (?1,?2,?3)", values)?;
    Ok(())
}

pub(crate) fn get(db: &Connection, id: &str, limit: usize) -> Result<Option<Vec<u8>>> {
    let row = db
        .query_row(
            "SELECT CASE WHEN length(body)<=?2 THEN body END, digest FROM live WHERE id=?1",
            (id, limit as i64),
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, [u8; 32]>(1)?)),
        )
        .optional()?;
    let Some((bytes, hash)) = row else {
        return Ok(None);
    };
    if blake3::hash(&bytes).as_bytes() != &hash {
        return Err(MigrationError::VerificationFailed("state digest mismatch"));
    }
    Ok(Some(bytes))
}

/// A committed intent distinguishes a kill after atomic replacement from
/// damage to the rollback copy. Other changes need owner validation.
pub(crate) fn publish(database: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    transaction(database, |db, _| {
        db.execute(
            "INSERT OR REPLACE INTO pending VALUES ('snapshot',?1)",
            [blake3::hash(bytes).as_bytes()],
        )?;
        Ok(())
    })?;
    transaction(database, |db, _| {
        put(db, "snapshot", bytes, false)?;
        db.execute("DELETE FROM pending", [])?;
        storage::atomic_private(path, bytes)?;
        Ok(())
    })
}

pub(crate) enum Successor {
    Accept,
    Reject,
    Repair(Vec<u8>),
}

pub(crate) fn snapshot<T>(
    database: &Path,
    path: &Path,
    limit: usize,
    decode: impl Fn(&[u8]) -> io::Result<T>,
    successor: impl FnOnce(&T, &T) -> io::Result<Successor>,
) -> io::Result<Option<T>> {
    if !storage::regular_exists_no_follow(database)? && !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    transaction(database, |db, _| {
        let saved = get(db, "snapshot", limit)?;
        let export = match export(path, limit, saved.as_deref()) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if let Some(bytes) = export.as_deref()
            && saved.as_deref() != Some(bytes)
        {
            let value = decode(bytes)?;
            let matches = db
                .prepare("SELECT 1 FROM pending WHERE id='snapshot' AND digest=?1")?
                .exists([blake3::hash(bytes).as_bytes()])?;
            // A rollback writer only knows JSON. Its update has no intent.
            // The owner validates continuity against the last committed row.
            if !matches && let Some(old) = &saved {
                match successor(&decode(old)?, &value)? {
                    Successor::Accept => {}
                    Successor::Reject => {
                        return Err(MigrationError::VerificationFailed(
                            "rollback snapshot mismatch",
                        ));
                    }
                    Successor::Repair(repaired) => {
                        // Validate bounds before replacing either copy. If commit fails,
                        // the repaired export must itself be a valid successor.
                        let value = decode(&repaired)?;
                        put(db, "snapshot", &repaired, false)?;
                        db.execute("DELETE FROM pending", [])?;
                        storage::atomic_private(path, &repaired)?;
                        return Ok(Some(value));
                    }
                }
            }
            // A shared database may already contain archived receipts.
            put(db, "snapshot", bytes, saved.is_none() && !matches)?;
            db.execute("DELETE FROM pending", [])?;
            return Ok(Some(value));
        }
        let Some(bytes) = &saved else { return Ok(None) };
        let value = decode(bytes)?;
        if export.is_none() {
            storage::atomic_private(path, bytes)?;
        }
        Ok(Some(value))
    })
}

#[cfg(test)]
#[path = "state_stream_tests.rs"]
mod stream_tests;
