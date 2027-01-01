use super::*;
use crate::storage::tests::TempDir;

#[test]
fn one_bit_quantization_achieves_exact_32x_size_invariant() {
    let embedding: Vec<f32> = (0..384)
        .map(|i| if i % 2 == 0 { 0.5 } else { -0.5 })
        .collect();
    let bin = BinaryVector::from_f32(&embedding).unwrap();
    assert_eq!(bin.dims(), 384);
    assert_eq!(bin.f32_byte_size(), 1536);
    assert_eq!(bin.packed_byte_size(), 48);
    assert_eq!(bin.f32_byte_size() / bin.packed_byte_size(), 32);
}

#[test]
fn hamming_distance_and_similarity_rank_closer_vectors_higher() {
    let q = BinaryVector::from_f32(&[1.0, 1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0]).unwrap();
    let identical =
        BinaryVector::from_f32(&[0.2, 0.9, 0.1, 0.4, -0.3, -0.8, -0.1, -0.5]).unwrap();
    let one_flip =
        BinaryVector::from_f32(&[1.0, 1.0, 1.0, -1.0, -1.0, -1.0, -1.0, -1.0]).unwrap();
    let opposite =
        BinaryVector::from_f32(&[-1.0, -1.0, -1.0, -1.0, 1.0, 1.0, 1.0, 1.0]).unwrap();

    assert_eq!(q.hamming_distance(&identical).unwrap(), 0);
    assert_eq!(q.hamming_distance(&one_flip).unwrap(), 1);
    assert_eq!(q.hamming_distance(&opposite).unwrap(), 8);
    assert!((q.similarity(&identical).unwrap() - 1.0).abs() < 1e-6);
    assert!((q.similarity(&opposite).unwrap() + 1.0).abs() < 1e-6);
    assert!(q.similarity(&identical).unwrap() > q.similarity(&one_flip).unwrap());
    assert!(q.similarity(&one_flip).unwrap() > q.similarity(&opposite).unwrap());
}

fn sample_meta(id: &str, proj: &str, path: &str, sym: &str, snip: &str) -> BinaryRecordMeta {
    BinaryRecordMeta {
        id: id.into(), project_id: proj.into(), source: proj.into(), path: path.into(),
        symbol: sym.into(), kind: "function".into(), snippet: snip.into(),
    }
}

#[test]
fn rejects_invalid_vectors_fail_closed() {
    assert_eq!(BinaryVector::from_f32(&[]), Err(BinaryCompactError::EmptyVector));
    assert_eq!(BinaryVector::from_f32(&[1.0, f32::NAN]), Err(BinaryCompactError::NonFiniteComponent));
    assert_eq!(BinaryVector::from_f32(&[f32::INFINITY]), Err(BinaryCompactError::NonFiniteComponent));
    assert_eq!(BinaryVector::from_f32(&vec![1.0; MAX_BINARY_DIMS + 1]), Err(BinaryCompactError::TooManyDimensions));
}

#[test]
fn top_k_evicts_later_paths_and_keeps_the_minimum_one_result() {
    let dir = TempDir::new("fw-binary-top-k");
    let store = BinaryCompactStore::for_state_dir(dir.path());
    for path in ["c", "b", "a", "z"] {
        let meta = sample_meta(path, "project", path, "symbol", "snippet");
        store
            .upsert_text(&meta, "same query", DEFAULT_BINARY_DIMS, 1)
            .unwrap();
    }
    let hits = store.search_text("same query", None, 2).unwrap();
    assert_eq!(
        hits.iter().map(|h| h.path.as_str()).collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert_eq!(store.search_text("same query", None, 0).unwrap().len(), 1);
}

#[test]
fn binary_search_bounds_results_and_ignores_malformed_rows() {
    let dir = TempDir::new("binary-search-bounds");
    let store = BinaryCompactStore::for_state_dir(dir.path());
    let vector = BinaryVector::from_f32(&[1.0; 8]).unwrap();
    for i in 0..40 {
        let id = format!("{i:02}");
        store
            .upsert_binary(&sample_meta(&id, "demo", &id, "x", "y"), &vector, 1)
            .unwrap();
    }
    store
        .0
        .pool
        .write(|db| {
            db.execute(
                "UPDATE binary_vectors SET bits=zeroblob(4096) WHERE id='00'",
                [],
            )?;
            db.execute(
                "UPDATE binary_vectors SET snippet=? WHERE id='01'",
                ["x".repeat(MAX_FIELD_BYTES + 1)],
            )?;
            Ok(())
        })
        .unwrap();
    let hits = store
        .search_bits(&vector, Some("demo"), usize::MAX)
        .unwrap();
    assert_eq!(hits.len(), crate::rag_sqlite::MAX_QUERY_TOP_K);
    assert_eq!(hits[0].path, "02");
}

#[test]
fn sqlite_store_persists_ranks_and_scopes_by_project() {
    let dir = TempDir::new("fw-binary-compact-store");
    let store = BinaryCompactStore::for_state_dir(dir.path());
    assert_eq!(store.count().unwrap(), 0);
    let ts = 1_765_000_000_000;
    let meta_a = sample_meta("orbis:src/auth.rs", "orbis", "src/auth.rs", "verify_bearer_token", "Verifies bearer authentication token");
    let meta_b = sample_meta("orbis:src/theme.rs", "orbis", "src/theme.rs", "render_palette", "Renders dark mode color palette");
    let meta_other = sample_meta("other:src/auth.rs", "other", "src/auth.rs", "verify_bearer_token", "Verifies bearer authentication token");
    store.upsert_text(&meta_a, "verify bearer authentication token session", DEFAULT_BINARY_DIMS, ts).unwrap();
    store.upsert_text(&meta_b, "render dark mode color palette css", DEFAULT_BINARY_DIMS, ts).unwrap();
    store.upsert_text(&meta_other, "verify bearer authentication token session", DEFAULT_BINARY_DIMS, ts).unwrap();

    // Close the shared pool, then reload from disk to confirm persistence.
    drop(store);
    let reloaded = BinaryCompactStore::for_state_dir(dir.path());
    assert_eq!(reloaded.count().unwrap(), 3);
    let hits = reloaded.search_text("bearer authentication token", Some("orbis"), 5).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path, "src/auth.rs");
    assert!(hits.iter().all(|h| h.source == "orbis"));
    let noise = reloaded.search_text("quantum xylophone astrophysics giraffe", Some("orbis"), 5).unwrap();
    assert!(noise.is_empty(), "unrelated noise should be filtered: {noise:?}");
}

