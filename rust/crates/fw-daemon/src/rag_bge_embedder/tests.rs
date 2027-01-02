//! Tests for `rag_bge_embedder` availability checks, caching, and Hybrid RRF fusion (`k=20`).

use super::*;
use crate::storage::tests::TempDir;

fn hit(source: &str, path: &str, snippet: &str, score: f64) -> RawRagProbeHit {
    RawRagProbeHit {
        path: path.into(),
        symbol: String::new(),
        snippet: snippet.into(),
        source: source.into(),
        kind: "function".into(),
        lines: 10,
        score: Some(score),
        tokens_est: 20,
        file_tokens_est: Some(100),
    }
}

fn hit_with_symbol(
    source: &str,
    path: &str,
    symbol: &str,
    snippet: &str,
    score: f64,
) -> RawRagProbeHit {
    RawRagProbeHit {
        symbol: symbol.into(),
        ..hit(source, path, snippet, score)
    }
}

#[test]
fn missing_model_files_report_actionable_lexical_fallback() {
    let dir = TempDir::new("fw-bge-missing");
    let status = inspect_bge_availability(dir.path(), None);
    assert!(!status.model_file_present);
    assert!(!status.tokenizer_file_present);
    if status.mode == "lexical_fallback" {
        assert!(!status.ready);
        let hint = status.setup_hint.as_deref().unwrap_or_default();
        assert!(hint.contains("model.onnx"), "{hint}");
        assert!(hint.contains("FTS5 lexical fallback"), "{hint}");
    }
    let embedder = LocalBgeEmbedder::load(dir.path());
    if !embedder.is_ready() {
        assert_eq!(
            embedder.embed("test query", Duration::from_millis(50)),
            Err(EmbedError::Unavailable)
        );
    }
}

#[test]
fn configured_model_dir_overrides_default_subdir() {
    let dir = TempDir::new("fw-bge-custom-dir");
    let custom = dir.path().join("custom-bge");
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::write(custom.join("model.onnx"), b"stub").unwrap();
    std::fs::write(custom.join("tokenizer.json"), b"{}").unwrap();
    let status = inspect_bge_availability(dir.path(), Some(&custom.to_string_lossy()));
    assert_eq!(status.model_file_present, cfg!(feature = "onnx-decision"));
    assert_eq!(status.tokenizer_file_present, cfg!(feature = "onnx-decision"));
    assert!(status.model_dir.as_deref().unwrap().contains("custom-bge"));
}

#[test]
fn redirected_model_directory_is_not_available() {
    let f = crate::storage::tests::RedirectFixture::new("fw-bge-redirect");
    for file in ["model.onnx", "tokenizer.json"] {
        std::fs::write(f.target.join(file), b"stub").unwrap();
    }
    let status = inspect_bge_availability(&f.root, Some(&f.link.to_string_lossy()));
    assert!(!status.model_file_present && !status.tokenizer_file_present);
}

#[test]
fn cls_pool_and_l2_normalize_produces_unit_vector_from_cls_token() {
    // Token 0 ([CLS]) = (3, 4); token 1 = (999, 999) ignored by CLS pooling.
    let hidden = [3.0_f32, 4.0, 999.0, 999.0];
    let pooled = cls_pool_and_normalize(&hidden, 2, 2).unwrap();
    assert!((pooled[0] - 0.6).abs() < 1e-5, "{pooled:?}");
    assert!((pooled[1] - 0.8).abs() < 1e-5, "{pooled:?}");
    let norm: f32 = pooled.iter().map(|v| v * v).sum::<f32>().sqrt();
    assert!((norm - 1.0).abs() < 1e-5);
}

#[test]
fn zero_budget_returns_timeout_immediately() {
    let dir = TempDir::new("fw-bge-zero-budget");
    let embedder = LocalBgeEmbedder::cached(dir.path());
    assert_eq!(
        embedder.embed("q", Duration::ZERO),
        Err(EmbedError::Timeout)
    );
}

