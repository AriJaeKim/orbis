#[test]
fn body_without_content_length_is_read_to_eof() {
    let body = embeddings_json(&[0.5, 0.25]);
    let reply = format!("HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n{body}");
    let server = MockServer::start(vec![reply.into_bytes()], Duration::ZERO);
    assert_embed_ok_len(&server, 2);
}

#[test]
fn connection_refused_is_unavailable() {
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.local_addr().unwrap().port()
    };
    let embedder =
        LoopbackHttpQueryEmbedder::new(&format!("http://127.0.0.1:{port}"), MODEL).unwrap();
    assert_eq!(
        embedder.embed(QUERY, OK_BUDGET),
        Err(EmbedError::Unavailable)
    );
}

#[test]
fn oversized_query_text_is_cut_at_a_char_boundary() {
    let text = "é".repeat(MAX_EMBED_INPUT_BYTES);
    let cut = truncate_at_char_boundary(&text, MAX_EMBED_INPUT_BYTES);
    assert_eq!(cut.len(), MAX_EMBED_INPUT_BYTES);
    assert_eq!(
        truncate_at_char_boundary("short", MAX_EMBED_INPUT_BYTES),
        "short"
    );
}

/// `<fw_dir>/index/vectors` shards plus a docs chunk database with two documents.
fn fixture(fw_dir: &Path) {
    let vectors = fw_dir.join(VECTORS_SUBDIR);
    std::fs::create_dir_all(&vectors).unwrap();
    let conn = Connection::open(fw_dir.join("docs.sqlite3")).unwrap();
    conn.execute_batch(
            "CREATE TABLE chunks(id INTEGER PRIMARY KEY, root TEXT, file TEXT, start_line INTEGER,
                end_line INTEGER, text TEXT, token_estimate INTEGER, embed_digest TEXT DEFAULT '');",
        )
        .unwrap();
    for (i, (file, digest, vector)) in [
        ("docs/auth.md", "d-auth", [1.0_f32, 0.0, 0.0, 0.0]),
        ("docs/billing.md", "d-billing", [0.0, 1.0, 0.0, 0.0]),
    ]
    .into_iter()
    .enumerate()
    {
        conn.execute(
            "INSERT INTO chunks VALUES (?1,?4,?2,1,20,'text',80,?3)",
            params![i as i64 + 1, file, digest, PROJECT],
        )
        .unwrap();
        put_for_test(&vectors, Some(PROJECT), "docs", MODEL, digest, &vector);
    }
}

fn provider(fw_dir: &Path, embedder: LoopbackHttpQueryEmbedder) -> CompactCollectionVectorProvider {
    CompactCollectionVectorProvider::for_fw_dir(
        fw_dir,
        Arc::new(embedder),
        Some(&fw_dir.join("symbols.sqlite3")),
    )
    .unwrap()
}

#[test]
fn vector_preview_resolves_shared_digests_by_domain_and_project() {
    let root = temp_root("vector-identity");
    fixture(&root);
    let docs = Connection::open(root.join("docs.sqlite3")).unwrap();
    docs.execute_batch("INSERT INTO chunks VALUES (3,'other','other.md',1,8,'text',42,'d-auth');")
        .unwrap();
    let symbols = Connection::open(root.join("symbols.sqlite3")).unwrap();
    symbols
        .execute_batch(
            "CREATE TABLE symbols(repo TEXT COLLATE NOCASE, file TEXT, start_line INTEGER,
                end_line INTEGER, embed_digest TEXT COLLATE NOCASE);
             INSERT INTO symbols VALUES ('ORBIS','wrong-project.rs',1,2,'d-auth'),
                ('orbis','wrong-digest.rs',1,2,'D-AUTH'), ('orbis','lib.rs',5,7,'d-auth');",
        )
        .unwrap();
    let vector = [1.0, 0.0, 0.0, 0.0];
    for (project, domain) in [
        (PROJECT, "symbols"),
        ("other", "docs"),
        ("other", "symbols"),
        (PROJECT, "threads"),
    ] {
        put_for_test(
            &root.join(VECTORS_SUBDIR),
            Some(project),
            domain,
            MODEL,
            "d-auth",
            &vector,
        );
    }
    let server = MockServer::start(vec![ok_reply(&vector)], Duration::ZERO);
    let provider = provider(&root, server.embedder()).with_cross_project(true);
    let result = provider.search_until(QUERY, Some(PROJECT), true, 10, Instant::now() + OK_BUDGET);
    let VectorSearch::Verified { hits, stale } = result else {
        panic!("{result:?}")
    };
    assert_eq!(
        stale, 0,
        "other projects' documents and symbols are out of scope"
    );
    let mut rows: Vec<_> = hits
        .iter()
        .map(|hit| {
            (
                hit.source.as_str(),
                hit.kind.as_str(),
                hit.path_or_id.as_str(),
            )
        })
        .collect();
    rows.sort_unstable();
    assert_eq!(
        rows,
        [
            (PROJECT, "chunk", "docs/auth.md"),
            (PROJECT, "chunk", "docs/billing.md"),
            (PROJECT, "symbol", "lib.rs"),
        ]
    );
    let symbol = hits.iter().find(|hit| hit.kind == "symbol").unwrap();
    assert_eq!(symbol.snippet, "lines=3 est_tokens=30");

    let result = provider.search_until(QUERY, Some("other"), true, 10, Instant::now() + OK_BUDGET);
    let VectorSearch::Verified { hits, stale } = result else {
        panic!("{result:?}")
    };
    assert_eq!(
        stale, 1,
        "other has a document but no symbol with this digest"
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, "other");
    assert_eq!(hits[0].kind, "chunk");
    assert_eq!(hits[0].path_or_id, "other.md");
    assert_eq!(hits[0].snippet, "lines=8 est_tokens=42");
}