#[test]
fn sync_from_symbols_db_disambiguates_same_name_lines_and_prunes_deleted_rows() {
    let dir = TempDir::new("fw-binary-compact-sync-prune");
    let symbols_db = dir.path().join("symbols.sqlite3");
    let conn = Connection::open(&symbols_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE symbols (repo TEXT, file TEXT, name TEXT, kind TEXT,
             start_line INTEGER, signature TEXT, doc_summary TEXT);
         INSERT INTO symbols VALUES ('orbis', 'src/lib.rs', 'new', 'fn', 10, 'fn new()', 'alpha');
         INSERT INTO symbols VALUES ('orbis', 'src/lib.rs', 'new', 'fn', 50, 'fn new()', 'beta');",
    ).unwrap();

    let store = BinaryCompactStore::for_state_dir(dir.path());
    let first = store.sync_delta_from_symbols_db(&symbols_db, 100).unwrap();
    assert_eq!((first.total, first.upserted, first.skipped, first.pruned), (2, 2, 0, 0));
    // Second sync with zero changes is a pure delta no-op.
    let noop = store.sync_delta_from_symbols_db(&symbols_db, 150).unwrap();
    assert_eq!((noop.total, noop.upserted, noop.skipped, noop.pruned), (2, 0, 2, 0));

    // Delete one symbol and verify sync prunes it.
    conn.execute("DELETE FROM symbols WHERE start_line = 50", []).unwrap();
    assert_eq!(store.sync_from_symbols_db(&symbols_db, 200).unwrap(), 1);
    assert_eq!(store.count().unwrap(), 1);

    // More rows than one page holds.
    conn.execute_batch(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<1200)
         INSERT INTO symbols SELECT 'orbis','src/many.rs','f','fn',i,'fn f()','' FROM n;",
    ).unwrap();
    assert_eq!(store.sync_from_symbols_db(&symbols_db, 250).unwrap(), 1201);
    assert_eq!(store.count().unwrap(), 1201);

    // Empty symbols table prunes all remaining rows.
    conn.execute("DELETE FROM symbols", []).unwrap();
    assert_eq!(store.sync_from_symbols_db(&symbols_db, 300).unwrap(), 0);
    assert_eq!(store.count().unwrap(), 0);
    let leftover = store.0.pool.write(|conn| conn.table_exists(Some("temp"), "_sync_live"));
    assert!(!leftover.unwrap());
}

#[test]
fn sync_rejects_oversized_fields_before_pruning_the_previous_index() {
    let root = TempDir::new("rag-binary-sync-budget");
    let path = root.path().join("symbols.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE symbols(repo,file,name,kind,signature,doc_summary);
         INSERT INTO symbols VALUES('demo','lib.rs','example','fn','fn example()','')",
    )
    .unwrap();
    let store = BinaryCompactStore::for_state_dir(root.path());
    assert_eq!(store.sync_from_symbols_db(&path, 1).unwrap(), 1);
    db.execute(
        "UPDATE symbols SET file=?",
        ["x".repeat(MAX_FIELD_BYTES + 1)],
    )
    .unwrap();
    assert_eq!(
        store.sync_from_symbols_db(&path, 2),
        Err(BinaryCompactError::StoreUnavailable)
    );
    assert_eq!(store.count().unwrap(), 1);
}

