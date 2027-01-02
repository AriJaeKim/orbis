use super::*;

#[test]
fn large_results_evict_oldest_before_the_entry_count_limit() {
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::TempDir::new("rag-cache-budget");
    let index = dir.path().join("symbols.sqlite3");
    rusqlite::Connection::open(&index)
        .unwrap()
        .execute_batch("CREATE TABLE symbols(name TEXT)")
        .unwrap();
    let cache = SearchCache::default();
    let hit: RawRagProbeHit = serde_json::from_value(serde_json::json!({
        "path":"a.rs","snippet":"x".repeat(MAX_ENTRY_BYTES - 1024)
    }))
    .unwrap();
    for i in 0..40 {
        let key = Key {
            index: &index,
            docs: None,
            terms: &[i.to_string()],
            limit: 1,
            project: None,
            mode: Mode::Excerpts,
        };
        assert_eq!(
            cache
                .get_or_query(key, || Some(vec![hit.clone()]))
                .unwrap()
                .len(),
            1
        );
    }
    let entries = cache.0.lock().unwrap();
    assert_eq!(entries.len(), 32);
    assert_eq!(entries.front().unwrap().terms, ["8"]);
    assert!(entries.iter().map(|e| e.bytes).sum::<usize>() <= MAX_CACHE_BYTES);
    reader::FIXTURE_POOL.take();
}

