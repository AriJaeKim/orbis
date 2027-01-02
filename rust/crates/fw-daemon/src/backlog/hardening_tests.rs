use super::*;
use crate::storage::tests::{TempDir, create_dir_redirect, remove_dir_redirect};

fn pragma(db: &Connection, name: &str) -> i64 {
    db.pragma_query_value(None, name, |r| r.get(0)).unwrap()
}

fn assert_hardened(db: &Connection, query_only: i64) {
    assert_eq!(pragma(db, "trusted_schema"), 0);
    assert_eq!(pragma(db, "foreign_keys"), 1);
    assert_eq!(pragma(db, "query_only"), query_only);
}

#[test]
fn every_ledger_open_is_hardened() {
    let root = TempDir::new("backlog-pragma");
    let dir = root.path();
    assert_hardened(&Ledger::open(dir).unwrap().0, 0);
    // A second open takes the existing-schema path.
    assert_hardened(&Ledger::open_fenced(dir, 1).unwrap().0, 0);
    let shared = Ledger::shared(dir).unwrap();
    assert_hardened(&shared.lock().unwrap().0, 0);
    assert_hardened(&Ledger::open_refill_cache(dir).unwrap().0, 0);
    let readonly = Ledger::open_readonly(dir, 100).unwrap();
    assert_hardened(&readonly, 1);
    // `query_only` also blocks the TEMP writes a read-only file open would allow.
    assert!(
        readonly
            .execute_batch("CREATE TEMP TABLE probe(x)")
            .is_err()
    );
}

fn assert_ledger_refused(dir: &Path) {
    assert!(matches!(Ledger::open(dir), Err(Error::Unavailable)));
    assert!(matches!(Ledger::shared(dir), Err(Error::Unavailable)));
    assert!(matches!(
        Ledger::open_refill_cache(dir),
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        Ledger::open_readonly(dir, 100),
        Err(Error::Unavailable)
    ));
}

#[test]
fn redirected_ledger_paths_are_refused_without_touching_the_target() {
    let root = TempDir::new("backlog-redirect");
    let target = root.path().join("target");
    std::fs::create_dir(&target).unwrap();
    drop(Ledger::open(&target).unwrap());
    let database = target.join("backlog.sqlite3");
    let before = std::fs::read(&database).unwrap();

    let linked = root.path().join("linked");
    create_dir_redirect(&linked, &target).unwrap();
    assert_ledger_refused(&linked);
    remove_dir_redirect(&linked);

    for (index, suffix) in ["", "-wal", "-shm", "-journal"].iter().enumerate() {
        let dir = root.path().join(format!("case-{index}"));
        std::fs::create_dir(&dir).unwrap();
        if !suffix.is_empty() {
            std::fs::copy(&database, dir.join("backlog.sqlite3")).unwrap();
        }
        let link = dir.join(format!("backlog.sqlite3{suffix}"));
        create_dir_redirect(&link, &target).unwrap();
        assert_ledger_refused(&dir);
        remove_dir_redirect(&link);
    }
    assert_eq!(std::fs::read(&database).unwrap(), before);
}
