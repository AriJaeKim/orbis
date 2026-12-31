use super::*;

#[test]
fn new_and_legacy_shards_keep_their_layout_across_repopulation() {
    for legacy in [false, true] {
        let root = temp_root(if legacy {
            "rag-rowid"
        } else {
            "rag-without-rowid"
        });
        let path = root.join("symbols.vectors.sqlite3");
        let key = json!({"domain":"symbols"});
        if legacy {
            Connection::open(&path)
                .unwrap()
                .execute_batch(
                    "PRAGMA journal_mode=DELETE;
                     CREATE TABLE collection_info(dimensions INTEGER, model TEXT);
                     INSERT INTO collection_info VALUES(2,'org/demo');
                     CREATE TABLE vectors(scope TEXT,digest TEXT,vec BLOB,PRIMARY KEY(scope,digest));
                     INSERT INTO vectors VALUES('model','old',zeroblob(8));",
                )
                .unwrap();
        }
        for pass in 0..2 {
            put(&root, &key, "old", [0., 1.]);
            put(&root, &key, "fresh", [0., 1.]);
            put(&root, &key, "fresh", [1., 0.]);
            let hits = run(&root, query(None, &["symbols"]), false).unwrap();
            assert_eq!(hits["hits"][0]["digest"], "fresh");
            assert_eq!(rag_sqlite::vector_stats(&path).unwrap().rows, Some(2));

            let db = Connection::open(&path).unwrap();
            let mode: String = db
                .pragma_query_value(None, "journal_mode", |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            let without_rowid: bool = db
                .query_row(
                    "SELECT wr FROM pragma_table_list WHERE name='vectors'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(without_rowid, !legacy);
            configure_vector_writer(&db).unwrap();
            let sync: i64 = db
                .pragma_query_value(None, "synchronous", |r| r.get(0))
                .unwrap();
            assert_eq!(sync, 1); // NORMAL is connection-local.
            if pass == 0 {
                // Simulate clearing embeddings before replaying collection upserts.
                assert_eq!(db.execute("DELETE FROM vectors", []).unwrap(), 2);
            }
        }
    }
}

#[test]
fn blocked_legacy_wal_switch_keeps_full_sync_until_retry() {
    let root = temp_root("rag-wal-retry");
    let path = root.join("docs.vectors.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode=DELETE; CREATE TABLE vectors(digest TEXT)")
        .unwrap();
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT * FROM vectors")
        .unwrap();
    let sync = || {
        db.pragma_query_value(None, "synchronous", |r| r.get::<_, i64>(0))
            .unwrap()
    };
    configure_vector_writer(&db).unwrap();
    assert_eq!(sync(), 2); // FULL
    reader.execute_batch("COMMIT").unwrap();
    configure_vector_writer(&db).unwrap();
    assert_eq!(sync(), 1); // NORMAL
}