#[test]
fn sanitized_patterns_need_no_preview_and_do_not_mask_stale_documents() {
    const PATTERN: &str = "sanitized:atomic-write";
    const VECTOR: [f32; 4] = [1.0, 0.0, 0.0, 0.0];
    struct Fixed;
    impl QueryEmbedder for Fixed {
        fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
            Ok(QueryEmbedding {
                scope: MODEL.to_owned(),
                vector: VECTOR.to_vec(),
            })
        }
    }

    let root = temp_root("vector-patterns");
    let vectors = root.join(VECTORS_SUBDIR);
    put_for_test(
        &vectors,
        Some("other"),
        "memory_patterns",
        MODEL,
        PATTERN,
        &VECTOR,
    );
    let search = |provider: &CompactCollectionVectorProvider| {
        provider.search_until(QUERY, Some(PROJECT), true, 2, Instant::now() + OK_BUDGET)
    };
    let provider = CompactCollectionVectorProvider::new(&vectors, Arc::new(Fixed), vec![]);
    assert_eq!(
        search(&provider),
        VectorSearch::Fallback(VectorFallbackReason::NoCollection)
    );
    let pattern = RagHitItem {
        source: "memory_patterns".into(),
        path_or_id: PATTERN.into(),
        kind: "pattern".into(),
        score: 1.0,
        snippet: PATTERN.into(),
    };
    assert_eq!(
        search(&provider.with_cross_project(true)),
        VectorSearch::Verified {
            hits: vec![pattern.clone()],
            stale: 0
        }
    );

    fixture(&root);
    put_for_test(&vectors, Some(PROJECT), "docs", MODEL, PATTERN, &VECTOR);
    let provider = CompactCollectionVectorProvider::new(
        vectors,
        Arc::new(Fixed),
        vec![root.join("docs.sqlite3")],
    )
    .with_cross_project(true);
    let result = search(&provider);
    let VectorSearch::Verified { hits, stale } = result else {
        panic!("{result:?}")
    };
    // One missing preview. The lower-ranked billing document is fresh but truncated.
    assert_eq!(stale, 1);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].path_or_id, "docs/auth.md");
    assert_eq!(hits[0].snippet, "lines=20 est_tokens=80");
    assert_eq!(hits[1], pattern);
}

#[test]
fn vector_preview_verifies_global_symbols_without_a_chunks_table() {
    let root = temp_root("vector-symbols-only");
    let vector = [1.0, 0.0];
    put_for_test(
        &root.join(VECTORS_SUBDIR),
        None,
        "symbols",
        MODEL,
        "s",
        &vector,
    );
    let db = Connection::open(root.join("symbols.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE symbols(repo TEXT, file TEXT, embed_digest TEXT);
             INSERT INTO symbols VALUES ('demo','main.rs','s');",
    )
    .unwrap();
    let server = MockServer::start(vec![ok_reply(&vector)], Duration::ZERO);
    let provider = provider(&root, server.embedder());
    let run = || provider.search_until(QUERY, None, false, 1, Instant::now() + OK_BUDGET);
    let result = run();
    let VectorSearch::Verified { hits, stale: 0 } = result else {
        panic!("{result:?}")
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].source, "demo");
    assert_eq!(hits[0].path_or_id, "main.rs");
    db.execute(
        "ALTER TABLE symbols RENAME COLUMN embed_digest TO unavailable",
        [],
    )
    .unwrap();
    assert_eq!(
        run(),
        VectorSearch::Fallback(VectorFallbackReason::SearchFailed)
    );
}

