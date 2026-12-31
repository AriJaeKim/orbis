use super::*;
use crate::{
    rag_sqlite::{regular_file_bytes_no_follow, sqlite_db_and_wal_bytes},
    storage::tests::{RedirectGuard, temp_root},
};

/// Minimal valid inventory: schema plus one symbol mirrored into the FTS table.
fn seeded_index(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("symbols.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    db.execute_batch("PRAGMA journal_mode=WAL;").ok();
    path
}

fn fts_rows(path: &Path) -> i64 {
    Connection::open(path)
        .unwrap()
        .query_row("SELECT count(*) FROM symbols_fts", [], |r| r.get(0))
        .unwrap()
}

fn insert_fts(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<usize> {
    tx.execute(
        "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
        [],
    )
}

#[test]
fn automerge_is_persisted_on_first_write_and_reopen_without_replacing_content() {
    let root = temp_root("rag-automerge");
    let symbols = seeded_index(&root);
    let docs = root.join("docs.sqlite3");
    Connection::open(&docs)
        .unwrap()
        .execute_batch(
            "CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
             INSERT INTO chunks_fts(chunks_fts,rank) VALUES('automerge',0);
             INSERT INTO chunks_fts(body) VALUES('retained');",
        )
        .unwrap();
    for (path, kind, table) in [
        (symbols, IndexKind::Symbols, "symbols_fts"),
        (docs, IndexKind::Docs, "chunks_fts"),
    ] {
        for pass in 0..2 {
            let deadline = Instant::now() + Duration::from_secs(5);
            write_immediate(&path, deadline, "t", kind, |tx| {
                if pass == 0 && kind == IndexKind::Symbols {
                    tx.execute("INSERT INTO symbols_fts(name) VALUES('retained')", [])?;
                }
                Ok(())
            })
            .unwrap();
            let db = Connection::open(&path).unwrap();
            let threshold: i64 = db
                .query_row(
                    &format!("SELECT v FROM {table}_config WHERE k='automerge'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(threshold, AUTOMERGE_SEGMENTS);
            let hits: i64 = db
                .query_row(
                    &format!("SELECT count(*) FROM {table} WHERE {table} MATCH 'retained'"),
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(hits, 1);
        }
    }
}

#[test]
fn sync_allows_a_competing_writer_during_discovery_and_retries_a_stale_snapshot() {
    let root = crate::storage::tests::temp_root("sync-writer");
    let path = seeded_index(&root);
    let other = Connection::open(&path).unwrap();
    other.pragma_update(None, "journal_mode", "WAL").unwrap();
    other.busy_timeout(Duration::ZERO).unwrap();
    let mut attempts = 0;
    sync_index(&path, Instant::now() + Duration::from_secs(5), |tx| {
        attempts += 1;
        if attempts == 1 {
            other.execute_batch("CREATE TABLE concurrent_change(x)")?;
        }
        tx.execute_batch("CREATE TABLE committed_change(x)")
    })
    .unwrap();
    assert_eq!(attempts, 2);
    drop(other);
    assert!(
        Connection::open(&path)
            .unwrap()
            .table_exists(None, "committed_change")
            .unwrap()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn write_index_commits_then_maintains_without_locking_the_db() {
    let dir = temp_root("rag-maintain-commit");
    let path = seeded_index(&dir);
    let deadline = Instant::now() + Duration::from_secs(30);
    let wrote = write_immediate(&path, deadline, "t", IndexKind::Symbols, insert_fts).unwrap();
    assert_eq!(wrote, 1);
    assert_eq!(fts_rows(&path), 1);
    // A second writer must get the lock immediately after maintenance returned.
    let other = Connection::open(&path).unwrap();
    other.busy_timeout(Duration::from_millis(0)).unwrap();
    other
        .execute_batch("BEGIN IMMEDIATE; COMMIT;")
        .expect("db must not stay locked after maintenance");
}

#[test]
fn maintenance_runs_optimize_and_passive_checkpoint_on_wal_db() {
    let dir = temp_root("rag-maintain-steps");
    let path = seeded_index(&dir);
    let mut db = Connection::open(&path).unwrap();
    let mode: String = db
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    db.execute(
        "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
        [],
    )
    .unwrap();
    let outcome = run_post_commit_maintenance(&mut db, Instant::now() + Duration::from_secs(30));
    assert_eq!(
        outcome,
        MaintenanceOutcome {
            optimized: true,
            checkpointed: true
        }
    );
    let (busy, _log, _done): (i64, i64, i64) = db
        .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .unwrap();
    assert_eq!(busy, 0, "no reader should block a passive checkpoint");
}

#[test]
fn maintenance_is_skipped_once_the_deadline_has_passed() {
    let dir = temp_root("rag-maintain-skip");
    let path = seeded_index(&dir);
    let mut db = Connection::open(&path).unwrap();
    let outcome = run_post_commit_maintenance(&mut db, Instant::now());
    assert_eq!(outcome, MaintenanceOutcome::default());
}

#[test]
fn write_index_succeeds_with_a_tight_deadline() {
    let dir = temp_root("rag-maintain-tight");
    let path = seeded_index(&dir);
    // Plenty for the tiny write, but nowhere near the maintenance budget.
    let deadline = Instant::now() + Duration::from_millis(250);
    let result = write_immediate(&path, deadline, "t", IndexKind::Symbols, insert_fts);
    // Either the write finished (maintenance best-effort) or it hit its own timeout;
    // maintenance itself must never turn a committed write into an error.
    match result {
        Ok(1) => assert_eq!(fts_rows(&path), 1),
        Err("t") => assert_eq!(fts_rows(&path), 0),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn maintenance_tolerates_a_reader_holding_the_wal() {
    let dir = temp_root("rag-maintain-reader");
    let path = seeded_index(&dir);
    let mut writer = Connection::open(&path).unwrap();
    writer
        .query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0))
        .unwrap();
    writer
        .execute(
            "INSERT INTO symbols_fts(name,signature,doc_summary,path) VALUES('a','b','c','d')",
            [],
        )
        .unwrap();
    let reader = Connection::open(&path).unwrap();
    reader
        .execute_batch("BEGIN; SELECT count(*) FROM symbols_fts;")
        .unwrap();
    // Passive checkpoint must return promptly and leave both connections usable.
    let started = Instant::now();
    run_post_commit_maintenance(&mut writer, Instant::now() + Duration::from_secs(30));
    assert!(started.elapsed() < Duration::from_secs(5));
    reader.execute_batch("COMMIT;").unwrap();
}

#[test]
fn db_and_wal_bytes_report_real_sizes_and_none_when_unavailable() {
    let dir = temp_root("rag-maintain-bytes");
    let db = dir.join("symbols.sqlite3");
    assert_eq!(
        sqlite_db_and_wal_bytes(&db),
        (None, None),
        "missing is not 0"
    );
    std::fs::write(&db, b"0123456789").unwrap();
    assert_eq!(sqlite_db_and_wal_bytes(&db), (Some(10), None));
    let wal = dir.join("symbols.sqlite3-wal");
    std::fs::write(&wal, b"").unwrap();
    assert_eq!(
        sqlite_db_and_wal_bytes(&db),
        (Some(10), Some(0)),
        "a real empty WAL is a genuine zero"
    );
    std::fs::write(&wal, vec![0u8; 4096]).unwrap();
    assert_eq!(sqlite_db_and_wal_bytes(&db), (Some(10), Some(4096)));
}

#[test]
fn db_and_wal_bytes_ignore_redirects_and_non_files() {
    let dir = temp_root("rag-maintain-redirect");
    let target = dir.join("target");
    std::fs::create_dir(&target).unwrap();
    let link = dir.join("symbols.sqlite3");
    let _guard = RedirectGuard::new(link.clone(), &target);
    assert_eq!(regular_file_bytes_no_follow(&link), None);
    assert_eq!(regular_file_bytes_no_follow(&target), None, "directory");
    let wal_link = dir.join("other.sqlite3-wal");
    let _wal_guard = RedirectGuard::new(wal_link, &target);
    std::fs::write(dir.join("other.sqlite3"), b"abc").unwrap();
    assert_eq!(
        sqlite_db_and_wal_bytes(&dir.join("other.sqlite3")),
        (Some(3), None)
    );
}

#[test]
fn rebuild_refills_empty_inventory_even_with_unchanged_hashes() {
    let dir = temp_root("rebuild-source");
    let path = seeded_index(&dir);
    let fixture = crate::rag_indexer::Fixture::new();
    let root = fixture.0.join("src");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn recovered() {}").unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute(
        "INSERT OR REPLACE INTO repos VALUES('demo',?)",
        [root.to_str().unwrap()],
    )
    .unwrap();
    let store = RagPolicyStore::new(&dir);
    let docs = Connection::open(dir.join("docs.sqlite3")).unwrap();
    docs.execute_batch(
        "CREATE TABLE chunks(file TEXT, root TEXT, embed_digest TEXT);
             CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
             INSERT INTO chunks_fts(body) VALUES('retained');",
    )
    .unwrap();
    for force in [true, false] {
        db.execute("DELETE FROM symbols", []).unwrap();
        assert_eq!(rebuild(&path, Some(&store), Some(&dir), force), Ok((1, 0)));
        assert_eq!(fts_rows(&path), 1);
        for (conn, index) in [
            (&db, "symbols_embed_digest"),
            (&docs, "chunks_embed_digest"),
        ] {
            assert!(
                conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='index' AND name=?)",
                    [index],
                    |row| row.get::<_, bool>(0),
                )
                .unwrap()
            );
        }
        let body: String = docs
            .query_row("SELECT body FROM chunks_fts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(body, "retained");
    }
}

const CANARY: &str = "canarywithdrawn7be2a9";

fn canary_copies(path: &Path) -> usize {
    ["", "-wal", "-journal"]
        .iter()
        .flat_map(|suffix| std::fs::read(format!("{}{suffix}", path.display())))
        .map(|bytes| {
            bytes
                .windows(CANARY.len())
                .filter(|w| *w == CANARY.as_bytes())
                .count()
        })
        .sum()
}

#[test]
fn withdrawn_project_and_deleted_file_leave_no_bytes_on_disk() {
    let dir = temp_root("rebuild-withdrawn");
    let path = seeded_index(&dir);
    let fixture = crate::rag_indexer::Fixture::new();
    let root = fixture.0.join("src");
    std::fs::create_dir(&root).unwrap();
    let write = |name: &str, word: &str| {
        let code: String = (0..50)
            .map(|n| format!("pub fn {word}_{n}() {{}}\n"))
            .collect();
        std::fs::write(root.join(format!("{name}.rs")), code).unwrap();
        let text: String = (0..50)
            .map(|n| format!("# {word} {n}\n\n{word}{n}\n\n"))
            .collect();
        std::fs::write(root.join(format!("{name}.md")), text).unwrap();
    };
    write("kept", "kept");
    write("gone", CANARY);
    let register = |sql: &str, args: &[&str]| {
        let db = Connection::open(&path).unwrap();
        db.execute(sql, rusqlite::params_from_iter(args)).unwrap()
    };
    let add = "INSERT OR REPLACE INTO repos VALUES('demo',?)";
    register(add, &[root.to_str().unwrap()]);
    let store = RagPolicyStore::new(&dir);
    let reindex = || crate::rag_indexer::reindex(&path, &store, Some(&dir)).unwrap();

    reindex();
    assert!(canary_copies(&path) >= 100);
    // One file goes while the same sync adds more text than it removes.
    for name in ["gone.rs", "gone.md"] {
        std::fs::remove_file(root.join(name)).unwrap();
    }
    write("new_one", "newer");
    write("new_two", "newest");
    reindex();
    assert_eq!(canary_copies(&path), 0);

    write("gone", CANARY);
    reindex();
    assert!(canary_copies(&path) >= 100);
    assert_eq!(register("DELETE FROM repos WHERE name='demo'", &[]), 1);
    reindex();
    assert_eq!(canary_copies(&path), 0);
}

#[test]
fn interrupted_erase_keeps_the_removal_and_the_next_write_finishes_it() {
    let dir = temp_root("rebuild-erase-retry");
    let path = dir.join("docs.sqlite3");
    let mut db = Connection::open(&path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let write = |sql: &'static str| {
        write_immediate(&path, deadline, "t", IndexKind::Docs, |tx| {
            tx.execute(sql, [])
        })
        .unwrap()
    };
    // `table_exists` trusts the schema a connection has already read, so use a new one.
    let pending = || {
        Connection::open(&path)
            .unwrap()
            .table_exists(None, ERASE_PENDING)
            .unwrap()
    };

    db.execute_batch(&format!(
        "PRAGMA secure_delete=ON; CREATE VIRTUAL TABLE chunks_fts USING fts5(heading,body,path);
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1000)
             INSERT INTO chunks_fts SELECT '','{CANARY}'||i,'' FROM n;
             DELETE FROM chunks_fts; CREATE TABLE {ERASE_PENDING}(pending)"
    ))
    .unwrap();
    db.progress_handler(1, Some(|| true)).unwrap();
    assert!(erase_removed_text(&mut db).is_err());
    db.progress_handler(0, None::<fn() -> bool>).unwrap();
    assert!(pending());
    assert!(canary_copies(&path) > 0);
    write("INSERT INTO chunks_fts VALUES('','other','')");
    assert!(!pending());
    assert_eq!(canary_copies(&path), 0);

    // A write that removes nothing leaves no marker and does not merge.
    let segments = |db: &Connection| {
        let sql = "SELECT count(DISTINCT segid) FROM chunks_fts_idx";
        db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap()
    };
    write("INSERT INTO chunks_fts VALUES('','more','')");
    assert_eq!(segments(&db), 2);
    assert_eq!(write("DELETE FROM chunks_fts WHERE body='more'"), 1);
    assert!(!pending());
    assert_eq!(segments(&db), 1);
}

#[test]
fn rebuild_falls_back_to_sibling_docs_when_symbols_empty() {
    let dir = temp_root("rag-rebuild-docs-fallback");
    let sym_path = seeded_index(&dir);
    let sym_db = Connection::open(&sym_path).unwrap();
    sym_db.execute("DELETE FROM symbols", []).unwrap();

    let docs_path = dir.join("docs.sqlite3");
    let docs_db = Connection::open(&docs_path).unwrap();
    docs_db
            .execute_batch(
                "CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, heading TEXT, text TEXT);
                 CREATE VIRTUAL TABLE chunks_fts USING fts5(heading, body, path);
                 INSERT INTO chunks VALUES (1, 'docs', 'guide.md', 'Intro', 'hello world');
                 INSERT INTO chunks VALUES (2, 'docs', 'notes.txt', 'Notes', 'second chunk');
                 INSERT INTO chunks_fts(heading, body, path) VALUES ('stale', 'obsolete', 'old.md');",
            )
            .unwrap();

    let rebuilt = rebuild(&sym_path, None, None, false)
        .expect("sibling docs.sqlite3 fallback should succeed");
    assert_eq!(rebuilt, (0, 2));

    let hits: i64 = docs_db
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'hello'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(hits, 1);
    let stale: i64 = docs_db
        .query_row(
            "SELECT count(*) FROM chunks_fts WHERE chunks_fts MATCH 'obsolete'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stale, 0);
}
