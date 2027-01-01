//! Local BGE-Small ONNX embedder and Hybrid FTS5 + BGE-Small RRF fusion.
//!
//! Uses `ort` + `tokenizers` (when compiled with the default `onnx-decision` feature)
//! to embed queries locally on CPU/GPU with `BAAI/bge-small-en-v1.5`, falling back
//! cleanly to an optional loopback embeddings server (`FW_RAG_EMBED_URL`) or FTS5
//! lexical-only retrieval with explicit status reporting when model artifacts are absent.
#![forbid(unsafe_code)]

use crate::{
    live_routes::RawRagProbeHit,
    rag_vector_provider::{
        DEFAULT_EMBED_MODEL, EMBED_MODEL_ENV, EMBED_URL_ENV, EmbedError, LoopbackHttpQueryEmbedder,
        QueryEmbedder, QueryEmbedding,
    },
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Optional env var pointing to a local directory containing `model.onnx` and `tokenizer.json`.
pub const BGE_MODEL_DIR_ENV: &str = "FW_RAG_BGE_MODEL_DIR";
/// Default relative subdirectory under `<state_dir>` for local BGE-Small model files.
pub const DEFAULT_BGE_MODEL_SUBDIR: &str = "models/bge-small-en-v1.5";
/// Reciprocal Rank Fusion smoothing constant (`k = 60`).
const RRF_K: f64 = 60.0;
use fw_ml_onnx::bge::verified_model_file as regular_file_present;
#[cfg(feature = "onnx-decision")]
use fw_ml_onnx::bge::onnx_impl;
pub use fw_ml_onnx::bge::{cls_pool_and_normalize, l2_normalize};

/// Live availability status for the `hybrid_bge_small` RAG engine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BgeModelAvailability {
    /// True when semantic embeddings can be produced (local ONNX or loopback server).
    pub ready: bool,
    /// Active execution mode: `"local_onnx"`, `"loopback_http"`, or `"lexical_fallback"`.
    pub mode: &'static str,
    /// Resolved model directory path checked for `model.onnx` and `tokenizer.json`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_dir: Option<String>,
    pub model_file_present: bool,
    pub tokenizer_file_present: bool,
    pub ort_runtime_present: bool,
    /// Actionable setup guidance when `ready` is `false`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup_hint: Option<String>,
}

/// Resolve the local BGE-Small model directory from explicit config, env, or `<state_dir>`.
#[must_use]
pub fn resolve_bge_model_dir(state_dir: &Path, configured_dir: Option<&str>) -> PathBuf {
    if let Some(dir) = configured_dir.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(env_dir) = std::env::var_os(BGE_MODEL_DIR_ENV).filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    state_dir.join(DEFAULT_BGE_MODEL_SUBDIR)
}

