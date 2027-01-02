use super::super::retrieval::fuse;
use super::*;
use crate::live_routes::RagBackend;

fn candidate(id: &str) -> RagHitItem {
    RagHitItem {
        path_or_id: id.into(),
        source: "docs".into(),
        kind: "file".into(),
        score: 99.0,
        snippet: id.into(),
    }
}

#[test]
fn repeated_chunks_vote_once_and_keep_rich_metadata() {
    let mut sparse = candidate("b");
    sparse.kind.clear();
    let mut rich = candidate("b");
    rich.snippet = "the most useful preview".into();
    let hits = fuse(
        vec![sparse, rich, candidate("a")],
        vec![candidate("a"), candidate("b"), candidate("b")],
    );
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].path_or_id, "a");
    assert_eq!(hits[1].path_or_id, "b");
    assert_eq!(hits[0].score, 1.0 / 61.0 + 1.0 / 62.0);
    assert_eq!(hits[0].score, hits[1].score);
    assert_eq!(hits[1].kind, "file");
    assert_eq!(hits[1].source, "docs");
    assert_eq!(hits[1].snippet, "the most useful preview");
    assert_eq!(fuse(hits.clone(), vec![]), hits);
}

#[test]
fn fusion_scopes_keys_by_source_so_identical_paths_across_repos_never_collide() {
    let repo_a_lexical = RagHitItem {
        source: "repo-a".into(),
        path_or_id: "src/lib.rs".into(),
        kind: "file".into(),
        score: 10.0,
        snippet: "repo-a snippet".into(),
    };
    let repo_b_vector = RagHitItem {
        source: "repo-b".into(),
        path_or_id: "src/lib.rs".into(),
        kind: "chunk".into(),
        score: 0.95,
        snippet: "repo-b much longer snippet that must not overwrite repo-a".into(),
    };
    let hits = fuse(vec![repo_a_lexical], vec![repo_b_vector]);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].source, "repo-a");
    assert_eq!(hits[0].path_or_id, "src/lib.rs");
    assert_eq!(hits[0].snippet, "repo-a snippet");
    assert_eq!(hits[0].score, 1.0 / 61.0);
    assert_eq!(hits[1].source, "repo-b");
    assert_eq!(hits[1].path_or_id, "src/lib.rs");
    assert_eq!(
        hits[1].snippet,
        "repo-b much longer snippet that must not overwrite repo-a"
    );
    assert_eq!(hits[1].score, 1.0 / 61.0);
}

struct GoldenIndex;
impl RagBackend for GoldenIndex {
    fn contents(&self, _: bool) -> crate::live_routes::RagContentsReport {
        unreachable!()
    }
    fn probe(&self, terms: &[String]) -> crate::live_routes::RagProbeReport {
        let mut report = crate::live_routes::RagProbeReport::unavailable(terms.to_vec());
        report.available = true;
        for (path, score) in [("lexical", 99.0), ("both", 5.0)] {
            report.hits.push(crate::live_routes::RagProbeHit {
                path: path.into(),
                source: "demo".into(),
                kind: "file".into(),
                lines: 1,
                score: Some(score),
                tokens_est: 5,
            });
        }
        report
    }
}

impl RagVectorProvider for GoldenIndex {
    fn query(&self, text: &str, project: Option<&str>, _: bool) -> Option<CompactQuery> {
        use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
        assert_eq!(project, Some("demo"));
        if text == "missing" {
            return None;
        }
        let mut index = QuantizedIndex::new(2).unwrap();
        let mut rows = Vec::new();
        if text != "empty" {
            index.push(&[0.7, 0.7]).unwrap();
            index.push(&[1.0, 0.0]).unwrap();
            let mut both = candidate("both");
            both.source = "demo".into();
            let mut vector = candidate("vector");
            vector.source = "demo".into();
            rows.extend([both, vector]);
        }
        Some(CompactQuery {
            embedding: QuantizedVector::quantize(&[1.0, 0.0]).unwrap(),
            index: Arc::new(index),
            rows: rows.into(),
        })
    }
}

