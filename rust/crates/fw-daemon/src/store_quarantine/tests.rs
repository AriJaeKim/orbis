use super::*;
use AuthoritativeStore::*;
use rusqlite::Connection;
use storage::tests::TempDir;

const RAG: StoreClass = StoreClass::Rebuildable(RebuildableStore::RagIndex);
const BAD: ErrorCode = ErrorCode::NotADatabase;
const NAME: &str = "symbols.sqlite3";

fn damage(dir: &Path, name: &str) -> PathBuf {
    for (suffix, bytes) in [
        ("", "damaged header for SQLite"),
        ("-wal", "wal"),
        ("-shm", "shm"),
    ] {
        fs::write(dir.join(format!("{name}{suffix}")), bytes).unwrap();
    }
    dir.join(name)
}

fn contents(dir: &Path) -> std::collections::BTreeMap<std::ffi::OsString, Vec<u8>> {
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            (entry.file_name(), fs::read(entry.path()).unwrap())
        })
        .collect()
}

#[test]
fn every_authoritative_class_refused_before_io_even_with_a_derived_filename() {
    for (kind, name) in [
        (Backlog, "backlog.sqlite3"),
        (Auth, "auth.sqlite3"),
        (Audit, "audit.sqlite3"),
        (Schedules, "schedule-state.sqlite3"),
        (ProjectMemory, "docs.sqlite3"),
        (CollabBlackboard, "blackboard.sqlite3"),
    ] {
        let dir = TempDir::new("keep-store");
        let canonical = damage(dir.path(), name);
        let derived = damage(dir.path(), NAME);
        let before = contents(dir.path());
        for path in [&canonical, &derived] {
            for code in [BAD, ErrorCode::DatabaseCorrupt, ErrorCode::DatabaseBusy] {
                assert!(matches!(
                    quarantine_corrupt_store(path, StoreClass::Authoritative(kind), code),
                    Err(QuarantineRefused::AuthoritativeStore)
                ));
            }
        }
        assert!(matches!(
            quarantine_corrupt_store(&canonical, RAG, BAD),
            Err(QuarantineRefused::UnknownPath)
        ));
        assert_eq!(contents(dir.path()), before);
    }
}

#[test]
fn only_sqlite_corruption_can_trigger_a_move() {
    let dir = TempDir::new("non-corruption");
    let path = damage(dir.path(), NAME);
    let before = contents(dir.path());
    for code in [
        ErrorCode::DatabaseBusy,
        ErrorCode::DatabaseLocked,
        ErrorCode::PermissionDenied,
        ErrorCode::ReadOnly,
        ErrorCode::CannotOpen,
        ErrorCode::OperationInterrupted,
        ErrorCode::SystemIoFailure,
    ] {
        assert!(matches!(
            quarantine_corrupt_store(&path, RAG, code),
            Err(QuarantineRefused::NotCorrupt)
        ));
    }
    assert_eq!(contents(dir.path()), before);
}

#[test]
fn stale_error_cannot_move_a_repaired_database() {
    let dir = TempDir::new("repaired-store");
    let path = dir.path().join(NAME);
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE ok(x)")
        .unwrap();
    let bytes = fs::read(&path).unwrap();
    assert!(matches!(
        quarantine_corrupt_store(&path, RAG, BAD),
        Err(QuarantineRefused::NotCorrupt)
    ));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn snapshot_contains_exact_files_and_private_sha256_receipt() {
    let dir = TempDir::new("snapshot");
    let path = damage(dir.path(), NAME);
    let before = contents(dir.path());
    let snapshot = quarantine_corrupt_store(&path, RAG, BAD).unwrap();
    let mut files = contents(&snapshot);
    let receipt: serde_json::Value =
        serde_json::from_slice(&files.remove(std::ffi::OsStr::new(RECEIPT)).unwrap()).unwrap();
    assert_eq!(files, before);
    assert_eq!(receipt["reason"], "SQLITE_NOTADB");
    assert_eq!(receipt["original_name"], NAME);
    assert!(receipt["timestamp_ms"].as_u64().unwrap() > 0);
    assert_eq!(
        receipt["sha256"],
        format!("{:x}", Sha256::digest(b"damaged header for SQLite"))
    );
    for name in files.keys() {
        assert!(!dir.path().join(name).exists());
    }
    #[cfg(unix)]
    for file in fs::read_dir(snapshot).unwrap() {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            file.unwrap().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

#[test]
fn retention_is_per_store_and_evicts_the_oldest_even_on_same_clock_tick() {
    let dir = TempDir::new("retention");
    let other = damage(dir.path(), "analytics-cache.sqlite3");
    let retained = quarantine_corrupt_store(
        &other,
        StoreClass::Rebuildable(RebuildableStore::AnalyticsCache),
        BAD,
    )
    .unwrap();
    let mut paths = Vec::new();
    for n in 0..7 {
        let path = damage(dir.path(), NAME);
        fs::write(&path, format!("damaged database number {n}")).unwrap();
        paths.push(quarantine_corrupt_store(&path, RAG, BAD).unwrap());
    }
    assert!(retained.join("analytics-cache.sqlite3").is_file());
    assert_eq!(fs::read_dir(paths[0].parent().unwrap()).unwrap().count(), 5);
    for (n, path) in paths.iter().enumerate() {
        assert_eq!(path.exists(), n >= 2);
    }
}

#[test]
fn unsafe_sidecar_refused_before_moving_any_file() {
    let dir = TempDir::new("unsafe-sidecar");
    let path = damage(dir.path(), NAME);
    fs::hard_link(
        dir.path().join("symbols.sqlite3-shm"),
        dir.path().join("auth.sqlite3"),
    )
    .unwrap();
    let before = contents(dir.path());
    assert!(matches!(
        quarantine_corrupt_store(&path, RAG, BAD),
        Err(QuarantineRefused::Io(_))
    ));
    assert_eq!(contents(dir.path()), before);
}

#[cfg(windows)]
#[test]
fn locked_shm_rolls_back_the_wal_move_and_never_publishes_partial_files() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let dir = TempDir::new("quarantine-rollback");
    let path = damage(dir.path(), NAME);
    let before = contents(dir.path());
    let _pin = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .open(dir.path().join("symbols.sqlite3-shm"))
        .unwrap();
    assert!(matches!(
        quarantine_corrupt_store(&path, RAG, BAD),
        Err(QuarantineRefused::Io(_))
    ));
    for (name, bytes) in before {
        assert_eq!(fs::read(dir.path().join(name)).unwrap(), bytes);
    }
    assert_eq!(
        fs::read_dir(dir.path().join("quarantine").join(NAME))
            .unwrap()
            .count(),
        0
    );
}

#[test]
fn corrupt_schema_page_is_confirmed_even_with_valid_sqlite_magic() {
    let dir = TempDir::new("corrupt-page");
    let path = dir.path().join(NAME);
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE symbols(name TEXT)")
        .unwrap();
    let mut bytes = fs::read(&path).unwrap();
    // Page 1 starts with the 100-byte database header followed by the schema b-tree.
    bytes[100] = 0xff;
    fs::write(&path, &bytes).unwrap();
    let snapshot = quarantine_corrupt_store(&path, RAG, ErrorCode::DatabaseCorrupt).unwrap();
    assert_eq!(fs::read(snapshot.join(NAME)).unwrap(), bytes);
}