#[test]
fn dynamic_rag_excludes_stale_embeddings_and_reports_remaining_matches() {
    let root = temp_root("vector-receipt");
    fixture(&root);
    let db = Connection::open(root.join("docs.sqlite3")).unwrap();
    let server = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], Duration::ZERO);
    let retriever = CompositeLocalRagRetriever::new()
        .with_vectors(Arc::new(provider(&root, server.embedder())))
        .with_vector_stage_timeout(OK_BUDGET);
    let run = || {
        retriever.retrieve_timed(
            RagEngineKind::Hybrid,
            QUERY,
            Some(PROJECT),
            5,
            false,
            OK_BUDGET,
        )
    };
    assert_eq!(run().1.retrieval.embedding_fresh, Some(true));
    db.execute(
        "UPDATE chunks SET embed_digest='replacement' WHERE file='docs/auth.md'",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO chunks VALUES (3,'other','private.md',1,20,'text',80,'d-auth')",
        [],
    )
    .unwrap();
    let (outcome, times) = run();
    let RagRetrievalOutcome::Hits(hits) = outcome else {
        panic!("{outcome:?}")
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path_or_id, "docs/billing.md");
    assert_eq!(times.retrieval.embedding_fresh, Some(false));
    assert_eq!(times.retrieval.stale_excluded_count, 1);

    // An unreadable preview query cannot establish that any digest is stale.
    db.execute("ALTER TABLE chunks RENAME COLUMN file TO unavailable", [])
        .unwrap();
    let (_, failed) = run();
    assert_eq!(
        failed.vector_fallback_reason,
        Some(VectorFallbackReason::SearchFailed)
    );
    assert_eq!(failed.retrieval.stale_excluded_count, 0);
    assert_eq!(failed.retrieval.embedding_fresh, None);
}

#[test]
fn cold_vector_reload_can_outlast_the_warm_budget_and_still_return_hits() {
    struct Evicted(AtomicBool);
    impl QueryEmbedder for Evicted {
        fn needs_reload(&self) -> bool {
            self.0.load(Ordering::Relaxed)
        }
        fn embed(&self, _: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
            let warm = Duration::from_millis(crate::dynamic_rag::VECTOR_STAGE_TIMEOUT_MS);
            if self.0.swap(false, Ordering::Relaxed) {
                let reload = warm + Duration::from_millis(75);
                assert!(budget > reload && budget <= warm + Duration::from_secs(1));
                thread::sleep(reload);
            } else {
                assert!(budget <= warm);
            }
            Ok(QueryEmbedding { scope: MODEL.into(), vector: vec![1., 0., 0., 0.] })
        }
    }
    let root = temp_root("cold-vector");
    fixture(&root);
    let provider = CompactCollectionVectorProvider::for_fw_dir(
        &root, Arc::new(Evicted(AtomicBool::new(true))), Some(&root.join("symbols.sqlite3")),
    ).unwrap();
    let retriever = CompositeLocalRagRetriever::new().with_vectors(Arc::new(provider));
    for _ in 0..2 {
        let (outcome, times) = retriever.retrieve_timed(
            RagEngineKind::Hybrid, QUERY, Some(PROJECT), 5, false, Duration::from_millis(1500),
        );
        assert_eq!(times.vector_mode, Some(VectorMode::HybridRrf));
        let RagRetrievalOutcome::Hits(hits) = outcome else { panic!("{outcome:?}") };
        assert_eq!(hits[0].path_or_id, "docs/auth.md");
    }
}

#[test]
fn loopback_embedder_drives_an_end_to_end_hybrid_rrf_trace() {
    let fw_dir = temp_root("local-embedder-e2e");
    fixture(&fw_dir);
    let server = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], Duration::ZERO);
    let retriever = CompositeLocalRagRetriever::new()
        .with_vectors(Arc::new(provider(&fw_dir, server.embedder())));
    let run = || {
        retriever.retrieve_timed(
            RagEngineKind::Hybrid,
            QUERY,
            Some(PROJECT),
            5,
            false,
            Duration::from_secs(5),
        )
    };
    let (outcome, times) = run();
    let RagRetrievalOutcome::Hits(hits) = outcome else {
        panic!("expected hits, got {outcome:?}")
    };
    assert_eq!(hits[0].path_or_id, "docs/auth.md", "{hits:?}");
    assert_eq!(times.vector_mode, Some(VectorMode::HybridRrf));
    assert_eq!(times.vector_fallback_reason, None);
    assert!(times.vector_ms.is_some() && times.total_ms.is_some());
    assert_eq!(server.hits(), 1);
    // Repeat query: served from the cache, still hybrid, no second request.
    let (_, repeat) = run();
    assert_eq!(repeat.vector_mode, Some(VectorMode::HybridRrf));
    assert_eq!(server.hits(), 1);
}

#[test]
fn provider_maps_embedder_failures_to_fallback_reasons() {
    let fw_dir = temp_root("local-embedder-fallback");
    fixture(&fw_dir);
    let stalled = MockServer::start(vec![ok_reply(&[1.0, 0.0, 0.0, 0.0])], STALL);
    let started = Instant::now();
    assert_eq!(
        provider(&fw_dir, stalled.embedder()).search(QUERY, Some(PROJECT), false, 5),
        VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
    );
    assert!(started.elapsed() < STALL, "budget must bound the stall");
    for reply in [
        http("500 Internal Server Error", "{}"),
        http("200 OK", "not json"),
        http("200 OK", r#"{"data":[{"embedding":[1e39]}]}"#),
    ] {
        let server = MockServer::start(vec![reply], Duration::ZERO);
        assert_eq!(
            provider(&fw_dir, server.embedder()).search(QUERY, Some(PROJECT), false, 5),
            VectorSearch::Fallback(VectorFallbackReason::EmbedderUnavailable)
        );
    }
}