#[test]
fn hybrid_compact_consensus_and_skipped_stages() {
    let retriever = CompositeLocalRagRetriever::new()
        .with_rag_backend(Arc::new(GoldenIndex))
        .with_vectors(Arc::new(GoldenIndex));
    let run = |text| {
        retriever.retrieve_timed(
            RagEngineKind::Hybrid,
            text,
            Some("demo"),
            3,
            false,
            Duration::from_secs(1),
        )
    };
    let (RagRetrievalOutcome::Hits(hits), times) = run("consensus") else {
        panic!()
    };
    assert_eq!(
        hits.iter()
            .map(|h| h.path_or_id.as_str())
            .collect::<Vec<_>>(),
        ["both", "lexical", "vector"]
    );
    assert_eq!(hits[0].score, 2.0 / 62.0);
    assert!(times.lexical_ms.is_some() && times.vector_ms.is_some() && times.fusion_ms.is_some());
    let receipt = serde_json::to_value(times.retrieval).unwrap();
    assert_eq!(
        receipt.get("embedding_fresh"),
        Some(&serde_json::Value::Null)
    );
    let (fallback, absent) = run("missing");
    let (empty, searched) = run("empty");
    assert_eq!(fallback, empty);
    let RagRetrievalOutcome::Hits(hits) = fallback else {
        panic!()
    };
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].score, 99.0);
    assert!(searched.vector_ms.is_some() && searched.fusion_ms.is_none());
    // No query embedding is an honest, labelled lexical-only run; nothing is faked.
    assert_eq!(
        serde_json::to_value(absent).unwrap(),
        serde_json::json!({
            "lexical_ms": absent.lexical_ms.unwrap(),
            "total_ms": absent.total_ms.unwrap(),
            "vector_mode": "lexical_fallback",
            "vector_fallback_reason": "no_query_embedding",
        })
    );
}

struct StaticVectorProvider(VectorSearch);

impl RagVectorProvider for StaticVectorProvider {
    fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
        None
    }

    fn search(&self, _: &str, _: Option<&str>, _: bool, _: usize) -> VectorSearch {
        self.0.clone()
    }
}

