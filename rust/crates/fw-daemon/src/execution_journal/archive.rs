//! One immutable outcome per request digest. Keep the old per-key files
//! readable by rollback binaries. A spill is published before its inline
//! journal entry is removed, including when SQLite commit is interrupted.
use super::*;
use crate::token_economics::state_store::{self, get, legacy, put, transaction};
use rusqlite::Connection;

const DB: &str = "execution-unknown.sqlite3";

fn decode(key: &str, bytes: &[u8]) -> io::Result<Receipt> {
    let row: Receipt = serde_json::from_slice(bytes)?;
    if row.key != key || !row.valid() || !inline_unknown(&row) {
        return Err(storage::invalid("invalid archived execution receipt"));
    }
    Ok(row)
}

fn keys(dir: &Path) -> io::Result<impl Iterator<Item = io::Result<String>>> {
    Ok(std::fs::read_dir(dir)?.filter_map(|entry| {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => return Some(Err(err)),
        };
        let name = entry.file_name();
        let key = name
            .to_str()?
            .strip_prefix(prune::OVERFLOW_PREFIX)?
            .strip_suffix(prune::OVERFLOW_SUFFIX)?;
        let digest = blake3::Hash::from_hex(key).ok()?;
        (digest.to_hex().as_str() == key).then(|| Ok(key.to_owned()))
    }))
}

fn import(dir: &Path, db: &Connection, fresh: bool) -> state_store::Result<()> {
    for key in keys(dir)? {
        let key = key?;
        if !fresh
            && db
                .prepare_cached("SELECT 1 FROM live WHERE id=?1")?
                .exists([&key])?
        {
            continue;
        }
        let bytes = storage::read(&overflow_path(dir, &key), MAX_BYTES)?;
        // Isolate malformed legacy rows. A lookup of that specific key
        // still fails closed, without preventing unrelated admissions.
        if decode(&key, &bytes).is_ok() {
            put(db, &key, &bytes, fresh)?;
        }
    }
    Ok(())
}

pub(super) fn migrate(dir: &Path) -> io::Result<()> {
    storage::verify_dir_no_reparse(dir)?;
    transaction(&dir.join(DB), |db, fresh| {
        if fresh {
            import(dir, db, true)?;
        }
        Ok(())
    })
}

pub(super) fn archived(dir: &Path, key: &str) -> io::Result<Option<Receipt>> {
    transaction(&dir.join(DB), |db, fresh| {
        if fresh {
            import(dir, db, true)?;
        }
        let path = overflow_path(dir, key);
        let export = legacy(&path, MAX_BYTES)?;
        if let Some(bytes) = get(db, key, MAX_BYTES)? {
            let row = decode(key, &bytes)?;
            match export {
                Some(other) if other != bytes => {
                    return Err(storage::invalid("archived receipt mismatch").into());
                }
                None => storage::atomic_private(&path, &bytes)?,
                _ => {}
            }
            return Ok(Some(row));
        }
        // A v0.9 daemon or an interrupted spill may have published a new key.
        let Some(bytes) = export else { return Ok(None) };
        let row = decode(key, &bytes)?;
        put(db, key, &bytes, false)?;
        Ok(Some(row))
    })
}

pub(super) fn write_archived(dir: &Path, row: &Receipt) -> io::Result<()> {
    let bytes = serde_json::to_vec(row)?;
    let key = &row.key;
    let path = overflow_path(dir, key);
    transaction(&dir.join(DB), |db, fresh| {
        if fresh {
            import(dir, db, true)?;
        }
        if get(db, key, MAX_BYTES)?.is_some_and(|old| old != bytes)
            || legacy(&path, MAX_BYTES)?.is_some_and(|old| old != bytes)
        {
            return Err(storage::invalid("conflicting archived receipt").into());
        }
        put(db, key, &bytes, false)?;
        storage::atomic_private(&path, &bytes)?;
        Ok(())
    })
}

pub(super) fn settled(
    dir: &Path,
    droppable: impl Fn(&Receipt) -> bool,
) -> io::Result<Vec<(Option<i64>, String)>> {
    transaction(&dir.join(DB), |db, fresh| {
        import(dir, db, fresh)?;
        let mut found = Vec::new();
        let mut stmt = db.prepare("SELECT id FROM live")?;
        for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
            let key = id?;
            let Some(bytes) = get(db, &key, MAX_BYTES)? else {
                continue;
            };
            let row = decode(&key, &bytes)?;
            if droppable(&row) {
                found.push((row.finished_ms, key));
            }
        }
        Ok(found)
    })
}

pub(super) fn remove(dir: &Path, keys: &std::collections::HashSet<String>) -> io::Result<()> {
    transaction(&dir.join(DB), |db, _| {
        for key in keys {
            let path = overflow_path(dir, key);
            let Some(bytes) = get(db, key, MAX_BYTES)? else {
                continue;
            };
            if let Some(export) = legacy(&path, MAX_BYTES)? {
                if export != bytes {
                    return Err(storage::invalid("refusing to prune changed receipt").into());
                }
                storage::remove_if_present(&path)?;
            }
            db.execute("DELETE FROM live WHERE id=?1", [key])?;
        }
        Ok(())
    })
}