#[test]
fn fuse_hybrid_rrf_boosts_documents_present_in_both_lists() {
    let lexical = vec![
        hit("orbis", "src/a.rs", "alpha", 10.0),
        hit("orbis", "src/shared.rs", "shared short", 8.0),
    ];
    let semantic = vec![
        hit(
            "orbis",
            "src/shared.rs",
            "shared richer semantic snippet",
            0.95,
        ),
        hit("orbis", "src/b.rs", "beta", 0.90),
    ];
    let fused = fuse_hybrid_rrf(lexical, semantic, 5);
    assert_eq!(fused.len(), 3);
    // `src/shared.rs` appears in both lists so its RRF score beats single-list #1 hits.
    assert_eq!(fused[0].path, "src/shared.rs");
    assert_eq!(fused[0].snippet, "shared richer semantic snippet");
}

#[test]
fn fuse_hybrid_rrf_uses_k20_ranking_math() {
    let lexical = vec![
        hit_with_symbol("orbis", "src/top.rs", "top", "top lex", 10.0),
        hit_with_symbol("orbis", "src/shared.rs", "shared", "shared lex", 8.0),
        hit_with_symbol("orbis", "src/third.rs", "third", "third", 6.0),
        hit_with_symbol("orbis", "src/fourth.rs", "fourth", "fourth", 4.0),
        hit_with_symbol("orbis", "src/fifth.rs", "fifth", "fifth", 2.0),
    ];
    let semantic = vec![
        hit_with_symbol("orbis", "src/shared.rs", "shared", "shared sem", 0.95),
        hit_with_symbol("orbis", "src/other.rs", "other", "other sem", 0.90),
    ];
    let fused = fuse_hybrid_rrf(lexical, semantic, 10);
    assert_eq!(RRF_K, 20.0);
    assert_eq!(fused[0].path, "src/shared.rs");
    assert!((fused[0].score.unwrap() - (1.0 / 22.0 + 1.0 / 21.0)).abs() < 1e-12);
    let top = fused.iter().find(|h| h.path == "src/top.rs").unwrap();
    let fifth = fused.iter().find(|h| h.path == "src/fifth.rs").unwrap();
    assert!((top.score.unwrap() - 1.0 / 21.0).abs() < 1e-12);
    assert!((fifth.score.unwrap() - 1.0 / 25.0).abs() < 1e-12);
    // k=20 yields sharper rank-1 vs rank-5 separation than k=60 (25/21 > 65/61).
    assert!(top.score.unwrap() / fifth.score.unwrap() > 65.0 / 61.0);
    assert!(fuse_hybrid_rrf(vec![], vec![], 0).is_empty());
}

#[test]
fn fuse_hybrid_rrf_deduplicates_by_source_path_and_symbol() {
    let lexical = vec![
        hit_with_symbol("orbis", "src/a.rs", "alpha", "short", 10.0),
        hit_with_symbol("orbis", "src/a.rs", " alpha ", "much longer duplicate snippet", 1.0),
        hit_with_symbol("orbis", "src/a.rs", "beta", "beta lex", 5.0),
    ];
    let semantic = vec![
        hit_with_symbol("orbis", "src/a.rs", "alpha", "sem alpha", 0.9),
        hit_with_symbol("other", "src/a.rs", "alpha", "other repo alpha", 0.8),
    ];
    let fused = fuse_hybrid_rrf(lexical, semantic, 10);
    assert_eq!(fused.len(), 3);
    let orbis_alpha = fused
        .iter()
        .find(|h| h.source == "orbis" && h.path == "src/a.rs" && h.symbol == "alpha")
        .unwrap();
    // Duplicate in lexical keeps rank-1 vote (no double-vote), merges richer snippet, and adds semantic rank-1.
    assert!((orbis_alpha.score.unwrap() - (1.0 / 21.0 + 1.0 / 21.0)).abs() < 1e-12);
    assert_eq!(orbis_alpha.snippet, "much longer duplicate snippet");
    // Same path and symbol in a different source repo remains distinct.
    assert!(fused.iter().any(|h| h.source == "other" && h.path == "src/a.rs" && h.symbol == "alpha"));
    // Distinct symbol in the same file remains distinct and consumes lexical rank 2 (not 3).
    let orbis_beta = fused
        .iter()
        .find(|h| h.source == "orbis" && h.path == "src/a.rs" && h.symbol == "beta")
        .unwrap();
    assert!((orbis_beta.score.unwrap() - 1.0 / 22.0).abs() < 1e-12);

    // Lexical-only path deduplicates by (source, path, symbol) keeping highest score.
    let lex_only = fuse_hybrid_rrf(
        vec![
            hit_with_symbol("orbis", "src/a.rs", "dup", "low", 2.0),
            hit_with_symbol("orbis", "src/a.rs", "dup", "high", 9.0),
            hit_with_symbol("orbis", "src/a.rs", "other", "other", 5.0),
        ],
        vec![],
        5,
    );
    assert_eq!(lex_only.len(), 2);
    assert_eq!(lex_only[0].symbol, "dup");
    assert_eq!(lex_only[0].score, Some(9.0));
}