/// Inspect whether local BGE-Small ONNX artifacts (or a loopback embedder) are ready.
#[must_use]
pub fn inspect_bge_availability(
    state_dir: &Path,
    configured_dir: Option<&str>,
) -> BgeModelAvailability {
    let dir = resolve_bge_model_dir(state_dir, configured_dir);
    let model_path = dir.join("model.onnx");
    let tokenizer_path = dir.join("tokenizer.json");
    let model_file_present = regular_file_present(&model_path);
    let tokenizer_file_present = regular_file_present(&tokenizer_path);
    let ort_runtime_present = std::env::var_os("ORT_DYLIB_PATH")
        .filter(|v| !v.is_empty())
        .is_some_and(|p| regular_file_present(Path::new(&p)));

    let dir_display = dir.to_string_lossy().into_owned();
    let onnx_supported = cfg!(feature = "onnx-decision");

    if onnx_supported && model_file_present && tokenizer_file_present && ort_runtime_present {
        return BgeModelAvailability {
            ready: true,
            mode: "local_onnx",
            model_dir: Some(dir_display),
            model_file_present,
            tokenizer_file_present,
            ort_runtime_present,
            setup_hint: None,
        };
    }

    if let Ok(url) = std::env::var(EMBED_URL_ENV)
        && !url.trim().is_empty()
        && LoopbackHttpQueryEmbedder::new(url.trim(), DEFAULT_EMBED_MODEL).is_ok()
    {
        return BgeModelAvailability {
            ready: true,
            mode: "loopback_http",
            model_dir: Some(dir_display),
            model_file_present,
            tokenizer_file_present,
            ort_runtime_present,
            setup_hint: None,
        };
    }

    let hint = if !onnx_supported {
        "Built without onnx-decision feature; configure FW_RAG_EMBED_URL for loopback embeddings (FTS5 lexical fallback active)".to_owned()
    } else if !model_file_present || !tokenizer_file_present {
        format!(
            "Place BAAI/bge-small-en-v1.5 model.onnx and tokenizer.json in {dir_display} (or set bge_model_dir / {BGE_MODEL_DIR_ENV}); FTS5 lexical fallback active"
        )
    } else {
        "Set ORT_DYLIB_PATH to your ONNX Runtime shared library to enable local BGE-Small inference; FTS5 lexical fallback active".to_owned()
    };

    BgeModelAvailability {
        ready: false,
        mode: "lexical_fallback",
        model_dir: Some(dir_display),
        model_file_present,
        tokenizer_file_present,
        ort_runtime_present,
        setup_hint: Some(hint),
    }
}

/// TTL in seconds for caching an unavailable BGE-Small embedder so missing
/// model artifacts are not re-probed on every query while recovering automatically.
pub const EMBEDDER_NEGATIVE_CACHE_TTL_SECS: u64 = 30;
const MAX_CACHED_BGE_EMBEDDERS: usize = 4;

enum CachedEmbedderEntry {
    Ready(Arc<LocalBgeEmbedder>),
    Unavailable {
        embedder: Arc<LocalBgeEmbedder>,
        cached_at: Instant,
    },
}

#[derive(Default)]
struct BgeEmbedderCache {
    entries: Mutex<HashMap<PathBuf, CachedEmbedderEntry>>,
}

impl BgeEmbedderCache {
    fn get_or_load_at(
        &self,
        model_dir: &Path,
        now: Instant,
        negative_ttl: Duration,
        loader: impl FnOnce(&Path) -> LocalBgeEmbedder,
    ) -> Arc<LocalBgeEmbedder> {
        let key = model_dir.to_path_buf();
        if let Ok(guard) = self.entries.lock()
            && let Some(entry) = guard.get(&key)
        {
            match entry {
                CachedEmbedderEntry::Ready(hit) => return Arc::clone(hit),
                CachedEmbedderEntry::Unavailable {
                    embedder,
                    cached_at,
                } if now.saturating_duration_since(*cached_at) < negative_ttl => {
                    return Arc::clone(embedder);
                }
                CachedEmbedderEntry::Unavailable { .. } => {}
            }
        }
        let loaded = Arc::new(loader(model_dir));
        if let Ok(mut guard) = self.entries.lock() {
            if let Some(CachedEmbedderEntry::Ready(existing)) = guard.get(&key) {
                return Arc::clone(existing);
            }
            if guard.len() >= MAX_CACHED_BGE_EMBEDDERS && !guard.contains_key(&key) {
                guard.retain(|_, entry| match entry {
                    CachedEmbedderEntry::Ready(_) => true,
                    CachedEmbedderEntry::Unavailable { cached_at, .. } => {
                        now.saturating_duration_since(*cached_at) < negative_ttl
                    }
                });
                if guard.len() >= MAX_CACHED_BGE_EMBEDDERS {
                    guard.clear();
                }
            }
            let entry = if loaded.is_ready() {
                CachedEmbedderEntry::Ready(Arc::clone(&loaded))
            } else {
                CachedEmbedderEntry::Unavailable {
                    embedder: Arc::clone(&loaded),
                    cached_at: now,
                }
            };
            guard.insert(key, entry);
        }
        loaded
    }
}

