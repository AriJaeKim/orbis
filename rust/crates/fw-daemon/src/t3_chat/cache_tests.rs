use super::*;
use crate::storage::tests::TempDir;
use std::cell::Cell;

/// Release the database before the folder is deleted.
struct Folder(TempDir);

impl Drop for Folder {
    fn drop(&mut self) {
        cache::forget(self.0.path());
    }
}

fn folder() -> (Folder, Connection) {
    let dir = Folder(TempDir::new("t3-read-cache"));
    let db = Connection::open(dir.0.path().join("statev2.sqlite")).unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);").unwrap();
    (dir, db)
}

struct Reads<'a> {
    dir: &'a Path,
    computed: Cell<u32>,
}

impl Reads<'_> {
    fn get(&self, key: &str, status: u16, during: impl FnOnce()) -> Response {
        cache::read(self.dir, key.into(), || {
            self.computed.set(self.computed.get() + 1);
            let db = open(self.dir).unwrap();
            let count: i64 = db.query_row("SELECT count(*) FROM t", [], |row| row.get(0)).unwrap();
            during();
            json_response(status, &json!({"count":count}))
        })
    }

    fn count(&self) -> i64 {
        let body = self.get("k", 200, || ()).body;
        serde_json::from_slice::<Value>(&body).unwrap()["count"].as_i64().unwrap()
    }
}

#[test]
fn an_answer_is_computed_once_per_commit() {
    let (dir, db) = folder();
    let reads = Reads { dir: dir.0.path(), computed: Cell::new(0) };
    assert_eq!((reads.count(), reads.count(), reads.count()), (1, 1, 1));
    assert_eq!(reads.computed.get(), 1);
    db.execute("INSERT INTO t VALUES(2)", []).unwrap();
    assert_eq!((reads.count(), reads.count()), (2, 2));
    assert_eq!(reads.computed.get(), 2);
    reads.get("other", 200, || ());
    assert_eq!(reads.computed.get(), 3);
    cache::forget(dir.0.path());
    assert_eq!(reads.count(), 2);
    assert_eq!(reads.computed.get(), 4);
}

#[test]
fn a_commit_during_a_read_discards_the_older_answer() {
    let (dir, db) = folder();
    let reads = Reads { dir: dir.0.path(), computed: Cell::new(0) };
    reads.get("k", 200, || { db.execute("INSERT INTO t VALUES(2)", []).unwrap(); });
    assert_eq!(reads.count(), 2);
    // Forgetting during a read has the same effect, even though the database did not change.
    cache::forget(dir.0.path());
    let before = reads.computed.get();
    reads.get("k", 200, || cache::forget(dir.0.path()));
    reads.count();
    assert_eq!(reads.computed.get(), before + 2);
}

#[test]
fn failures_are_never_kept() {
    let (dir, _db) = folder();
    let reads = Reads { dir: dir.0.path(), computed: Cell::new(0) };
    for _ in 0..2 {
        assert_eq!(reads.get("k", 404, || ()).status, 404);
    }
    assert_eq!(reads.computed.get(), 2);
}

#[test]
fn a_replaced_database_is_read_again() {
    let (dir, db) = folder();
    let reads = Reads { dir: dir.0.path(), computed: Cell::new(0) };
    assert_eq!(reads.count(), 1);
    drop(db);
    // Windows allows the replacement only after the handle is released.
    cache::forget(dir.0.path());
    std::fs::remove_file(dir.0.path().join("statev2.sqlite")).unwrap();
    let db = Connection::open(dir.0.path().join("statev2.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE t(x)").unwrap();
    assert_eq!(reads.count(), 0);
}
