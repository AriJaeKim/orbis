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

#[test]
fn blank_reconcile_is_lazy_and_inline_updates_obey_the_archive_fence() {
    use super::{Admission, JOURNAL, Phase, Ticket, archive, reconcile};
    let dir = TempDir::new("active-claims");
    let root = dir.path();
    let path = root.join(JOURNAL);
    let db = root.join(archive::DB);
    reconcile(root).unwrap();
    assert!(!db.exists());
    let fixture = br#"{"version":1,"entries":[]}"#;
    fs::write(&path, fixture).unwrap();
    let Admission::New(ticket) =
        Ticket::begin_submitted(root, "scope", "id", &"body", "root", None).unwrap()
    else {
        panic!("claim not admitted")
    };
    original(&db, "snapshot", fixture, 1);
    let export = fs::read(&path).unwrap();
    let journal = super::decode_journal(&export).unwrap();
    assert_eq!(journal.entries[0].phase, Phase::Submitted);
    fs::remove_file(&path).unwrap();
    assert_eq!(
        Ticket::inspect_root(root, "scope", "id", "root").unwrap(),
        Some(Phase::Submitted)
    );
    assert_eq!(fs::read(&path).unwrap(), export);
    fs::write(&path, fixture).unwrap();
    assert_eq!(
        Ticket::inspect_root(root, "scope", "id", "root").unwrap(),
        Some(Phase::OutcomeUnknown)
    );
    let repaired = fs::read(&path).unwrap();
    future(&db);
    assert!(ticket.confirm(200).is_err());
    assert!(Ticket::inspect_root(root, "scope", "id", "root").is_err());
    assert_eq!(fs::read(path).unwrap(), repaired);
}

#[test]
fn v09_confirmation_survives_reupgrade_and_rejects_a_stale_submission() {
    use super::{Admission, JOURNAL, Phase, Ticket};
    let dir = TempDir::new("v09-confirm");
    let root = dir.path();
    let claim = || Ticket::begin_submitted(root, "scope", "id", &"body", "root", None);
    assert!(matches!(claim().unwrap(), Admission::New(_)));
    let path = root.join(JOURNAL);
    let submitted = fs::read(&path).unwrap();
    let mut legacy = super::decode_journal(&submitted).unwrap();
    let row = &mut legacy.entries[0];
    row.phase = Phase::Confirmed;
    row.status = Some(200);
    row.finished_ms = row.submitted_ms;
    fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(matches!(claim().unwrap(), Admission::Replay(row) if row.phase == Phase::Confirmed));
    fs::write(&path, submitted).unwrap();
    assert!(claim().is_err());
}

pub(crate) fn expire_confirmations(root: &Path) {
    super::mutate(root, |rows, now| {
        let past = now - super::TTL_MS - 1;
        for row in rows
            .iter_mut()
            .filter(|r| r.phase == super::Phase::Confirmed)
        {
            row.prepared_ms = past;
            row.submitted_ms = Some(past);
            row.owner.heartbeat_ms = past;
            row.finished_ms = Some(past);
        }
        Ok(((), true))
    })
    .unwrap();
}

#[test]
fn v09_prunes_expired_confirmation_and_admits_another_request() {
    use super::{Admission, JOURNAL, Phase, Ticket, decode_journal, reconcile};
    let dir = TempDir::new("v09-prune");
    let root = dir.path();
    let path = root.join(JOURNAL);
    let claim = |dir: &Path, id| Ticket::begin_submitted(dir, "scope", id, &"body", "root", None);
    let Admission::New(ticket) = claim(root, "old").unwrap() else {
        panic!()
    };
    ticket.confirm(200).unwrap();
    expire_confirmations(root);

    // A separate writer sees only the rollback JSON, never the original DB.
    let legacy = TempDir::new("v09-prune-writer");
    let export = legacy.path().join(JOURNAL);
    fs::copy(&path, &export).unwrap();
    assert!(matches!(
        claim(legacy.path(), "new").unwrap(),
        Admission::New(_)
    ));
    assert_eq!(
        decode_journal(&fs::read(&export).unwrap())
            .unwrap()
            .entries
            .len(),
        1
    );
    fs::copy(export, path).unwrap();
    reconcile(root).unwrap();
    assert!(
        matches!(claim(root, "new").unwrap(), Admission::Replay(r) if r.phase == Phase::Submitted)
    );
    assert!(matches!(claim(root, "old").unwrap(), Admission::New(_)));
}