/// Process-wide cache of loaded BGE-Small embedders keyed by configured model directory
/// so queries never reload the ONNX session and tokenizer per request.
static BGE_EMBEDDER_CACHE: OnceLock<BgeEmbedderCache> = OnceLock::new();

/// Local BGE-Small query embedder implementing [`QueryEmbedder`].
pub struct LocalBgeEmbedder {
    model_id: String,
    #[cfg(feature = "onnx-decision")]
    model: Option<onnx_impl::OrtBgeModel>,
    fallback: Option<LoopbackHttpQueryEmbedder>,
}

impl LocalBgeEmbedder {
    /// Attempt to load local BGE-Small ONNX artifacts from `model_dir`, with optional
    /// loopback HTTP fallback from `FW_RAG_EMBED_URL`. Never panics if artifacts are missing.
    #[must_use]
    pub fn load(model_dir: &Path) -> Self {
        let model_id = std::env::var(EMBED_MODEL_ENV)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_EMBED_MODEL.to_owned());
        #[cfg(feature = "onnx-decision")]
        let model = std::panic::catch_unwind(|| onnx_impl::OrtBgeModel::load(model_dir))
            .ok()
            .flatten();
        let fallback = std::env::var(EMBED_URL_ENV)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .and_then(|url| LoopbackHttpQueryEmbedder::new(&url, model_id.clone()).ok());
        Self {
            model_id,
            #[cfg(feature = "onnx-decision")]
            model,
            fallback,
        }
    }

    /// Return a cached `Arc<LocalBgeEmbedder>` for `model_dir`. Ready instances stay
    /// cached; unavailable instances are negatively cached for
    /// [`EMBEDDER_NEGATIVE_CACHE_TTL_SECS`] so adding model files later recovers automatically.
    #[must_use]
    pub fn cached(model_dir: &Path) -> Arc<Self> {
        // Never canonicalize untrusted paths before the runtime verifies the drive and ancestors.
        let cache = BGE_EMBEDDER_CACHE.get_or_init(BgeEmbedderCache::default);
        cache.get_or_load_at(
            model_dir,
            Instant::now(),
            Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS),
            Self::load,
        )
    }

    /// True if either local ONNX inference or a loopback embeddings server is ready.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        #[cfg(feature = "onnx-decision")]
        if self.model.is_some() {
            return true;
        }
        self.fallback.is_some()
    }

    /// Return a shared [`QueryEmbedder`] if ready.
    #[must_use]
    pub fn as_ready_arc(self: Arc<Self>) -> Option<Arc<dyn QueryEmbedder>> {
        self.is_ready().then_some(self as Arc<dyn QueryEmbedder>)
    }
}

impl QueryEmbedder for LocalBgeEmbedder {
    #[cfg(feature = "onnx-decision")]
    fn needs_reload(&self) -> bool {
        self.model.as_ref().is_some_and(onnx_impl::OrtBgeModel::needs_reload)
    }

    fn embed(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
        if budget.is_zero() {
            return Err(EmbedError::Timeout);
        }
        #[cfg(feature = "onnx-decision")]
        if let Some(model) = &self.model {
            let vector = model.embed_text(text, budget).map_err(|err| match err {
                fw_ml_onnx::bge::EmbedError::Timeout => EmbedError::Timeout,
                fw_ml_onnx::bge::EmbedError::Unavailable => EmbedError::Unavailable,
            })?;
            return Ok(QueryEmbedding {
                scope: self.model_id.clone(),
                vector,
            });
        }
        if let Some(fb) = &self.fallback {
            return fb.embed(text, budget);
        }
        Err(EmbedError::Unavailable)
    }
}

