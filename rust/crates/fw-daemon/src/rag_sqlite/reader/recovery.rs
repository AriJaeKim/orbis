//! Only derived symbol indexes may be replaced. The sibling docs database
//! contains project memory. It and arbitrary caller-supplied paths stay read-only.
use super::*;
use crate::{
    storage,
    store_quarantine::{self, RebuildableStore::RagIndex, StoreClass},
};
use rusqlite::ErrorCode;
use std::fs;

pub(super) fn check_wal_header(path: &Path, deadline: Instant) -> Option<()> {
    if RagIndex.accepts(path) && store_quarantine::invalid_header(path).ok()? {
        rebuild(path, deadline, ErrorCode::NotADatabase)?;
    }
    Some(())
}

pub(super) fn failed_open(path: &Path, deadline: Instant) -> Option<()> {
    // The shared read-only opener returns Option. Obtain a typed SQLite error
    // before considering recovery, never infer corruption from None.
    if !RagIndex.accepts(path) || Instant::now() >= deadline || !validate_sidecars_no_reparse(path)
    {
        return None;
    }
    rebuild(path, deadline, store_quarantine::corruption(path)?)
}

pub(super) fn rebuild(path: &Path, deadline: Instant, code: ErrorCode) -> Option<()> {
    if !matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
        || !RagIndex.accepts(path)
        || Instant::now() >= deadline
        || crate::dynamic_rag::cancel::cancelled()
    {
        return None;
    }
    drop(take_idle(path));
    let snapshot =
        store_quarantine::quarantine_corrupt_store(path, StoreClass::Rebuildable(RagIndex), code)
            .ok()?;
    // Build privately, close (checkpointing WAL), then publish without replacing
    // a file another process may have created while the index was absent.
    let fresh = snapshot.join("fresh.sqlite3");
    storage::atomic_private(&fresh, &[]).ok()?;
    let result = initialize(&fresh).ok().and_then(|()| {
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            let mut sidecar = path.as_os_str().to_owned();
            sidecar.push(suffix);
            if storage::regular_exists_no_follow(Path::new(&sidecar)).ok()? {
                return None;
            }
        }
        store_quarantine::move_exclusive(&fresh, path).ok()
    });
    let _ = fs::remove_file(fresh);
    result
}