#[test]
fn lexical_generation_expires_and_tracks_wal_writes() {
    // Keep the same connection across checks despite unrelated parallel queries.
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::temp_root("rag-generations");
    let path = dir.join("symbols.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE symbols(name TEXT, file TEXT);
        CREATE INDEX names ON symbols(name);
        INSERT INTO symbols VALUES ('router', 'first.rs')",
    )
    .unwrap();
    let cache = SearchCache::default();
    let search = || {
        cache
            .query(&path, None, &["router".to_owned()], 1, None)
            .unwrap()
    };
    assert_eq!(search()[0].path, "first.rs");
    let old = cache.0.lock().unwrap().back().unwrap().started;
    assert_eq!(search()[0].path, "first.rs");
    assert_eq!(cache.0.lock().unwrap().back().unwrap().started, old);
    cache.0.lock().unwrap().back_mut().unwrap().started -= TTL;
    assert_eq!(search()[0].path, "first.rs");
    assert!(cache.0.lock().unwrap().back().unwrap().started > old);
    db.execute_batch("UPDATE symbols SET file='second.rs'; CREATE TABLE changed(id INTEGER);")
        .unwrap();
    assert_eq!(search()[0].path, "second.rs");
    db.execute_batch("PRAGMA journal_mode=WAL; UPDATE symbols SET file='wal.rs';")
        .unwrap();
    assert_eq!(search()[0].path, "wal.rs");
    let other = cache
        .query(&path, None, &["router".into()], 2, None)
        .unwrap();
    assert_eq!(other[0].path, "wal.rs");
    assert_eq!(cache.0.lock().unwrap().len(), 2);
    let terms = ["router".to_owned()];
    let key = Key {
        index: &path,
        docs: None,
        terms: &terms,
        limit: 1,
        project: None,
        mode: Mode::Symbols,
    };
    assert!(cache.get_or_query(key, || None).is_none());
    let wal_key = Key {
        index: &path,
        docs: None,
        terms: &terms,
        limit: 1,
        project: None,
        mode: Mode::Excerpts,
    };
    let cached = cache.get_or_query(wal_key, || panic!("expected WAL cache hit"));
    assert_eq!(cached.unwrap()[0].path, "wal.rs");
    db.execute_batch("UPDATE symbols SET file='latest.rs'")
        .unwrap();
    assert_eq!(search()[0].path, "latest.rs");
    reader::FIXTURE_POOL.take();
    drop(db);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn docs_generation_change_evicts_stale_docs_entries_without_dropping_symbol_entries() {
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::temp_root("rag-docs-generations");
    let sym_path = dir.join("symbols.sqlite3");
    let docs_path = dir.join("docs.sqlite3");
    let sym_db = rusqlite::Connection::open(&sym_path).unwrap();
    sym_db
        .execute_batch(
            "CREATE TABLE symbols(name TEXT, file TEXT);
            INSERT INTO symbols VALUES ('router', 'sym.rs');",
        )
        .unwrap();
    let docs_db = rusqlite::Connection::open(&docs_path).unwrap();
    docs_db
        .execute_batch(
            "CREATE TABLE chunks(path TEXT, body TEXT);
            INSERT INTO chunks VALUES ('doc1.md', 'router guide');",
        )
        .unwrap();

    let cache = SearchCache::default();
    let terms = ["router".to_owned()];
    let sample_hit = |p: &str| {
        vec![RawRagProbeHit {
            path: p.into(),
            symbol: String::new(),
            snippet: p.into(),
            source: "orbis".into(),
            kind: "doc".into(),
            lines: 1,
            score: Some(1.0),
            tokens_est: 4,
            file_tokens_est: Some(10),
        }]
    };

    // Insert a symbols-only entry and a docs-bearing entry.
    let sym_key = Key {
        index: &sym_path,
        docs: None,
        terms: &terms,
        limit: 1,
        project: None,
        mode: Mode::Symbols,
    };
    assert_eq!(
        cache.get_or_query(sym_key, || Some(sample_hit("sym.rs"))).unwrap()[0].path,
        "sym.rs"
    );
    let doc_key = Key {
        index: &sym_path,
        docs: Some(&docs_path),
        terms: &terms,
        limit: 1,
        project: None,
        mode: Mode::Probe,
    };
    assert_eq!(
        cache.get_or_query(doc_key, || Some(sample_hit("doc1.md"))).unwrap()[0].path,
        "doc1.md"
    );
    assert_eq!(cache.0.lock().unwrap().len(), 2);

    // Mutate docs.sqlite3 only; symbols generation stays unchanged.
    docs_db
        .execute_batch("UPDATE chunks SET path='doc2.md';")
        .unwrap();
    let refreshed_doc_key = Key {
        index: &sym_path,
        docs: Some(&docs_path),
        terms: &terms,
        limit: 1,
        project: None,
        mode: Mode::Probe,
    };
    assert_eq!(
        cache
            .get_or_query(refreshed_doc_key, || Some(sample_hit("doc2.md")))
            .unwrap()[0]
            .path,
        "doc2.md"
    );
    // Stale doc1.md entry was evicted while sym.rs and fresh doc2.md remain (len == 2).
    let entries = cache.0.lock().unwrap();
    assert_eq!(entries.len(), 2);
    assert!(entries.iter().any(|e| e.hits[0].path == "sym.rs"));
    assert!(entries.iter().any(|e| e.hits[0].path == "doc2.md"));
    assert!(!entries.iter().any(|e| e.hits[0].path == "doc1.md"));
    drop(entries);

    reader::FIXTURE_POOL.take();
    drop(docs_db);
    drop(sym_db);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn lru_eviction_promotes_hits_and_evicts_least_recently_used() {
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::TempDir::new("rag-cache-lru");
    let index = dir.path().join("symbols.sqlite3");
    rusqlite::Connection::open(&index)
        .unwrap()
        .execute_batch("CREATE TABLE symbols(name TEXT)")
        .unwrap();
    let cache = SearchCache::default();
    let hit = |name: &str| {
        vec![RawRagProbeHit {
            path: format!("{name}.rs"),
            symbol: String::new(),
            snippet: name.into(),
            source: "orbis".into(),
            kind: "symbol".into(),
            lines: 1,
            score: Some(1.0),
            tokens_est: 1,
            file_tokens_est: None,
        }]
    };
    fn make_key<'a>(index: &'a Path, terms: &'a [String]) -> Key<'a> {
        Key {
            index,
            docs: None,
            terms,
            limit: 1,
            project: None,
            mode: Mode::Symbols,
        }
    }
    for i in 0..MAX_ENTRIES {
        let term = i.to_string();
        let terms = [term.clone()];
        let res = cache
            .get_or_query(make_key(&index, &terms), || Some(hit(&term)))
            .unwrap();
        assert_eq!(res[0].path, format!("{term}.rs"));
    }
    assert_eq!(cache.0.lock().unwrap().len(), MAX_ENTRIES);
    // Promote entry 0 to MRU; entry 1 becomes the LRU victim.
    let zero = ["0".to_owned()];
    let promoted = cache
        .get_or_query(make_key(&index, &zero), || panic!("entry 0 must hit"))
        .unwrap();
    assert_eq!(promoted[0].path, "0.rs");
    // Insert entry 64 -> evicts entry 1, keeps entry 0.
    let sixty_four = ["64".to_owned()];
    cache
        .get_or_query(make_key(&index, &sixty_four), || Some(hit("64")))
        .unwrap();
    let guard = cache.0.lock().unwrap();
    assert_eq!(guard.len(), MAX_ENTRIES);
    assert_eq!(guard.front().unwrap().terms, ["2"]);
    assert_eq!(guard.back().unwrap().terms, ["64"]);
    drop(guard);
    assert_eq!(
        cache
            .get_or_query(make_key(&index, &zero), || panic!("entry 0 must stay cached"))
            .unwrap()[0]
            .path,
        "0.rs"
    );
    let one = ["1".to_owned()];
    let mut missed = false;
    cache.get_or_query(make_key(&index, &one), || {
        missed = true;
        Some(hit("1"))
    });
    assert!(missed, "entry 1 should have been evicted as LRU");
    reader::FIXTURE_POOL.take();
}

#[test]
fn cache_miss_reuses_stamp_and_detects_concurrent_mutation() {
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::TempDir::new("rag-cache-stamps");
    let sym_path = dir.path().join("symbols.sqlite3");
    let docs_path = dir.path().join("docs.sqlite3");
    let sym_db = rusqlite::Connection::open(&sym_path).unwrap();
    sym_db
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE symbols(name TEXT, file TEXT);
             INSERT INTO symbols VALUES ('router', 'a.rs');",
        )
        .unwrap();
    let docs_db = rusqlite::Connection::open(&docs_path).unwrap();
    docs_db
        .execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE chunks(path TEXT, body TEXT);
             INSERT INTO chunks VALUES ('guide.md', 'router guide');",
        )
        .unwrap();
    let cache = SearchCache::default();
    let terms = ["router".to_owned()];

    // Real miss across index + docs: 2 pre-check stamps + 2 drop-check stamps = 4 (down from 12).
    reader::STAMP_CALLS.set(0);
    let hits = cache.query(&sym_path, Some(&docs_path), &terms, 2, None).unwrap();
    assert!(!hits.is_empty());
    assert_eq!(reader::STAMP_CALLS.get(), 4, "expected 4 stamp() calls on miss");

    // Cache hit across index + docs: only 2 pre-check stamps (down from 4).
    reader::STAMP_CALLS.set(0);
    let cached = cache.query(&sym_path, Some(&docs_path), &terms, 2, None).unwrap();
    assert_eq!(cached.len(), hits.len());
    assert_eq!(reader::STAMP_CALLS.get(), 2, "expected 2 stamp() calls on hit");

    // Mutation during query must prevent caching the stale result.
    let sym_key = Key {
        index: &sym_path,
        docs: None,
        terms: &["stale_probe".to_owned()],
        limit: 1,
        project: None,
        mode: Mode::Symbols,
    };
    let returned = cache.get_or_query(sym_key, || {
        let mut lease = reader::checkout(
            &sym_path,
            Instant::now() + Duration::from_secs(2),
        )
        .unwrap();
        let _ = lease.reader();
        sym_db
            .execute_batch("UPDATE symbols SET file='b.rs';")
            .unwrap();
        drop(lease);
        Some(vec![RawRagProbeHit {
            path: "a.rs".into(),
            symbol: String::new(),
            snippet: "stale".into(),
            source: "orbis".into(),
            kind: "symbol".into(),
            lines: 1,
            score: Some(1.0),
            tokens_est: 1,
            file_tokens_est: None,
        }])
    });
    assert_eq!(returned.unwrap()[0].path, "a.rs");
    let fresh_key = Key {
        index: &sym_path,
        docs: None,
        terms: &["stale_probe".to_owned()],
        limit: 1,
        project: None,
        mode: Mode::Symbols,
    };
    let mut refetched = false;
    cache.get_or_query(fresh_key, || {
        refetched = true;
        None
    });
    assert!(refetched, "stale result produced during concurrent write must not cache");
    assert!(cache.0.lock().unwrap().total_bytes() <= MAX_CACHE_BYTES);
    reader::FIXTURE_POOL.take();
}

