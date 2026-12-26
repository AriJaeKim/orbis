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
        DEFAULT_EMBED_MODEL, EMBED_MODEL_ENV, EMBED_URL_ENV, EmbedError,
        LoopbackHttpQueryEmbedder, QueryEmbedder, QueryEmbedding,
    },
    storage::regular_exists_no_follow,
};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Optional env var pointing to a local directory containing `model.onnx` and `tokenizer.json`.
pub const BGE_MODEL_DIR_ENV: &str = "FW_RAG_BGE_MODEL_DIR";
/// Default relative subdirectory under `<state_dir>` for local BGE-Small model files.
pub const DEFAULT_BGE_MODEL_SUBDIR: &str = "models/bge-small-en-v1.5";
/// Reciprocal Rank Fusion smoothing constant (`k = 60`).
const RRF_K: f64 = 60.0;
/// Maximum input characters passed to the local tokenizer.
#[cfg(feature = "onnx-decision")]
const MAX_INPUT_CHARS: usize = 4_096;
/// Maximum sequence length for BGE-Small (`512` tokens).
#[cfg(feature = "onnx-decision")]
const MAX_SEQ_LEN: usize = 512;
/// Maximum `model.onnx` file size (256 MiB — BGE-Small fp32 is ~133 MiB).
#[cfg(feature = "onnx-decision")]
const MAX_BGE_MODEL_BYTES: usize = 256 * 1024 * 1024;
/// Maximum `tokenizer.json` file size (16 MiB).
#[cfg(feature = "onnx-decision")]
const MAX_BGE_TOKENIZER_BYTES: usize = 16 * 1024 * 1024;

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

fn is_safe_model_path(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && !path.components().any(|c| matches!(c, Component::ParentDir))
}

fn regular_file_present(path: &Path) -> bool {
    is_safe_model_path(path) && regular_exists_no_follow(path).unwrap_or(false)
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

/// L2-normalize an embedding vector in place; returns `false` if zero-norm or non-finite.
pub fn l2_normalize(vector: &mut [f32]) -> bool {
    if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) {
        return false;
    }
    let norm_sq: f64 = vector.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    if norm_sq <= 0.0 || !norm_sq.is_finite() {
        return false;
    }
    let inv = norm_sq.sqrt().recip();
    for v in vector.iter_mut() {
        *v = (f64::from(*v) * inv) as f32;
    }
    true
}

/// Extract the `[CLS]` token embedding (`hidden_state[0, 0, :]`) and L2-normalize it,
/// matching the `BAAI/bge-small-en-v1.5` model card.
pub fn cls_pool_and_normalize(
    flat_hidden: &[f32],
    seq_len: usize,
    hidden_size: usize,
) -> Option<Vec<f32>> {
    if seq_len == 0
        || hidden_size == 0
        || flat_hidden.len() < seq_len.checked_mul(hidden_size)?
    {
        return None;
    }
    let mut cls = flat_hidden[..hidden_size].to_vec();
    l2_normalize(&mut cls).then_some(cls)
}

#[cfg(feature = "onnx-decision")]
mod onnx_impl {
    use super::*;
    use crate::storage;
    use ort::{session::Session, value::Tensor};
    use std::sync::Mutex;
    use tokenizers::Tokenizer;

    pub(super) struct OrtBgeModel {
        tokenizer: Tokenizer,
        session: Mutex<Session>,
        has_token_type_ids: bool,
    }

    impl OrtBgeModel {
        pub(super) fn load(model_dir: &Path) -> Option<Self> {
            let runtime_raw = std::env::var_os("ORT_DYLIB_PATH").filter(|v| !v.is_empty())?;
            let runtime_path = PathBuf::from(runtime_raw);
            if !is_safe_model_path(model_dir) || !is_safe_model_path(&runtime_path) {
                return None;
            }
            storage::verify_file_no_reparse(&runtime_path).ok()?;
            let tokenizer_path = model_dir.join("tokenizer.json");
            let model_path = model_dir.join("model.onnx");
            storage::verify_file_no_reparse(&tokenizer_path).ok()?;
            storage::verify_file_no_reparse(&model_path).ok()?;

            let tok_bytes = storage::read(&tokenizer_path, MAX_BGE_TOKENIZER_BYTES).ok()?;
            let mut tokenizer = Tokenizer::from_bytes(tok_bytes).ok()?;
            let _ = tokenizer.with_truncation(Some(tokenizers::TruncationParams {
                max_length: MAX_SEQ_LEN,
                ..Default::default()
            }));
            tokenizer.with_padding(None);

            let model_bytes = storage::read(&model_path, MAX_BGE_MODEL_BYTES).ok()?;
            crate::decision_model::init_ort_runtime(&runtime_path)?;
            let session = Session::builder()
                .ok()?
                .with_intra_threads(1)
                .ok()?
                .with_inter_threads(1)
                .ok()?
                .commit_from_memory(&model_bytes)
                .ok()?;
            let has_token_type_ids = session
                .inputs()
                .iter()
                .any(|inp| inp.name() == "token_type_ids");
            Some(Self {
                tokenizer,
                session: Mutex::new(session),
                has_token_type_ids,
            })
        }

