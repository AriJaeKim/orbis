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
/// Reciprocal Rank Fusion smoothing constant (`k = 20`).
pub const RRF_K: f64 = 20.0;
/// Maximum fused hits retained from a single `(source, path)` file to prevent monopolization.
pub const MAX_HITS_PER_FILE: usize = 2;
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

/// Fuse lexical FTS5 hits and semantic vector hits using Reciprocal Rank Fusion (`k = 20`),
/// `(source, path, symbol)` deduplication, and a max-2-per-file diversity cap.
#[must_use]
pub fn fuse_hybrid_rrf(
    lexical: Vec<RawRagProbeHit>,
    semantic: Vec<RawRagProbeHit>,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    fuse_hybrid_rrf_weighted(lexical, semantic, 1.0, 1.0, limit)
}

/// Fuse lexical and semantic hits using query-intent-tuned RRF weights (`k = 20`),
/// `(source, path, symbol)` deduplication, and a max-2-per-file diversity cap.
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

fn hit_dedup_key(hit: &RawRagProbeHit) -> (String, String, String) {
    (
        hit.source.clone(),
        hit.path.clone(),
        hit.symbol.trim().to_owned(),
    )
}

fn merge_hit_metadata(existing: &mut RawRagProbeHit, candidate: &RawRagProbeHit) {
    if candidate.snippet.trim().len() > existing.snippet.trim().len() {
        existing.snippet = candidate.snippet.clone();
    }
    if existing.symbol.is_empty() && !candidate.symbol.is_empty() {
        existing.symbol = candidate.symbol.clone();
    }
}

fn apply_diversity_cap(hits: Vec<RawRagProbeHit>, limit: usize) -> Vec<RawRagProbeHit> {
    if limit == 0 {
        return Vec::new();
    }
    let mut per_file: HashMap<(String, String), usize> = HashMap::new();
    let mut diverse = Vec::with_capacity(limit.min(hits.len()));
    for hit in hits {
        let count = per_file
            .entry((hit.source.clone(), hit.path.clone()))
            .or_insert(0);
        if *count >= MAX_HITS_PER_FILE {
            continue;
        }
        *count += 1;
        diverse.push(hit);
        if diverse.len() >= limit {
            break;
        }
    }
    diverse
}

fn dedup_lexical_only(lexical: Vec<RawRagProbeHit>, limit: usize) -> Vec<RawRagProbeHit> {
    let mut positions: HashMap<(String, String, String), usize> = HashMap::new();
    let mut deduped: Vec<RawRagProbeHit> = Vec::with_capacity(lexical.len());
    for hit in lexical {
        let key = hit_dedup_key(&hit);
        if let Some(&idx) = positions.get(&key) {
            let new_score = hit.score.unwrap_or(f64::NEG_INFINITY);
            let old_score = deduped[idx].score.unwrap_or(f64::NEG_INFINITY);
            if new_score > old_score {
                let prev = std::mem::replace(&mut deduped[idx], hit);
                merge_hit_metadata(&mut deduped[idx], &prev);
            } else {
                merge_hit_metadata(&mut deduped[idx], &hit);
            }
        } else {
            positions.insert(key, deduped.len());
            deduped.push(hit);
        }
    }
    deduped.sort_by(|a, b| {
        b.score
            .unwrap_or(f64::NEG_INFINITY)
            .total_cmp(&a.score.unwrap_or(f64::NEG_INFINITY))
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    apply_diversity_cap(deduped, limit)
}

fn fuse_hybrid_rrf_weighted(
    lexical: Vec<RawRagProbeHit>,
    semantic: Vec<RawRagProbeHit>,
    lexical_weight: f64,
    semantic_weight: f64,
    limit: usize,
) -> Vec<RawRagProbeHit> {
    if limit == 0 {
        return Vec::new();
    }
    if semantic.is_empty() {
        return dedup_lexical_only(lexical, limit);
    }
    let mut merged: BTreeMap<(String, String, String), (RawRagProbeHit, f64)> = BTreeMap::new();
    for (list, weight) in [(lexical, lexical_weight), (semantic, semantic_weight)] {
        let mut seen_in_list = std::collections::HashSet::new();
        let mut rank = 0usize;
        for hit in list {
            let key = hit_dedup_key(&hit);
            if !seen_in_list.insert(key.clone()) {
                if let Some((existing, _)) = merged.get_mut(&key) {
                    merge_hit_metadata(existing, &hit);
                }
                continue;
            }
            rank += 1;
            let contribution = weight / (RRF_K + rank as f64);
            merged
                .entry(key)
                .and_modify(|(existing, score)| {
                    *score += contribution;
                    merge_hit_metadata(existing, &hit);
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
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    apply_diversity_cap(fused, limit)
}

#[cfg(test)]
mod tests;
