//! Online snapshot and offline, same-directory replacement. Callers must stop
//! all users of the restore target and keep the manifest separately from the copy.
use super::{
    sidecar_path,
    store_migration::{MigrationError, verify_schema_version},
};
use crate::storage;
use fw_core::coach_sqlite;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

type Result<T> = std::result::Result<T, MigrationError>;
use MigrationError::VerificationFailed;

#[cfg(test)]
mod tests;

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub user_version: i64,
    pub application_id: i64,
    pub rows: BTreeMap<String, u64>,
    pub records_hash: String,
    /// Bind the exact bytes streamed into the atomic replacement to this snapshot.
    pub file_hash: String,
}

fn field(hash: &mut blake3::Hasher, tag: u8, bytes: &[u8]) {
    hash.update(&[tag]);
    hash.update(&(bytes.len() as u64).to_le_bytes());
    hash.update(bytes);
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Sort in SQLite so memory usage doesn't grow by one digest per record.
/// Frame raw bytes and storage classes separately, including NULL and empty blobs.
fn hash_rows(conn: &Connection, table: &str, hash: &mut blake3::Hasher) -> Result<u64> {
    let select = format!("SELECT * FROM main.{}", quoted(table));
    let columns = conn.prepare(&select)?;
    let order = columns
        .column_names()
        .map(|name| {
            let column = quoted(name);
            format!("typeof({column}), {column} COLLATE BINARY")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut stmt = conn.prepare(&format!("{select} ORDER BY {order}"))?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    field(hash, b'T', table.as_bytes());
    while let Some(row) = rows.next()? {
        hash.update(b"R");
        for i in 0..columns.column_count() {
            match row.get_ref(i)? {
                ValueRef::Null => field(hash, b'n', &[]),
                ValueRef::Integer(n) => field(hash, b'i', &n.to_le_bytes()),
                ValueRef::Real(n) => field(hash, b'r', &n.to_le_bytes()),
                ValueRef::Text(s) => field(hash, b't', s),
                ValueRef::Blob(b) => field(hash, b'b', b),
            }
        }
        count += 1;
    }
    Ok(count)
}

fn inspect(path: &Path, supported: i64) -> Result<Manifest> {
    storage::verify_file_no_reparse(path)?;
    let mut db = coach_sqlite::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA temp_store=FILE; PRAGMA mmap_size=0; PRAGMA cache_size=-512")?;
    let tx = db.transaction()?;
    let user_version = verify_schema_version(&tx, supported)?;
    let application_id = tx.pragma_query_value(None, "application_id", |r| r.get(0))?;
    if tx.query_row("PRAGMA main.quick_check(1)", [], |r| r.get::<_, String>(0))? != "ok" {
        return Err(VerificationFailed("snapshot failed quick_check"));
    }
    let mut hash = blake3::Hasher::new();
    let mut rows = BTreeMap::new();
    // Include indexes, views and triggers, but ignore physical root page numbers.
    let mut schema = tx.prepare(
        "SELECT name, sql, type FROM main.sqlite_schema WHERE sql IS NOT NULL ORDER BY type, name",
    )?;
    let mut objects = schema.query([])?;
    while let Some(object) = objects.next()? {
        let name: String = object.get(0)?;
        let sql: String = object.get(1)?;
        field(&mut hash, b'S', sql.as_bytes());
        if object.get::<_, String>(2)? == "table" {
            rows.insert(name.clone(), hash_rows(&tx, &name, &mut hash)?);
        }
    }
    Ok(Manifest {
        user_version,
        application_id,
        rows,
        records_hash: hash.finalize().to_hex().to_string(),
        file_hash: copy_hashed(path, &mut std::io::sink())?,
    })
}

fn copy_hashed(path: &Path, output: &mut impl Write) -> std::io::Result<String> {
    let (mut input, _) = storage::regular(path, fs::OpenOptions::new().read(true))?;
    let mut hash = blake3::Hasher::new();
    let mut buffer = [0; 16384];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            return Ok(hash.finalize().to_hex().to_string());
        }
        hash.update(&buffer[..read]);
        output.write_all(&buffer[..read])?;
    }
}

fn standalone(path: &Path) -> std::io::Result<()> {
    storage::verify_parent_no_reparse(path)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        if storage::regular_exists_no_follow(&sidecar_path(path, suffix))? {
            return Err(storage::invalid("database has outstanding SQLite sidecars"));
        }
    }
    Ok(())
}

