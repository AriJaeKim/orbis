use super::*;
use crate::storage::tests::TempDir;

fn values(path: &Path) -> Vec<i64> {
    let db = Connection::open(path).unwrap();
    db.prepare("SELECT id FROM data ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[test]
fn sqlite_hot_backup_survives_writer_exit_and_verified_restore() {
    const CHILD: &str = "ORBIS_TEST_BACKUP_CRASH";
    if let Some(root) = std::env::var_os(CHILD) {
        let root = Path::new(&root);
        let live = root.join("live.sqlite3");
        let db = Connection::open(&live).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
            PRAGMA user_version=2;
            CREATE TABLE data(id INTEGER PRIMARY KEY, payload BLOB);
            CREATE TABLE labels(name TEXT PRIMARY KEY) WITHOUT ROWID;
            PRAGMA wal_checkpoint(TRUNCATE);
            INSERT INTO data VALUES(5, x'0001ff');
            INSERT INTO labels VALUES('one');",
        )
        .unwrap();
        assert!(sidecar_path(&live, "-wal").metadata().unwrap().len() > 32);
        let backup = root.join("snapshot.sqlite3");
        let manifest = hot_backup(&db, &backup, 2).unwrap();
        fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        db.execute_batch(
            "INSERT INTO data VALUES(6, NULL);
            BEGIN IMMEDIATE; INSERT INTO data VALUES(7, NULL)",
        )
        .unwrap();
        // Bypass Connection::drop, leaving WAL recovery to the next process.
        std::process::exit(73);
    }
    let dir = TempDir::new("orbis-backup-restart");
    let root = dir.path();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "db_maintenance::backup::tests::sqlite_hot_backup_survives_writer_exit_and_verified_restore",
               "--nocapture", "--test-threads=2"])
        .env(CHILD, root).output().unwrap();
    assert_eq!(output.status.code(), Some(73), "{output:?}");
    let live = root.join("live.sqlite3");
    let backup = root.join("snapshot.sqlite3");
    let manifest: Manifest =
        serde_json::from_slice(&fs::read(root.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest.rows["data"], 1);
    assert_eq!(manifest.rows["labels"], 1);
    assert!(restore_verified(&backup, &manifest, &live, 2).is_err());
    assert_eq!(values(&live), [5, 6]);
    restore_verified(&backup, &manifest, &live, 2).unwrap();
    assert_eq!(values(&live), [5]);
    assert_eq!(inspect(&live, 2).unwrap(), manifest);
}

#[test]
fn sqlite_restore_quarantines_corrupt_header_and_installs_private_file() {
    let dir = TempDir::new("orbis-backup-corrupt");
    let live = dir.path().join("live.db");
    let copy = dir.path().join("saved.db");
    let source = Connection::open_in_memory().unwrap();
    source
        .execute_batch("CREATE TABLE data(id); INSERT INTO data VALUES(42)")
        .unwrap();
    let expected = hot_backup(&source, &copy, 0).unwrap();
    let damaged = [0x7f; 4096];
    fs::write(&live, damaged).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&live, fs::Permissions::from_mode(0o644)).unwrap();
    }
    restore_verified(&copy, &expected, &live, 0).unwrap();
    let quarantined: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "corrupt"))
        .collect();
    assert_eq!(quarantined.len(), 1);
    assert_eq!(fs::read(&quarantined[0]).unwrap(), damaged);
    assert_eq!(values(&live), [42]);
    #[cfg(windows)]
    storage::tests::assert_owner_only_dacl(&live);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(live.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn sqlite_restore_rejects_wrong_count_changed_record_damage_and_newer_target() {
    let dir = TempDir::new("orbis-backup-invalid");
    let live = dir.path().join("live.db");
    let copy = dir.path().join("saved.db");
    let source = Connection::open_in_memory().unwrap();
    source
        .execute_batch(
            "CREATE TABLE data(id INTEGER PRIMARY KEY, value);
        INSERT INTO data VALUES(5,'abc')",
        )
        .unwrap();
    let mut expected = hot_backup(&source, &copy, 2).unwrap();
    assert!(hot_backup(&source, &copy, 2).is_err());
    Connection::open(&live)
        .unwrap()
        .execute_batch(
            "CREATE TABLE data(id);
        INSERT INTO data VALUES(99); PRAGMA user_version=3",
        )
        .unwrap();
    assert!(matches!(
        restore_verified(&copy, &expected, &live, 2),
        Err(MigrationError::SchemaVersionTooNew {
            found: 3,
            supported: 2
        })
    ));
    Connection::open(&live)
        .unwrap()
        .pragma_update(None, "user_version", 2)
        .unwrap();
    expected.rows.insert("data".into(), 2);
    assert!(restore_verified(&copy, &expected, &live, 2).is_err());
    expected.rows.insert("data".into(), 1);
    Connection::open(&copy)
        .unwrap()
        .execute_batch("UPDATE data SET value=x'616263'")
        .unwrap();
    let changed = inspect(&copy, 2).unwrap();
    assert_eq!(changed.rows, expected.rows);
    assert_ne!(changed.records_hash, expected.records_hash);
    assert!(restore_verified(&copy, &expected, &live, 2).is_err());
    fs::write(&copy, b"not a database").unwrap();
    assert!(restore_verified(&copy, &expected, &live, 2).is_err());
    assert_eq!(values(&live), [99]);
}