#[test]
fn fuse_hybrid_rrf_caps_hits_per_file_at_two() {
    let lexical = vec![
        hit_with_symbol("orbis", "src/hot.rs", "s1", "s1", 10.0),
        hit_with_symbol("orbis", "src/hot.rs", "s2", "s2", 9.0),
        hit_with_symbol("orbis", "src/hot.rs", "s3", "s3", 8.0),
        hit_with_symbol("orbis", "src/hot.rs", "s4", "s4", 7.0),
        hit_with_symbol("orbis", "src/other.rs", "o1", "o1", 6.0),
    ];
    let semantic = vec![
        hit_with_symbol("orbis", "src/hot.rs", "s1", "s1", 0.99),
        hit_with_symbol("orbis", "src/hot.rs", "s2", "s2", 0.95),
        hit_with_symbol("orbis", "src/hot.rs", "s3", "s3", 0.90),
        hit_with_symbol("repo-b", "src/hot.rs", "b1", "b1", 0.85),
        hit_with_symbol("repo-b", "src/hot.rs", "b2", "b2", 0.80),
        hit_with_symbol("repo-b", "src/hot.rs", "b3", "b3", 0.75),
    ];
    let fused = fuse_hybrid_rrf(lexical, semantic, 10);
    let orbis_hot: Vec<&str> = fused
        .iter()
        .filter(|h| h.source == "orbis" && h.path == "src/hot.rs")
        .map(|h| h.symbol.as_str())
        .collect();
    let repo_b_hot: Vec<&str> = fused
        .iter()
        .filter(|h| h.source == "repo-b" && h.path == "src/hot.rs")
        .map(|h| h.symbol.as_str())
        .collect();
    assert_eq!(orbis_hot, vec!["s1", "s2"]);
    assert_eq!(repo_b_hot, vec!["b1", "b2"]);
    assert!(fused.iter().any(|h| h.path == "src/other.rs"));
    assert_eq!(fused.len(), 5);

    // Lexical-only fallback also enforces the max-2-per-file diversity cap.
    let lex_capped = fuse_hybrid_rrf(
        vec![
            hit_with_symbol("orbis", "src/hot.rs", "s1", "s1", 10.0),
            hit_with_symbol("orbis", "src/hot.rs", "s2", "s2", 9.0),
            hit_with_symbol("orbis", "src/hot.rs", "s3", "s3", 8.0),
            hit_with_symbol("orbis", "src/other.rs", "o1", "o1", 7.0),
        ],
        vec![],
        3,
    );
    assert_eq!(
        lex_capped.iter().map(|h| h.symbol.as_str()).collect::<Vec<_>>(),
        vec!["s1", "s2", "o1"]
    );
}

#[test]
fn negative_embedder_cache_expires_and_recovers_when_ready() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let cache = BgeEmbedderCache::default();
    let dir = TempDir::new("fw-bge-neg-cache");
    let ttl = Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS);
    let loads = AtomicUsize::new(0);
    let ready_now = AtomicBool::new(false);

    let make_embedder = |_path: &Path| {
        loads.fetch_add(1, Ordering::SeqCst);
        let fallback = ready_now
            .load(Ordering::SeqCst)
            .then(|| LoopbackHttpQueryEmbedder::new("http://127.0.0.1:8096", DEFAULT_EMBED_MODEL).unwrap());
        LocalBgeEmbedder {
            model_id: DEFAULT_EMBED_MODEL.to_owned(),
            #[cfg(feature = "onnx-decision")]
            model: None,
            fallback,
        }
    };

    let t0 = Instant::now();
    let first = cache.get_or_load_at(dir.path(), t0, ttl, make_embedder);
    assert!(!first.is_ready());
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    let cached_neg = cache.get_or_load_at(
        dir.path(),
        t0 + Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS - 1),
        ttl,
        make_embedder,
    );
    assert!(!cached_neg.is_ready());
    assert_eq!(loads.load(Ordering::SeqCst), 1);

    ready_now.store(true, Ordering::SeqCst);
    let recovered = cache.get_or_load_at(dir.path(), t0 + ttl, ttl, make_embedder);
    assert!(recovered.is_ready());
    assert_eq!(loads.load(Ordering::SeqCst), 2);

    let still_ready = cache.get_or_load_at(dir.path(), t0 + ttl * 3, ttl, make_embedder);
    assert!(still_ready.is_ready());
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