#[test]
fn hybrid_degrades_with_healthy_vectors_and_fails_when_all_sources_fail() {
    use crate::threads::ThreadStore;

    let dir = crate::storage::tests::temp_root("hybrid-degrade-vectors");
    let corrupt_db = dir.join("corrupt.sqlite3");
    std::fs::write(&corrupt_db, b"not-a-sqlite-db").unwrap();

    // Break the thread store's delegates dir so query_threads returns Err.
    let store = ThreadStore::open(&dir).unwrap();
    let delegates = store.delegates_dir().to_path_buf();
    std::fs::remove_dir(&delegates).unwrap();
    std::fs::write(&delegates, b"not a directory").unwrap();

    // 1. Both thread store and rag_backend fail, no vectors -> Unavailable + threads_degraded.
    let all_failed = CompositeLocalRagRetriever::new()
        .with_thread_state_dir(&dir)
        .with_rag_backend(Arc::new(crate::live_routes::LocalRagBackend::new(&corrupt_db)));
    let (outcome, times) = all_failed.retrieve_timed(
        RagEngineKind::Hybrid,
        "turboprobe",
        None,
        5,
        false,
        Duration::from_secs(1),
    );
    assert!(matches!(outcome, RagRetrievalOutcome::Unavailable));
    assert!(times.threads_degraded);

    // 2. Thread store and rag_backend fail, healthy vector provider -> Hits + threads_degraded.
    let vector_hit = RagHitItem {
        source: "vectors".into(),
        path_or_id: "docs/resilience.md".into(),
        kind: "chunk".into(),
        score: 0.92,
        snippet: "Hybrid RAG degrades gracefully when threads fail.".into(),
    };
    let with_vectors = all_failed.with_vectors(Arc::new(StaticVectorProvider(
        VectorSearch::Hits(vec![vector_hit.clone()]),
    )));
    let (outcome, times) = with_vectors.retrieve_timed(
        RagEngineKind::Hybrid,
        "turboprobe",
        None,
        5,
        false,
        Duration::from_secs(1),
    );
    let RagRetrievalOutcome::Hits(hits) = outcome else {
        panic!("expected healthy vector hits despite thread degradation, got {outcome:?}");
    };
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].path_or_id, vector_hit.path_or_id);
    assert_eq!(hits[0].snippet, vector_hit.snippet);
    assert!(times.threads_degraded);

    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hybrid_preserves_legitimate_empty_results() {
    let dir = crate::storage::tests::temp_root("hybrid-legit-empty");
    let db = dir.join("symbols.sqlite3");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute_batch(
            "CREATE TABLE symbols(id INTEGER PRIMARY KEY, path TEXT, name TEXT);
             CREATE INDEX names ON symbols(name);
             INSERT INTO symbols VALUES(1, 'probe.rs', 'turboprobe');",
        )
        .unwrap();
    let retriever = CompositeLocalRagRetriever::new()
        .with_thread_state_dir(&dir)
        .with_rag_backend(Arc::new(crate::live_routes::LocalRagBackend::new(db)));
    let (outcome, times) = retriever.retrieve_timed(
        RagEngineKind::Hybrid,
        "nonexistent_zebra_symbol",
        None,
        5,
        false,
        Duration::from_secs(1),
    );
    assert_eq!(outcome, RagRetrievalOutcome::Hits(Vec::new()));
    assert!(!times.threads_degraded);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn hybrid_deduplicates_snippets_across_sources_and_threads_before_max_hits_cap() {
    use crate::threads::{NewMessage, NewThread, ThreadStore};

    let dir = crate::storage::tests::temp_root("hybrid-dedup-cap");
    let store = ThreadStore::open(&dir).expect("open thread store");
    let now = chrono::Utc::now();
    for (id, content) in [
        ("thr-dup-a", "Hybrid   RAG\nResilience  shared snippet"),
        ("thr-dup-b", "hybrid rag resilience shared snippet"),
    ] {
        store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: id.into(),
                    provider: "codex".into(),
                    model: "m".into(),
                    project_id: Some("demo".into()),
                },
                now,
            )
            .expect("create thread");
        store
            .append_message(
                id,
                NewMessage {
                    id: Some(format!("msg-{id}")),
                    role: "assistant".into(),
                    content: content.into(),
                    finish_reason: Some("stop".into()),
                    partial: false,
                },
                now,
            )
            .expect("append msg");
    }

    let vector_hits = vec![
        RagHitItem {
            source: "vectors".into(),
            path_or_id: "docs/shared.md".into(),
            kind: "chunk".into(),
            score: 0.99,
            snippet: "  HYBRID RAG RESILIENCE SHARED SNIPPET ".into(),
        },
        RagHitItem {
            source: "vectors".into(),
            path_or_id: "docs/distinct.md".into(),
            kind: "chunk".into(),
            score: 0.80,
            snippet: "Distinct vector resilience snippet".into(),
        },
        RagHitItem {
            source: "vectors".into(),
            path_or_id: "docs/beyond-cap.md".into(),
            kind: "chunk".into(),
            score: 0.70,
            snippet: "Third distinct resilience snippet beyond cap".into(),
        },
    ];

    let retriever = CompositeLocalRagRetriever::new()
        .with_thread_state_dir(&dir)
        .with_vectors(Arc::new(StaticVectorProvider(VectorSearch::Hits(
            vector_hits,
        ))));

    let (outcome, _) = retriever.retrieve_timed(
        RagEngineKind::Hybrid,
        "resilience",
        Some("demo"),
        2,
        false,
        Duration::from_secs(1),
    );
    let RagRetrievalOutcome::Hits(hits) = outcome else {
        panic!("expected hybrid hits, got {outcome:?}");
    };
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter().any(|h| h.path_or_id == "docs/distinct.md"),
        "distinct lower-ranked hit must survive max_hits cap after dedup: {hits:?}"
    );
    assert!(
        !hits.iter().any(|h| h.path_or_id == "docs/beyond-cap.md"),
        "hits beyond max_hits must still be truncated: {hits:?}"
    );
    let normalized: std::collections::HashSet<String> = hits
        .iter()
        .map(|h| {
            h.snippet
                .split_whitespace()
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(normalized.len(), 2, "returned hits must have distinct snippets");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compact_query_uses_mrl_prefix_funnel_above_threshold() {
    use fw_core::rag_compact::{QuantizedIndex, QuantizedVector};
    use fw_core::rag_mrl_funnel::{MIN_FUNNEL_ROWS, funnel_applies};
    struct Wide(usize);
    impl RagVectorProvider for Wide {
        fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
            let row = |prefix: f32, tail: f32| [[prefix; 64], [tail; 64]].concat();
            let mut index = QuantizedIndex::new(128).unwrap();
            let mut rows = Vec::new();
            for n in 0..self.0 {
                let (id, vector) = match n {
                    0 => ("tail-only".to_owned(), row(0.0, 1.0)),
                    1 => ("best".to_owned(), row(1.0, 1.0)),
                    _ => (format!("filler-{n:02}"), row(1.0, -0.5)),
                };
                index.push(&vector).unwrap();
                rows.push(candidate(&id));
            }
            Some(CompactQuery {
                embedding: QuantizedVector::quantize(&row(1.0, 1.0)).unwrap(),
                index: Arc::new(index),
                rows: rows.into(),
            })
        }
    }
    let top = |len: usize| {
        let applies = funnel_applies(&Wide(len).query("", None, false).unwrap().index, 3);
        let VectorSearch::Hits(hits) = Wide(len).search("", None, false, 3) else {
            panic!("expected hits");
        };
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].path_or_id, "best");
        assert!((hits[0].score - 1.0).abs() < 1e-3, "scores stay full width");
        (applies, hits.iter().any(|hit| hit.path_or_id == "tail-only"))
    };
    // One row short of the minimum is still scanned in full.
    assert_eq!(top(MIN_FUNNEL_ROWS - 1), (false, true));
    // One more row turns on the prefix screen. It cannot see a match held only in the tail,
    // which shows the funnel ran, and is the recall it trades for speed.
    assert_eq!(top(MIN_FUNNEL_ROWS), (true, false));
}

