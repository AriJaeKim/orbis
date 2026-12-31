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
                    quarantine_corrupt_store(
                        dir.path(),
                        path,
                        StoreClass::Authoritative(kind),
                        code
                    ),
                    Err(QuarantineRefused::AuthoritativeStore)
                ));
            }
        }
        assert!(matches!(
            quarantine_corrupt_store(dir.path(), &canonical, RAG, BAD),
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
            quarantine_corrupt_store(dir.path(), &path, RAG, code),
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
        quarantine_corrupt_store(dir.path(), &path, RAG, BAD),
        Err(QuarantineRefused::NotCorrupt)
    ));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn snapshot_contains_exact_files_and_private_sha256_receipt() {
    let dir = TempDir::new("snapshot");
    let path = damage(dir.path(), NAME);
    let before = contents(dir.path());
    let snapshot = quarantine_corrupt_store(dir.path(), &path, RAG, BAD).unwrap();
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
        dir.path(),
        &other,
        StoreClass::Rebuildable(RebuildableStore::AnalyticsCache),
        BAD,
    )
    .unwrap();
    let mut paths = Vec::new();
    for n in 0..7 {
        let path = damage(dir.path(), NAME);
        fs::write(&path, format!("damaged database number {n}")).unwrap();
        paths.push(quarantine_corrupt_store(dir.path(), &path, RAG, BAD).unwrap());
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
        quarantine_corrupt_store(dir.path(), &path, RAG, BAD),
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
        quarantine_corrupt_store(dir.path(), &path, RAG, BAD),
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
    let snapshot =
        quarantine_corrupt_store(dir.path(), &path, RAG, ErrorCode::DatabaseCorrupt).unwrap();
    assert_eq!(fs::read(snapshot.join(NAME)).unwrap(), bytes);
}

#[test]
fn matching_filename_outside_the_owned_root_is_not_authority() {
    let root = TempDir::new("owned");
    let outside = TempDir::new("other");
    let path = damage(outside.path(), NAME);
    let before = contents(outside.path());
    assert!(matches!(
        quarantine_corrupt_store(root.path(), &path, RAG, BAD),
        Err(QuarantineRefused::OutsideOwnedRoot)
    ));
    assert_eq!(contents(outside.path()), before);
}

#[test]
fn newer_sqlite_read_version_is_never_corruption() {
    let dir = TempDir::new("newer");
    let path = dir.path().join(NAME);
    let mut header = [0; 100];
    header[..16].copy_from_slice(b"SQLite format 3\0");
    header[19] = 3;
    fs::write(&path, header).unwrap();
    for reason in [BAD, ErrorCode::DatabaseCorrupt] {
        assert!(matches!(
            quarantine_corrupt_store(dir.path(), &path, RAG, reason),
            Err(QuarantineRefused::NewerFormat)
        ));
    }
    assert_eq!(fs::read(&path).unwrap(), header);
    assert!(!dir.path().join(RECONCILE).exists());
}

#[test]
fn replacement_of_main_or_wal_after_confirmation_cancels_publication() {
    for file in [NAME, "symbols.sqlite3-wal"] {
        let dir = TempDir::new("changed");
        let path = damage(dir.path(), NAME);
        let recovery = Recovery::begin(dir.path(), &path, RAG, Some(BAD)).unwrap();
        let target = dir.path().join(file);
        let old = dir.path().join("old");
        fs::rename(&target, &old).unwrap();
        fs::copy(&old, &target).unwrap();
        fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(fs::metadata(old).unwrap().modified().unwrap())
            .unwrap();
        assert!(matches!(
            recovery.publish(),
            Err(QuarantineRefused::NotCorrupt)
        ));
        assert!(path.exists());
        assert!(dir.path().join("symbols.sqlite3-wal").exists());
        assert!(!dir.path().join(RECONCILE).exists());
    }
}

#[test]
fn sweep_removes_stale_staging_files_but_preserves_unknown_contents() {
    let dir = TempDir::new("pending");
    let store = dir.path().join("quarantine").join(NAME);
    let stale = store.join(format!(".pending-{}", storage::nonce().unwrap()));
    fs::create_dir_all(&stale).unwrap();
    damage(&stale, NAME);
    let fresh = store.join(format!(".fresh-{}", storage::nonce().unwrap()));
    fs::create_dir(&fresh).unwrap();
    damage(&fresh, "fresh.sqlite3");
    fs::write(fresh.join("fresh.sqlite3-journal"), b"journal").unwrap();
    let other = store.join(format!(".pending-{}", storage::nonce().unwrap()));
    fs::create_dir(&other).unwrap();
    fs::write(other.join("keep"), b"unknown").unwrap();
    quarantine_corrupt_store(dir.path(), &damage(dir.path(), NAME), RAG, BAD).unwrap();
    assert!(!stale.exists());
    assert!(!fresh.exists());
    assert_eq!(fs::read(other.join("keep")).unwrap(), b"unknown");
}

#[test]
fn interrupted_sidecar_move_survives_later_publication() {
    let dir = TempDir::new("stranded-wal");
    let path = damage(dir.path(), NAME);
    let stage = dir
        .path()
        .join("quarantine")
        .join(NAME)
        .join(format!(".pending-{}", storage::nonce().unwrap()));
    fs::create_dir_all(&stage).unwrap();
    for file in ["symbols.sqlite3-wal", "symbols.sqlite3-shm"] {
        fs::rename(dir.path().join(file), stage.join(file)).unwrap();
    }
    quarantine_corrupt_store(dir.path(), &path, RAG, BAD).unwrap();
    assert_eq!(fs::read(stage.join("symbols.sqlite3-wal")).unwrap(), b"wal");
    assert_eq!(fs::read(stage.join("symbols.sqlite3-shm")).unwrap(), b"shm");
}