#[test]
fn unavailable_embedder_publish_never_overwrites_concurrent_ready_entry() {
    use std::sync::mpsc;

    let cache = Arc::new(BgeEmbedderCache::default());
    let dir = TempDir::new("fw-bge-ready-wins");
    let path = dir.path().to_path_buf();
    let ttl = Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS);
    let t0 = Instant::now();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let cache_bg = Arc::clone(&cache);
    let path_bg = path.clone();
    let failing_loader = std::thread::spawn(move || {
        cache_bg.get_or_load_at(&path_bg, t0, ttl, |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            LocalBgeEmbedder {
                model_id: DEFAULT_EMBED_MODEL.to_owned(),
                #[cfg(feature = "onnx-decision")]
                model: None,
                fallback: None,
            }
        })
    });

    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("failing loader should enter");

    let ready = cache.get_or_load_at(&path, t0, ttl, |_| LocalBgeEmbedder {
        model_id: DEFAULT_EMBED_MODEL.to_owned(),
        #[cfg(feature = "onnx-decision")]
        model: None,
        fallback: Some(
            LoopbackHttpQueryEmbedder::new("http://127.0.0.1:8096", DEFAULT_EMBED_MODEL)
                .unwrap(),
        ),
    });
    assert!(ready.is_ready());

    release_tx.send(()).unwrap();
    let slower_result = failing_loader.join().unwrap();
    assert!(slower_result.is_ready());

    let after = cache.get_or_load_at(&path, t0 + ttl * 2, ttl, |_| {
        panic!("cached ready embedder should not be reloaded")
    });
    assert!(after.is_ready());
}

#[test]
fn concurrent_ready_cold_loads_deduplicate_to_single_shared_arc() {
    use std::sync::mpsc;

    let cache = Arc::new(BgeEmbedderCache::default());
    let dir = TempDir::new("fw-bge-concurrent-ready");
    let path = dir.path().to_path_buf();
    let ttl = Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS);
    let t0 = Instant::now();

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();

    let make_ready = || LocalBgeEmbedder {
        model_id: DEFAULT_EMBED_MODEL.to_owned(),
        #[cfg(feature = "onnx-decision")]
        model: None,
        fallback: Some(
            LoopbackHttpQueryEmbedder::new("http://127.0.0.1:8096", DEFAULT_EMBED_MODEL)
                .unwrap(),
        ),
    };

    let cache_bg = Arc::clone(&cache);
    let path_bg = path.clone();
    let slower_ready = std::thread::spawn(move || {
        cache_bg.get_or_load_at(&path_bg, t0, ttl, |_| {
            entered_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            make_ready()
        })
    });

    entered_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("first concurrent loader should enter");

    let first_ready = cache.get_or_load_at(&path, t0, ttl, |_| make_ready());
    assert!(first_ready.is_ready());

    release_tx.send(()).unwrap();
    let second_ready = slower_ready.join().unwrap();
    assert!(second_ready.is_ready());
    assert!(
        Arc::ptr_eq(&first_ready, &second_ready),
        "concurrent ready cold loads must return the exact same Arc"
    );

    let cached = cache.get_or_load_at(&path, t0 + ttl * 2, ttl, |_| {
        panic!("cached ready embedder should not be reloaded")
    });
    assert!(
        Arc::ptr_eq(&first_ready, &cached),
        "cache must retain the single published Ready Arc"
    );
}
