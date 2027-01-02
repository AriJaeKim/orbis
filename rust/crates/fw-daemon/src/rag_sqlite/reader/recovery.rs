//! Only derived symbol indexes may be replaced. The sibling docs database
//! contains project memory. It and arbitrary caller-supplied paths stay read-only.
use super::*;
use crate::{
    storage,
    store_quarantine::{self, RebuildableStore::RagIndex, StoreClass},
};
use std::fs;

/// Only the profile-owned backend retries a failed read. Plain probes never
/// acquire write authority from a path. An interrupted publication can resume
/// when there is a private snapshot and no live database or sidecars.
pub(crate) fn rebuild(root: &Path, path: &Path) -> Option<()> {
    rebuild_with(root, path, initialize)
}

fn rebuild_with(
    root: &Path,
    path: &Path,
    build: impl FnOnce(&Path) -> rusqlite::Result<()>,
) -> Option<()> {
    if !path.ends_with("symbols.sqlite3")
        || store_quarantine::owned_parent(root, path, StoreClass::Rebuildable(RagIndex)).is_err()
        || crate::dynamic_rag::cancel::cancelled()
        || !validate_sidecars_no_reparse(path)
    {
        return None;
    }
    drop(take_idle(path));
    let reason = if storage::regular_exists_no_follow(path).ok()? {
        Some(store_quarantine::corruption(path)?)
    } else {
        None
    };
    let recovery =
        store_quarantine::Recovery::begin(root, path, StoreClass::Rebuildable(RagIndex), reason)
            .ok()?;
    let stage = recovery
        .store
        .join(format!(".fresh-{}", storage::nonce().ok()?));
    storage::private_dir(&stage, false).ok()?;
    let fresh = stage.join("fresh.sqlite3");
    let result = (|| {
        storage::atomic_private(&fresh, &[]).ok()?;
        build(&fresh).ok()?;
        // Validate after closing the writer. A failed checkpoint must never
        // produce an empty main file whose schema lives only in the WAL.
        let db = fw_core::coach_sqlite::open(&fresh, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        let check: String = db.query_row("PRAGMA quick_check", [], |r| r.get(0)).ok()?;
        if check != "ok" || !db.table_exists(None, "symbols_fts").ok()? {
            return None;
        }
        db.close().ok()?;
        let wal = stage.join("fresh.sqlite3-wal");
        if storage::regular_exists_no_follow(&wal).ok()? && fs::metadata(wal).ok()?.len() > 0 {
            return None;
        }
        recovery.publish().ok()?;
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            if storage::regular_exists_no_follow(
                &path.with_file_name(format!("symbols.sqlite3{suffix}")),
            )
            .ok()?
            {
                return None;
            }
        }
        store_quarantine::move_exclusive(&fresh, path).ok()
    })();
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = storage::remove_if_present(&stage.join(format!("fresh.sqlite3{suffix}")));
    }
    let _ = fs::remove_dir(stage);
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
         CREATE INDEX IF NOT EXISTS symbols_missing_embed ON symbols(repo,file) WHERE coalesce(embed_digest,'')='';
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
    fn wal_schema_corruption_rebuilds_after_shared_memory_probe() {
        let dir = TempDir::new("rag-wal-page");
        let path = dir.path().join("symbols.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE t(x);
             PRAGMA wal_checkpoint(TRUNCATE);
             INSERT INTO t VALUES(1);",
        )
        .unwrap();
        let wal = dir.path().join("symbols.sqlite3-wal");
        let frames = fs::read(&wal).unwrap();
        assert!(!frames.is_empty());
        db.close().unwrap();
        let mut bytes = fs::read(&path).unwrap();
        assert_eq!(bytes[19], 2);
        bytes[100] = 0xff;
        fs::write(&path, &bytes).unwrap();
        fs::write(&wal, &frames).unwrap();

        rebuild(dir.path(), &path).unwrap();
        let snapshot = fs::read_dir(dir.path().join("quarantine/symbols.sqlite3"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(fs::read(snapshot.join("symbols.sqlite3")).unwrap(), bytes);
        assert_eq!(
            fs::read(snapshot.join("symbols.sqlite3-wal")).unwrap(),
            frames
        );
        assert!(
            Connection::open(&path)
                .unwrap()
                .table_exists(None, "symbols_fts")
                .unwrap()
        );
    }

    #[test]
    fn damaged_symbol_header_recovers_once_and_supports_normal_index_sync() {
        let dir = TempDir::new("rag-recover");
        let path = dir.path().join("symbols.sqlite3");
        let bytes = b"unreadable SQLite header";
        fs::write(&path, bytes).unwrap();
        fs::write(dir.path().join("symbols.sqlite3-wal"), b"old wal").unwrap();
        fs::write(dir.path().join("symbols.sqlite3-shm"), b"old shm").unwrap();
        let backend =
            crate::live_routes::LocalRagBackend::for_profile(path.clone(), [dir.path().to_owned()]);
        use crate::live_routes::RagBackend;
        assert!(backend.probe_symbols_only(&["example".into()]).available);
        assert!(dir.path().join(store_quarantine::RECONCILE).is_file());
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
        // SQLite itself may initialize shared memory during the POSIX probe.
        assert!(snapshot.join("symbols.sqlite3-shm").is_file());
        #[cfg(windows)]
        assert_eq!(
            fs::read(snapshot.join("symbols.sqlite3-shm")).unwrap(),
            b"old shm"
        );
        // Operators may purge private snapshots before reconciliation runs.
        fs::remove_dir_all(dir.path().join("quarantine")).unwrap();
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
        assert!(!dir.path().join(store_quarantine::RECONCILE).exists());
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
        assert!(rebuild(dir.path(), &path).is_none());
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

    #[test]
    fn failed_build_keeps_live_files_and_cleans_private_sidecars() {
        let dir = TempDir::new("build-error");
        let path = dir.path().join("symbols.sqlite3");
        fs::write(&path, b"damaged SQLite header").unwrap();
        let result = rebuild_with(dir.path(), &path, |fresh| {
            for name in ["fresh.sqlite3-wal", "fresh.sqlite3-shm"] {
                fs::write(fresh.with_file_name(name), b"partial").unwrap();
            }
            Err(rusqlite::Error::InvalidQuery)
        });
        assert!(result.is_none());
        assert_eq!(fs::read(&path).unwrap(), b"damaged SQLite header");
        assert!(!dir.path().join(store_quarantine::RECONCILE).exists());
        assert_eq!(
            fs::read_dir(dir.path().join("quarantine/symbols.sqlite3"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn unowned_probe_cannot_rebuild_even_with_the_exact_name() {
        use crate::live_routes::{LocalRagBackend, RagBackend};
        let dir = TempDir::new("unowned");
        let path = dir.path().join("symbols.sqlite3");
        fs::write(&path, b"keep this database").unwrap();
        assert!(
            !LocalRagBackend::new(&path)
                .probe_symbols_only(&["example".into()])
                .available
        );
        assert_eq!(fs::read(path).unwrap(), b"keep this database");
        assert!(!dir.path().join("quarantine").exists());
    }

    #[test]
    fn startup_recognizes_a_published_snapshot_without_a_live_file() {
        use crate::live_routes::{LocalRagBackend, RagBackend};
        let dir = TempDir::new("resume");
        let root = dir.path().join("index");
        fs::create_dir(&root).unwrap();
        let path = root.join("symbols.sqlite3");
        fs::write(&path, b"bad index header").unwrap();
        let snapshot = store_quarantine::quarantine_corrupt_store(
            &root,
            &path,
            StoreClass::Rebuildable(RagIndex),
            rusqlite::ErrorCode::NotADatabase,
        )
        .unwrap();
        assert!(!path.exists());
        let detected =
            crate::runtime::paths::detect_local_rag_index(None, dir.path(), dir.path()).unwrap();
        assert_eq!(detected, path);
        assert_eq!(
            LocalRagBackend::for_profile(detected, [root.clone()]).sync_path(),
            Some(path.as_path())
        );
        assert!(
            Connection::open(&path)
                .unwrap()
                .table_exists(None, "symbols_fts")
                .unwrap()
        );
        assert!(root.join(store_quarantine::RECONCILE).exists());
        assert_eq!(
            fs::read(snapshot.join("symbols.sqlite3")).unwrap(),
            b"bad index header"
        );
    }

    #[cfg(windows)]
    #[test]
    fn locked_old_snapshot_does_not_abort_rebuild() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
        let dir = TempDir::new("eviction");
        let path = dir.path().join("symbols.sqlite3");
        let mut first = None;
        for _ in 0..5 {
            fs::write(&path, b"damaged database").unwrap();
            let snapshot = store_quarantine::quarantine_corrupt_store(
                dir.path(),
                &path,
                StoreClass::Rebuildable(RagIndex),
                rusqlite::ErrorCode::NotADatabase,
            )
            .unwrap();
            first.get_or_insert(snapshot);
        }
        let oldest = first.unwrap().join("symbols.sqlite3");
        let _pin = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&oldest)
            .unwrap();
        fs::write(&path, b"last damaged database").unwrap();
        rebuild(dir.path(), &path).unwrap();
        assert!(oldest.exists());
        assert!(
            Connection::open(&path)
                .unwrap()
                .table_exists(None, "symbols_fts")
                .unwrap()
        );
        assert!(dir.path().join(store_quarantine::RECONCILE).exists());
    }
}