#[test]
fn stores_on_one_path_share_a_pool_until_the_last_one_closes() {
    let dir = TempDir::new("fw-binary-compact-shared");
    let first = BinaryCompactStore::for_state_dir(dir.path());
    let second = BinaryCompactStore::for_state_dir(dir.path());
    assert!(Arc::ptr_eq(&first.0, &second.0));
    let other = BinaryCompactStore::for_state_dir(&dir.path().join("other"));
    assert!(!Arc::ptr_eq(&first.0, &other.0));
    let closed = Arc::downgrade(&first.0);
    drop((first, second));
    assert!(closed.upgrade().is_none());
}

#[test]
fn an_upsert_waits_for_a_running_sync() {
    let dir = TempDir::new("fw-binary-compact-turn");
    let store = BinaryCompactStore::for_state_dir(dir.path());
    let writer = BinaryCompactStore::for_state_dir(dir.path());
    let meta = sample_meta("a", "p", "a.rs", "a", "a");
    std::thread::scope(|scope| {
        let turn = store.sync_turn();
        let upsert = scope.spawn(|| writer.upsert_text(&meta, "a", DEFAULT_BINARY_DIMS, 1));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(store.count().unwrap(), 0);
        drop(turn);
        upsert.join().unwrap().unwrap();
    });
    assert_eq!(store.count().unwrap(), 1);
}

#[test]
fn sync_avoids_id_collision_with_colons_in_repo_file_and_name() {
    assert_ne!(
        binary_symbol_id("a", "b:c", "d", 0),
        binary_symbol_id("a:b", "c", "d", 0)
    );
    assert_ne!(
        binary_symbol_id("orbis", "C:/src/lib.rs", "foo::bar", 0),
        binary_symbol_id("orbis:C", "/src/lib.rs", "foo::bar", 0)
    );

    let dir = TempDir::new("fw-binary-compact-colon-ids");
    let symbols_db = dir.path().join("symbols.sqlite3");
    let conn = Connection::open(&symbols_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE symbols (repo TEXT, file TEXT, name TEXT, kind TEXT,
             signature TEXT, doc_summary TEXT);
         INSERT INTO symbols VALUES ('a', 'b:c', 'd', 'fn', 'fn d()', 'first');
         INSERT INTO symbols VALUES ('a:b', 'c', 'd', 'fn', 'fn d()', 'second');
         INSERT INTO symbols VALUES ('orbis', 'C:/src/lib.rs', 'foo::bar', 'fn', 'fn bar()', 'third');
         INSERT INTO symbols VALUES ('orbis:C', '/src/lib.rs', 'foo::bar', 'fn', 'fn bar()', 'fourth');",
    )
    .unwrap();

    let store = BinaryCompactStore::for_state_dir(dir.path());
    let first = store.sync_delta_from_symbols_db(&symbols_db, 100).unwrap();
    assert_eq!(
        (first.total, first.upserted, first.skipped, first.pruned),
        (4, 4, 0, 0)
    );
    assert_eq!(store.count().unwrap(), 4);

    let second = store.sync_delta_from_symbols_db(&symbols_db, 200).unwrap();
    assert_eq!(
        (second.total, second.upserted, second.skipped, second.pruned),
        (4, 0, 4, 0)
    );
}

#[test]
fn sync_recomputes_rows_when_digest_version_or_dims_prefix_changes() {
    let dir = TempDir::new("fw-binary-compact-digest-prefix");
    let symbols_db = dir.path().join("symbols.sqlite3");
    let conn = Connection::open(&symbols_db).unwrap();
    conn.execute_batch(
        "CREATE TABLE symbols (repo TEXT, file TEXT, name TEXT, kind TEXT,
             signature TEXT, doc_summary TEXT, embed_digest TEXT);
         INSERT INTO symbols VALUES ('orbis', 'src/rag.rs', 'query', 'fn', 'fn query()', 'docs', 'raw_abc123');",
    )
    .unwrap();

    let store = BinaryCompactStore::for_state_dir(dir.path());
    let first = store.sync_delta_from_symbols_db(&symbols_db, 100).unwrap();
    assert_eq!((first.total, first.upserted, first.skipped), (1, 1, 0));

    let expected_digest = format!("simhash-v1:{DEFAULT_BINARY_DIMS}:raw_abc123");
    let read_digest = || -> String {
        store
            .0
            .pool
            .read(|c| c.query_row("SELECT digest FROM binary_sync_digests", [], |r| r.get(0)))
            .unwrap()
            .unwrap()
    };
    assert_eq!(read_digest(), expected_digest);

    // Mutate stored digest to legacy unprefixed, different dims, and different version.
    for stale in [
        "raw_abc123",
        "simhash-v1:256:raw_abc123",
        "simhash-v0:384:raw_abc123",
    ] {
        store
            .0
            .pool
            .write(|c| {
                c.execute("UPDATE binary_sync_digests SET digest = ?1", [stale])?;
                Ok(())
            })
            .unwrap();
        let resync = store.sync_delta_from_symbols_db(&symbols_db, 200).unwrap();
        assert_eq!(
            (resync.total, resync.upserted, resync.skipped, resync.pruned),
            (1, 1, 0, 0),
            "stale digest {stale:?} must trigger re-sync"
        );
        assert_eq!(read_digest(), expected_digest);
    }
}