#[test]
fn v09_release_recovers_unknown_in_both_copies_and_fences_replay() {
    use super::{Admission, JOURNAL, Phase, Ticket, decode_journal, reconcile};
    let dir = TempDir::new("v09-release");
    let root = dir.path();
    let path = root.join(JOURNAL);
    let claim = || Ticket::begin_submitted(root, "scope", "id", &"body", "root", None);
    assert!(matches!(claim().unwrap(), Admission::New(_)));
    let legacy = TempDir::new("v09-release-writer");
    let export = legacy.path().join(JOURNAL);
    fs::copy(&path, &export).unwrap();
    let journal = decode_journal(&fs::read(&export).unwrap()).unwrap();
    Ticket::lookup(legacy.path(), &journal.entries[0])
        .release()
        .unwrap();
    fs::copy(&export, &path).unwrap();
    reconcile(root).unwrap();
    let repaired = fs::read(&path).unwrap();
    assert_eq!(
        decode_journal(&repaired).unwrap().entries[0].phase,
        Phase::OutcomeUnknown
    );
    fs::remove_file(&path).unwrap();
    assert!(matches!(claim().unwrap(), Admission::Replay(r) if r.phase == Phase::OutcomeUnknown));
    assert_eq!(fs::read(&path).unwrap(), repaired);
    fs::copy(export, &path).unwrap();
    reconcile(root).unwrap();
    assert_eq!(fs::read(&path).unwrap(), repaired);
}