// The next normal sync registers project roots and fills these tables. Keep
// the schema compatible with rag_indexer::sweep and rag_rebuild::write_index.
fn initialize(path: &Path) -> rusqlite::Result<()> {
    let db = fw_core::coach_sqlite::open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    db.busy_timeout(Duration::from_millis(SQLITE_BUSY_TIMEOUT_MS))?;
    memory_profile::active_profile().apply_to_connection(&db)?;
    db.execute_batch(
        "PRAGMA trusted_schema=OFF;
         PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=256;
         PRAGMA journal_size_limit=4194304;
         BEGIN IMMEDIATE;
         CREATE TABLE repos(name TEXT PRIMARY KEY, root TEXT NOT NULL);
         CREATE TABLE files(
             repo TEXT NOT NULL, file TEXT NOT NULL, language TEXT NOT NULL,
             sha TEXT NOT NULL, mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL,
             is_test INTEGER NOT NULL, parse_error TEXT NOT NULL DEFAULT '',
             PRIMARY KEY(repo,file));
         CREATE TABLE symbols(
             id INTEGER PRIMARY KEY, repo TEXT NOT NULL, file TEXT NOT NULL,
             name TEXT NOT NULL, qualname TEXT NOT NULL, kind TEXT NOT NULL,
             start_line INTEGER NOT NULL, end_line INTEGER NOT NULL, signature TEXT NOT NULL,
             decorators TEXT NOT NULL DEFAULT '', doc_summary TEXT NOT NULL DEFAULT '',
             is_private INTEGER NOT NULL, is_test INTEGER NOT NULL,
             in_degree INTEGER NOT NULL DEFAULT 0, sha TEXT NOT NULL,
             name_words TEXT NOT NULL, alias_words TEXT NOT NULL DEFAULT '', embed_digest TEXT);
         CREATE INDEX symbols_file ON symbols(repo,file);
         CREATE INDEX symbols_name ON symbols(repo,name);
         CREATE VIRTUAL TABLE symbols_fts USING fts5(name,signature,doc_summary,path);
         COMMIT;
         PRAGMA wal_checkpoint(TRUNCATE);",
    )?;
    db.close().map_err(|(_, error)| error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use storage::tests::TempDir;

    #[test]
    fn damaged_symbol_header_recovers_once_and_supports_normal_index_sync() {
        let dir = TempDir::new("rag-recover");
        let path = dir.path().join("symbols.sqlite3");
        let bytes = b"unreadable SQLite header";
        fs::write(&path, bytes).unwrap();
        fs::write(dir.path().join("symbols.sqlite3-wal"), b"old wal").unwrap();
        fs::write(dir.path().join("symbols.sqlite3-shm"), b"old shm").unwrap();
        let mut lease = checkout(&path, Instant::now() + Duration::from_secs(5)).unwrap();
        let db = &lease.reader().conn;
        let status: String = db
            .query_row("PRAGMA quick_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(status, "ok");
        assert!(db.table_exists(None, "symbols_fts").unwrap());
        assert!(db.is_readonly(rusqlite::MAIN_DB).unwrap());
        drop(lease);
        release_fixture(&path);
        let snapshots = dir.path().join("quarantine/symbols.sqlite3");
        let entries: Vec<_> = fs::read_dir(snapshots).unwrap().collect();
        assert_eq!(entries.len(), 1);
        let snapshot = entries[0].as_ref().unwrap().path();
        assert_eq!(fs::read(snapshot.join("symbols.sqlite3")).unwrap(), bytes);
        assert_eq!(
            fs::read(snapshot.join("symbols.sqlite3-wal")).unwrap(),
            b"old wal"
        );
        assert_eq!(
            fs::read(snapshot.join("symbols.sqlite3-shm")).unwrap(),
            b"old shm"
        );
        let source = crate::rag_indexer::Fixture::new();
        fs::write(source.0.join("example.rs"), "pub fn restored_symbol() {}").unwrap();
        fs::write(
            dir.path().join("projects.json"),
            json!([{
                "id": "demo", "name": "Demo", "workspace": source.0
            }])
            .to_string(),
        )
        .unwrap();
        let policy = crate::dynamic_rag::RagPolicyStore::new(dir.path());
        crate::rag_indexer::reindex(&path, &policy, Some(dir.path())).unwrap();
        let db = open_readonly_sqlite(&path, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM symbols WHERE name='restored_symbol'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn real_exclusive_lock_never_quarantines_and_next_checkout_succeeds() {
        let dir = TempDir::new("rag-locked");
        let path = dir.path().join("symbols.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE keep(x); INSERT INTO keep VALUES(42); BEGIN EXCLUSIVE")
            .unwrap();
        assert!(checkout(&path, Instant::now() + Duration::from_millis(100)).is_none());
        assert!(!dir.path().join("quarantine").exists());
        db.execute_batch("ROLLBACK").unwrap();
        let mut lease = checkout(&path, Instant::now() + Duration::from_secs(1)).unwrap();
        assert_eq!(
            lease
                .reader()
                .conn
                .query_row("SELECT x FROM keep", [], |row| row.get::<_, i32>(0))
                .unwrap(),
            42
        );
        drop(lease);
        release_fixture(&path);
    }

    #[test]
    fn corrupt_project_memory_remains_in_place() {
        let dir = TempDir::new("rag-docs");
        let path = dir.path().join("docs.sqlite3");
        let bytes = b"unreadable but authoritative";
        fs::write(&path, bytes).unwrap();
        assert!(checkout(&path, Instant::now() + Duration::from_secs(1)).is_none());
        assert!(!dir.path().join("quarantine").exists());
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}