#[test]
fn cache_shares_arc_key_and_accounts_for_key_paths() {
    reader::FIXTURE_POOL.set(Some(Default::default()));
    let dir = crate::storage::tests::TempDir::new("rag-cache-key-bytes");
    let sym_path = dir.path().join("symbols.sqlite3");
    let docs_path = dir.path().join("docs.sqlite3");
    for p in [&sym_path, &docs_path] {
        rusqlite::Connection::open(p)
            .unwrap()
            .execute_batch("CREATE TABLE symbols(name TEXT)")
            .unwrap();
    }
    let cache = SearchCache::default();
    let terms = ["alpha".to_owned(), "beta".to_owned()];
    let project = "my-project";
    let hit = RawRagProbeHit {
        path: "src/lib.rs".into(),
        symbol: "alpha".into(),
        snippet: "fn alpha() {}".into(),
        source: "orbis".into(),
        kind: "symbol".into(),
        lines: 1,
        score: Some(1.0),
        tokens_est: 4,
        file_tokens_est: Some(10),
    };
    let key = Key {
        index: &sym_path,
        docs: Some(&docs_path),
        terms: &terms,
        limit: 4,
        project: Some(project),
        mode: Mode::Excerpts,
    };
    cache.get_or_query(key, || Some(vec![hit])).unwrap();
    let guard = cache.0.lock().unwrap();
    let node = guard.nodes[guard.head.unwrap()].as_ref().unwrap();
    assert_eq!(Arc::strong_count(&node.key), 2, "map and node must share one Arc<OwnedKey>");
    let expected_min = size_of::<Option<Node>>()
        + size_of::<(Arc<OwnedKey>, usize)>()
        + size_of::<OwnedKey>()
        + 2 * size_of::<usize>()
        + sym_path.as_os_str().len()
        + docs_path.as_os_str().len()
        + project.len()
        + terms.iter().map(String::len).sum::<usize>();
    assert!(
        guard.total_bytes() >= expected_min,
        "total_bytes {} < expected minimum {expected_min}",
        guard.total_bytes()
    );
    assert!(guard.total_bytes() <= MAX_CACHE_BYTES);
    drop(guard);
    reader::FIXTURE_POOL.take();
}