#[test]
fn compact_query_uses_384d_sign_filter_above_threshold() {
    use fw_core::rag_compact::{QuantizedIndex, QuantizedVector, SIGN_DIMS};
    use fw_core::rag_mrl_funnel::MIN_FUNNEL_ROWS;

    struct Sign384(usize);
    impl RagVectorProvider for Sign384 {
        fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
            let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
            let mut rows = Vec::new();
            for n in 0..self.0 {
                let (id, vector) = match n {
                    // Anisotropic offset (+5.0) exercises mean-centered 1-bit sign quantization.
                    0 => {
                        let mut v = vec![5.0_f32; SIGN_DIMS];
                        v[0] = 6.0;
                        v[1] = 6.0;
                        ("best".to_owned(), v)
                    }
                    _ => {
                        let mut v = vec![5.0_f32; SIGN_DIMS];
                        v[n % SIGN_DIMS] = 4.5;
                        v[(n * 7) % SIGN_DIMS] = 5.4;
                        (format!("row-{n:03}"), v)
                    }
                };
                index.push(&vector).unwrap();
                rows.push(candidate(&id));
            }
            let mut query_vec = vec![5.0_f32; SIGN_DIMS];
            query_vec[0] = 6.0;
            query_vec[1] = 6.0;
            Some(CompactQuery {
                embedding: QuantizedVector::quantize(&query_vec).unwrap(),
                index: Arc::new(index),
                rows: rows.into(),
            })
        }
    }

    let VectorSearch::Hits(hits) = Sign384(MIN_FUNNEL_ROWS).search("", None, false, 3) else {
        panic!("expected hits");
    };
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].path_or_id, "best");
    assert!((hits[0].score - 1.0).abs() < 1e-3);
}

#[test]
fn compact_query_reuses_cached_384d_sign_sidecar_across_repeated_queries() {
    use fw_core::rag_compact::{QuantizedIndex, QuantizedVector, SIGN_DIMS};
    use fw_core::rag_mrl_funnel::MIN_FUNNEL_ROWS;

    let mut index = QuantizedIndex::new(SIGN_DIMS).unwrap();
    let mut rows = Vec::with_capacity(MIN_FUNNEL_ROWS);
    for n in 0..MIN_FUNNEL_ROWS {
        let mut v = vec![5.0_f32; SIGN_DIMS];
        if n == 0 {
            v[0] = 6.0;
            v[1] = 6.0;
            rows.push(candidate("best-0"));
        } else if n == 1 {
            v[2] = 6.0;
            v[3] = 6.0;
            rows.push(candidate("best-1"));
        } else {
            v[n % SIGN_DIMS] = 4.5;
            v[(n * 7) % SIGN_DIMS] = 5.4;
            rows.push(candidate(&format!("row-{n:03}")));
        }
        index.push(&v).unwrap();
    }

    struct SharedIndexProvider {
        index: Arc<QuantizedIndex>,
        rows: Arc<[RagHitItem]>,
    }

    impl RagVectorProvider for SharedIndexProvider {
        fn query(&self, text: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
            let mut query_vec = vec![5.0_f32; SIGN_DIMS];
            if text == "second" {
                query_vec[2] = 6.0;
                query_vec[3] = 6.0;
            } else {
                query_vec[0] = 6.0;
                query_vec[1] = 6.0;
            }
            Some(CompactQuery {
                embedding: QuantizedVector::quantize(&query_vec).unwrap(),
                index: Arc::clone(&self.index),
                rows: Arc::clone(&self.rows),
            })
        }
    }

    let provider = SharedIndexProvider {
        index: Arc::new(index),
        rows: rows.into(),
    };
    assert!(
        !provider.index.has_cached_binary_sign_sidecar(),
        "sidecar cache must start uninitialized before the first query"
    );

    let VectorSearch::Hits(first_hits) = provider.search("first", None, false, 3) else {
        panic!("expected first query hits");
    };
    assert_eq!(first_hits[0].path_or_id, "best-0");
    let first_ptr = provider
        .index
        .cached_binary_sign_sidecar()
        .expect("sidecar populated on first query") as *const _;

    for q in ["second", "first", "second"] {
        let VectorSearch::Hits(hits) = provider.search(q, None, false, 3) else {
            panic!("expected repeated query hits");
        };
        let expected = if q == "second" { "best-1" } else { "best-0" };
        assert_eq!(hits[0].path_or_id, expected);
        let ptr = provider
            .index
            .cached_binary_sign_sidecar()
            .expect("sidecar stays cached") as *const _;
        assert_eq!(
            ptr, first_ptr,
            "repeated queries must reuse the exact same cached sidecar allocation without rebuilding"
        );
    }
}