/// Fuse lexical FTS5 hits and semantic vector hits using Reciprocal Rank Fusion (`k = 60`).
#[must_use]
pub fn fuse_hybrid_rrf(
    lexical: Vec<RawRagProbeHit>,
    semantic: Vec<RawRagProbeHit>,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    fuse_hybrid_rrf_weighted(lexical, semantic, 1.0, 1.0, limit)
}

/// Fuse lexical and semantic hits using query-intent-tuned RRF weights.
#[must_use]
pub fn fuse_hybrid_for_query(
    query: &str,
    lexical: Vec<RawRagProbeHit>,
    semantic: Vec<RawRagProbeHit>,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    let profile = crate::dynamic_rag::classify_query_intent(query, None, &[]).fusion_profile();
    fuse_hybrid_rrf_weighted(
        lexical,
        semantic,
        profile.lexical_weight,
        profile.semantic_weight,
        limit,
    )
}

fn fuse_hybrid_rrf_weighted(
    lexical: Vec<RawRagProbeHit>,
    semantic: Vec<RawRagProbeHit>,
    lexical_weight: f64,
    semantic_weight: f64,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    if semantic.is_empty() {
        let mut out = lexical;
        out.truncate(limit);
        return out;
    }
    let mut merged: BTreeMap<(String, String), (RawRagProbeHit, f64)> = BTreeMap::new();
    for (list, weight) in [(lexical, lexical_weight), (semantic, semantic_weight)] {
        let mut seen_in_list = std::collections::BTreeSet::new();
        let mut rank = 0usize;
        for hit in list {
            let key = (hit.source.clone(), hit.path.clone());
            if !seen_in_list.insert(key.clone()) {
                continue;
            }
            rank += 1;
            let contribution = weight / (RRF_K + rank as f64);
            merged
                .entry(key)
                .and_modify(|(existing, score)| {
                    *score += contribution;
                    if hit.snippet.trim().len() > existing.snippet.trim().len() {
                        existing.snippet = hit.snippet.clone();
                    }
                    if existing.symbol.is_empty() && !hit.symbol.is_empty() {
                        existing.symbol = hit.symbol.clone();
                    }
                })
                .or_insert((hit, contribution));
        }
    }
    let mut fused: Vec<RawRagProbeHit> = merged
        .into_values()
        .map(|(mut hit, score)| {
            hit.score = Some(score);
            hit
        })
        .collect();
    fused.sort_by(|a, b| {
        b.score
            .unwrap_or(0.0)
            .total_cmp(&a.score.unwrap_or(0.0))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.source.cmp(&b.source))
    });
    fused.truncate(limit);
    fused
}

#[cfg(test)]
mod tests {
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

        // Within negative TTL, repeated lookup hits the negative cache with zero reloads.
        let cached_neg = cache.get_or_load_at(
            dir.path(),
            t0 + Duration::from_secs(EMBEDDER_NEGATIVE_CACHE_TTL_SECS - 1),
            ttl,
            make_embedder,
        );
        assert!(!cached_neg.is_ready());
        assert_eq!(loads.load(Ordering::SeqCst), 1);

        // After negative TTL elapses and model/fallback becomes ready, cache recovers automatically.
        ready_now.store(true, Ordering::SeqCst);
        let recovered = cache.get_or_load_at(dir.path(), t0 + ttl, ttl, make_embedder);
        assert!(recovered.is_ready());
        assert_eq!(loads.load(Ordering::SeqCst), 2);

        // Once ready, subsequent calls stay cached past TTL without reloading.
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

        // Concurrent loader succeeds and publishes a Ready entry.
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

        // Release the slower unavailable loader; it must NOT overwrite the Ready entry.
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

        // Second concurrent caller finishes first and publishes the canonical Ready Arc.
        let first_ready = cache.get_or_load_at(&path, t0, ttl, |_| make_ready());
        assert!(first_ready.is_ready());

        // Release the slower concurrent caller; it must reuse the published Ready Arc
        // instead of overwriting it with a second instance and separate single-flight flag.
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
}
