use crate::storage::tests::TempDir;
use crate::{
    storage,
    store_migration::verify_schema_version,
    token_economics::state_store::{put, transaction},
};
use rusqlite::OpenFlags;
use std::path::Path;
use std::{fs, process::Command};

pub(crate) fn original(db: &Path, key: &str, expected: &[u8], count: i64) {
    transaction(db, |conn, fresh| {
        assert!(!fresh);
        assert_eq!(verify_schema_version(conn, 1)?, 1);
        let mode: String = conn.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
        assert_eq!(mode, "wal");
        let cache: i64 = conn.pragma_query_value(None, "cache_size", |r| r.get(0))?;
        assert!((-1024..0).contains(&cache));
        #[cfg(windows)]
        assert_eq!(
            conn.pragma_query_value(None, "mmap_size", |r| r.get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            conn.query_row("SELECT count(*) FROM original", [], |r| r.get::<_, i64>(0))?,
            count
        );
        let (bytes, hash): (Vec<u8>, Vec<u8>) =
            conn.query_row("SELECT body,digest FROM original WHERE id=?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
        assert_eq!(bytes, expected);
        assert_eq!(hash, blake3::hash(expected).as_bytes());
        Ok(())
    })
    .unwrap();
}

pub(crate) fn future(path: &Path) {
    let db = fw_core::coach_sqlite::open(path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    db.pragma_update(None, "user_version", 2).unwrap();
}

const FIXTURE: &[u8] =
    br#"{"version":1,"sequence":0,"events":[],"batches":[],"discarded_through":0}"#;
const UPDATED: &[u8] =
    br#"{"version":1,"sequence":5,"events":[],"batches":[],"discarded_through":0}"#;

#[test]
fn interrupted_import_and_export_recover_at_process_boundaries() {
    use crate::wake_inbox::WakeInbox;
    const CHILD: &str = "FW_SNAPSHOT_CRASH_TEST";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = Path::new(&dir);
        let path = dir.join("completion-outbox.json");
        let database = path.with_extension("sqlite3");
        fn crash() -> ! {
            std::process::exit(71)
        } // skip all destructors, including rollback
        match std::env::var("FW_SNAPSHOT_STAGE").unwrap().as_str() {
            "before" => crash(),
            "during" => transaction::<()>(&database, |db, fresh| {
                assert!(fresh);
                put(db, "snapshot", FIXTURE, true)?;
                crash()
            })
            .unwrap(),
            "after" => {
                WakeInbox::open(dir).unwrap();
                crash()
            }
            "export" => {
                WakeInbox::open(dir).unwrap();
                transaction::<()>(&database, |db, _| {
                    db.execute(
                        "INSERT INTO pending VALUES ('snapshot',?1)",
                        [blake3::hash(UPDATED).as_bytes()],
                    )?;
                    Ok(())
                })
                .unwrap();
                transaction::<()>(&database, |db, _| {
                    put(db, "snapshot", UPDATED, false)?;
                    storage::atomic_private(&path, UPDATED)?;
                    crash()
                })
                .unwrap()
            }
            _ => unreachable!(),
        }
    }
    for stage in ["before", "during", "after", "export"] {
        let dir = TempDir::new("crash-import");
        let path = dir.path().join("completion-outbox.json");
        fs::write(&path, FIXTURE).unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "execution_journal::state_store_tests::interrupted_import_and_export_recover_at_process_boundaries"])
            .env(CHILD, dir.path()).env("FW_SNAPSHOT_STAGE", stage).status().unwrap();
        assert_eq!(status.code(), Some(71), "{stage}");
        for _ in 0..2 {
            let inbox = WakeInbox::open(dir.path()).unwrap();
            assert_eq!(
                inbox.latest_sequence(),
                if stage == "export" { 5 } else { 0 }
            );
            original(&path.with_extension("sqlite3"), "snapshot", FIXTURE, 1);
        }
    }
}

#[test]
fn refuses_future_schema_before_wal_or_ddl() {
    let dir = TempDir::new("future-schema");
    let path = dir.path().join("completion-outbox.sqlite3");
    let db = fw_core::coach_sqlite::open(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE,
    )
    .unwrap();
    db.pragma_update(None, "user_version", 50).unwrap();
    drop(db);
    let bytes = fs::read(&path).unwrap();
    assert!(crate::wake_inbox::WakeInbox::open(dir.path()).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
}

#[test]
fn archive_preserves_each_original_and_exports_new_receipts_for_rollback() {
    use crate::execution_journal::{Receipt, archived, digest, overflow_path, write_archived};
    let dir = TempDir::new("legacy-receipts");
    let db = dir.path().join("execution-unknown.sqlite3");
    let row = |index| {
        serde_json::json!({
            "key":digest(&index).unwrap(), "fingerprint":digest(&"body").unwrap(),
            "root":"job", "phase":"outcome_unknown", "owner":{
                "pid":1,"epoch":"a","heartbeat_ms":2
            }, "prepared_ms":1,"submitted_ms":2,"finished_ms":3
        })
    };
    let key = |i: i32| digest(&i).unwrap();
    for i in 0..3 {
        fs::write(overflow_path(dir.path(), &key(i)), row(i).to_string()).unwrap();
    }
    // An unreadable member must roll back the entire batch and version stamp.
    let invalid = overflow_path(dir.path(), &key(9));
    fs::create_dir(&invalid).unwrap();
    assert!(crate::execution_journal::reconcile(dir.path()).is_err());
    let partial = fw_core::coach_sqlite::open(&db, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();
    assert_eq!(verify_schema_version(&partial, 1).unwrap(), 0);
    drop(partial);
    fs::remove_dir(invalid).unwrap();
    for _ in 0..2 {
        crate::execution_journal::reconcile(dir.path()).unwrap();
    }
    for i in 0..3 {
        let bytes = row(i).to_string();
        original(&db, &key(i), bytes.as_bytes(), 3);
        assert_eq!(archived(dir.path(), &key(i)).unwrap().unwrap().root, "job");
    }
    let extra: Receipt = serde_json::from_value(row(3)).unwrap();
    write_archived(dir.path(), &extra).unwrap();
    let copy = TempDir::new("restore-receipts");
    for i in 0..4 {
        let path = overflow_path(dir.path(), &key(i));
        let restored: Receipt = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(restored.key, key(i));
        fs::copy(path, overflow_path(copy.path(), &key(i))).unwrap();
    }
    assert_eq!(
        archived(copy.path(), &key(3)).unwrap().unwrap().key,
        extra.key
    );
    future(&db);
    assert!(archived(dir.path(), &key(3)).is_err());
    assert!(write_archived(dir.path(), &extra).is_err());
}