        pub(super) fn embed_text(
            &self,
            text: &str,
            budget: Duration,
        ) -> Result<Vec<f32>, EmbedError> {
            if budget.is_zero() {
                return Err(EmbedError::Timeout);
            }
            let started = Instant::now();
            let truncated: String = text.chars().take(MAX_INPUT_CHARS).collect();
            let encoded = self
                .tokenizer
                .encode(truncated, true)
                .map_err(|_| EmbedError::Unavailable)?;
            if started.elapsed() >= budget {
                return Err(EmbedError::Timeout);
            }
            let ids = encoded.get_ids();
            let mask = encoded.get_attention_mask();
            if ids.is_empty() || ids.len() != mask.len() {
                return Err(EmbedError::Unavailable);
            }
            let seq_len = ids.len();
            let ids_i64: Vec<i64> = ids.iter().copied().map(i64::from).collect();
            let mask_i64: Vec<i64> = mask.iter().copied().map(i64::from).collect();
            let id_tensor = Tensor::from_array(([1, seq_len], ids_i64))
                .map_err(|_| EmbedError::Unavailable)?;
            let mask_tensor = Tensor::from_array(([1, seq_len], mask_i64))
                .map_err(|_| EmbedError::Unavailable)?;
            let mut session = self.session.lock().map_err(|_| EmbedError::Unavailable)?;
            if started.elapsed() >= budget {
                return Err(EmbedError::Timeout);
            }
            let outputs = if self.has_token_type_ids {
                let type_tensor = Tensor::from_array(([1, seq_len], vec![0_i64; seq_len]))
                    .map_err(|_| EmbedError::Unavailable)?;
                session
                    .run(ort::inputs![
                        "input_ids" => id_tensor,
                        "attention_mask" => mask_tensor,
                        "token_type_ids" => type_tensor,
                    ])
                    .map_err(|_| EmbedError::Unavailable)?
            } else {
                session
                    .run(ort::inputs![
                        "input_ids" => id_tensor,
                        "attention_mask" => mask_tensor,
                    ])
                    .map_err(|_| EmbedError::Unavailable)?
            };
            if started.elapsed() >= budget {
                return Err(EmbedError::Timeout);
            }
            let extract = |val: &ort::value::Value| -> Result<Vec<f32>, EmbedError> {
                let (shape, data) = val
                    .try_extract_tensor::<f32>()
                    .map_err(|_| EmbedError::Unavailable)?;
                match shape.as_ref() {
                    [1, s, h] if *s > 0 && *h > 0 => {
                        cls_pool_and_normalize(data, *s as usize, *h as usize)
                            .ok_or(EmbedError::Unavailable)
                    }
                    [1, h] if *h > 0 => {
                        let mut v = data.to_vec();
                        l2_normalize(&mut v)
                            .then_some(v)
                            .ok_or(EmbedError::Unavailable)
                    }
                    _ => Err(EmbedError::Unavailable),
                }
            };
            if let Some(val) = outputs.get("last_hidden_state") {
                extract(val)
            } else if let Some((_, val)) = outputs.iter().next() {
                extract(&val)
            } else {
                Err(EmbedError::Unavailable)
            }
        }
    }
}

/// Process-wide cache of loaded BGE-Small embedders keyed by canonical model directory
/// so queries never reload the ONNX session and tokenizer per request.
static BGE_EMBEDDER_CACHE: OnceLock<Mutex<HashMap<PathBuf, Arc<LocalBgeEmbedder>>>> =
    OnceLock::new();
const MAX_CACHED_BGE_EMBEDDERS: usize = 4;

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

    /// Return a cached `Arc<LocalBgeEmbedder>` for `model_dir` (only caching ready instances
    /// so adding model files later is picked up automatically).
    #[must_use]
    pub fn cached(model_dir: &Path) -> Arc<Self> {
        let key = model_dir
            .canonicalize()
            .unwrap_or_else(|_| model_dir.to_path_buf());
        let cache = BGE_EMBEDDER_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock()
            && let Some(hit) = guard.get(&key)
        {
            return Arc::clone(hit);
        }
        let loaded = Arc::new(Self::load(model_dir));
        if loaded.is_ready()
            && let Ok(mut guard) = cache.lock()
        {
            if guard.len() >= MAX_CACHED_BGE_EMBEDDERS && !guard.contains_key(&key) {
                guard.clear();
            }
            guard.insert(key, Arc::clone(&loaded));
        }
        loaded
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
    fn embed(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError> {
        if budget.is_zero() {
            return Err(EmbedError::Timeout);
        }
        #[cfg(feature = "onnx-decision")]
        if let Some(model) = &self.model {
            let vector = model.embed_text(text, budget)?;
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
        assert!(status.model_file_present);
        assert!(status.tokenizer_file_present);
        assert!(status.model_dir.as_deref().unwrap().contains("custom-bge"));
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
        assert_eq!(embedder.embed("q", Duration::ZERO), Err(EmbedError::Timeout));
    }

    #[test]
    fn fuse_hybrid_rrf_boosts_documents_present_in_both_lists() {
        let lexical = vec![
            hit("orbis", "src/a.rs", "alpha", 10.0),
            hit("orbis", "src/shared.rs", "shared short", 8.0),
        ];
        let semantic = vec![
            hit("orbis", "src/shared.rs", "shared richer semantic snippet", 0.95),
            hit("orbis", "src/b.rs", "beta", 0.90),
        ];
        let fused = fuse_hybrid_rrf(lexical, semantic, 5);
        assert_eq!(fused.len(), 3);
        // `src/shared.rs` appears in both lists so its RRF score beats single-list #1 hits.
        assert_eq!(fused[0].path, "src/shared.rs");
        assert_eq!(fused[0].snippet, "shared richer semantic snippet");
    }
}