struct Stage(PathBuf);

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

impl Stage {
    fn new(target: &Path) -> Result<Self> {
        let path = target.with_file_name(format!(".orbis-{}.sqlite3", storage::nonce()?));
        let mut options = fs::OpenOptions::new();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        storage::regular(&path, &mut options)?;
        let stage = Self(path);
        #[cfg(windows)]
        storage::repair_private_acl(&stage.0)?;
        Ok(stage)
    }

    fn verify(&self, supported: i64) -> Result<Manifest> {
        let (file, _) = storage::regular(&self.0, fs::OpenOptions::new().write(true))?;
        file.sync_all()?;
        let manifest = inspect(&self.0, supported)?;
        standalone(&self.0)?;
        Ok(manifest)
    }
}

/// Publish without clobbering a sibling. On Unix, require a durable directory
/// entry. Windows can reject directory opens or flushes even on a writable
/// volume, so only the file flush is guaranteed there.
fn publish_link(source: &Path, destination: &Path) -> std::io::Result<()> {
    let parent = destination
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::hard_link(source, destination)?;
    #[cfg(unix)]
    storage::sync_dir(parent)?;
    #[cfg(windows)]
    let _ = storage::sync_dir(parent);
    Ok(())
}

/// VACUUM INTO includes committed WAL frames at a single SQLite snapshot.
/// Measure that snapshot, never a second read of the changing live database.
/// Publish without replacing any existing backup.
pub fn hot_backup(source: &Connection, backup: &Path, supported: i64) -> Result<Manifest> {
    verify_schema_version(source, supported)?;
    standalone(backup)?;
    if storage::regular_exists_no_follow(backup)? {
        return Err(VerificationFailed("backup already exists"));
    }
    let stage = Stage::new(backup)?;
    let filename = stage
        .0
        .to_str()
        .ok_or_else(|| rusqlite::Error::InvalidPath(stage.0.clone()))?;
    source.execute("VACUUM main INTO ?1", [filename])?;
    let manifest = stage.verify(supported)?;
    publish_link(&stage.0, backup)?;
    Ok(manifest)
}

fn target_version(target: &Path, supported: i64) -> Result<i64> {
    let db = coach_sqlite::open(target, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(500))?;
    verify_schema_version(&db, supported)
}

/// Restore a closed store. After a crash, first reopen and close the original
/// through its owner for SQLite recovery. Never discard a journal to force a swap.
/// If SQLite cannot read the version due to corruption, retain the original
/// under a unique .corrupt sibling. Other errors, including newer versions, abort.
pub fn restore_verified(
    backup: &Path,
    expected: &Manifest,
    target: &Path,
    supported: i64,
) -> Result<()> {
    standalone(backup)?;
    standalone(target)?;
    let actual = inspect(backup, supported)?;
    if &actual != expected {
        return Err(VerificationFailed(
            "snapshot does not match the backup manifest",
        ));
    }
    if storage::regular_exists_no_follow(target)? {
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase};
        match target_version(target, supported) {
            Ok(_) => {}
            Err(MigrationError::Sqlite(e))
                if matches!(e.sqlite_error_code(), Some(DatabaseCorrupt | NotADatabase)) =>
            {
                // Keep the live name intact if staging or the final rename fails.
                standalone(target)?;
                let suffix = format!(
                    ".{}-{}.corrupt",
                    chrono::Utc::now().timestamp_millis(),
                    storage::nonce()?
                );
                publish_link(target, &sidecar_path(target, &suffix))?;
            }
            Err(e) => return Err(e),
        }
    }
    storage::atomic_private_with(target, |output| {
        if copy_hashed(backup, output)? != expected.file_hash {
            return Err(storage::invalid("backup changed during restore"));
        }
        standalone(backup)?;
        standalone(target)
    })?;
    Ok(())
}