#[test]
fn v09_restores_missing_pins_but_rejects_missing_fresh_confirmations() {
    use super::{Admission, JOURNAL, T3_REPLY_SCOPE, Ticket, reconcile};
    for scope in [T3_REPLY_SCOPE, "scope"] {
        let dir = TempDir::new("v09-protected");
        let root = dir.path();
        let Admission::New(ticket) =
            Ticket::begin_submitted(root, scope, "id", &"body", "root", None).unwrap()
        else {
            panic!()
        };
        if scope != T3_REPLY_SCOPE {
            ticket.confirm(200).unwrap();
        }
        fs::write(root.join(JOURNAL), br#"{"version":1,"entries":[]}"#).unwrap();
        if scope == T3_REPLY_SCOPE {
            reconcile(root).unwrap();
            let saved = super::decode_journal(&fs::read(root.join(JOURNAL)).unwrap()).unwrap();
            assert!(saved.entries[0].pinned);
            assert_eq!(saved.entries[0].phase, super::Phase::Submitted);
        } else {
            assert!(reconcile(root).is_err());
        }
    }
}

#[test]
fn v09_cannot_replace_a_fresh_confirmation_or_an_expired_pin() {
    use super::{Admission, JOURNAL, Phase, T3_REPLY_SCOPE, Ticket, decode_journal, reconcile};
    for scope in ["scope", T3_REPLY_SCOPE] {
        let dir = TempDir::new("v09-protected-key");
        let root = dir.path();
        let path = root.join(JOURNAL);
        let Admission::New(ticket) =
            Ticket::begin_submitted(root, scope, "id", &"body", "root", None).unwrap()
        else {
            panic!()
        };
        ticket.confirm(200).unwrap();
        if scope == T3_REPLY_SCOPE {
            expire_confirmations(root);
        }
        let mut journal = decode_journal(&fs::read(&path).unwrap()).unwrap();
        let row = &mut journal.entries[0];
        row.phase = Phase::Submitted;
        row.prepared_ms = row.finished_ms.take().unwrap() + 1;
        row.submitted_ms = Some(row.prepared_ms);
        row.owner.heartbeat_ms = row.prepared_ms;
        row.status = None;
        let replacement = serde_json::to_vec(&journal).unwrap();
        decode_journal(&replacement).unwrap();
        fs::write(&path, replacement).unwrap();
        assert!(reconcile(root).is_err());
        if scope == T3_REPLY_SCOPE {
            fs::write(&path, br#"{"version":1,"entries":[]}"#).unwrap();
            reconcile(root).unwrap();
            let restored = decode_journal(&fs::read(path).unwrap()).unwrap();
            assert!(restored.entries[0].pinned);
            assert_eq!(restored.entries[0].phase, Phase::Confirmed);
        }
    }
}

#[test]
fn v09_reuses_expired_key_for_a_new_execution() {
    use super::{Admission, JOURNAL, Ticket, reconcile};
    let dir = TempDir::new("v09-reuse");
    let root = dir.path();
    let Admission::New(ticket) =
        Ticket::begin_submitted(root, "scope", "id", &"old", "first", None).unwrap()
    else {
        panic!()
    };
    ticket.confirm(200).unwrap();
    expire_confirmations(root);
    let legacy = TempDir::new("v09-reuse-writer");
    let path = root.join(JOURNAL);
    let export = legacy.path().join(JOURNAL);
    fs::copy(&path, &export).unwrap();
    let claim = |dir: &Path| Ticket::begin_submitted(dir, "scope", "id", &"new", "second", None);
    assert!(matches!(claim(legacy.path()).unwrap(), Admission::New(_)));
    fs::copy(export, path).unwrap();
    reconcile(root).unwrap();
    assert!(matches!(claim(root).unwrap(), Admission::Replay(r) if r.root == "second"));
}

#[test]
fn v09_resolves_unknown_peer_but_cannot_reverse_confirmation() {
    use super::{Admission, JOURNAL, Phase, Ticket, decode_journal, reconcile};
    let dir = TempDir::new("v09-peer");
    let root = dir.path();
    let claim = || Ticket::begin_submitted(root, "delegate/p", "id", &"body", "child", None);
    let Admission::New(ticket) = claim().unwrap() else {
        panic!()
    };
    ticket.bind_peer("peer.test", 8444, None).unwrap();
    ticket.unknown().unwrap();
    let path = root.join(JOURNAL);
    let unknown = fs::read(&path).unwrap();
    let legacy = TempDir::new("v09-peer-writer");
    let export = legacy.path().join(JOURNAL);
    fs::write(&export, &unknown).unwrap();
    Ticket::lookup(legacy.path(), &decode_journal(&unknown).unwrap().entries[0])
        .resolve_peer(200)
        .unwrap();
    fs::copy(export, &path).unwrap();
    reconcile(root).unwrap();
    assert!(matches!(claim().unwrap(), Admission::Replay(r) if r.phase == Phase::Confirmed));
    fs::write(path, unknown).unwrap();
    assert!(reconcile(root).is_err());
}

#[test]
fn v09_only_matching_spill_can_replace_inline_unknown() {
    use super::{Admission, JOURNAL, Phase, Ticket, decode_journal, overflow_path, reconcile};
    for matching in [true, false] {
        let dir = TempDir::new("v09-spill");
        let root = dir.path();
        let claim = || Ticket::begin_submitted(root, "scope", "id", &"body", "original", None);
        let Admission::New(ticket) = claim().unwrap() else {
            panic!()
        };
        ticket.unknown().unwrap();
        let path = root.join(JOURNAL);
        let read = || decode_journal(&fs::read(&path).unwrap()).unwrap().entries;
        let mut row = read().pop().unwrap();
        if !matching {
            row.root = "different".into();
        }
        fs::write(
            overflow_path(root, &row.key),
            serde_json::to_vec(&row).unwrap(),
        )
        .unwrap();
        fs::write(&path, br#"{"version":1,"entries":[]}"#).unwrap();
        reconcile(root).unwrap();
        assert_eq!(read().is_empty(), matching);
        assert!(matches!(claim().unwrap(), Admission::Replay(r)
            if r.phase == Phase::OutcomeUnknown && r.root == "original"));
    }
}
