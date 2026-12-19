use super::{RagEngineKind, RetrievalReceipt, ZERO_SCORE};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

/// One retrieved context item returned by a [`RagRetriever`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagHitItem {
    pub source: String,
    pub path_or_id: String,
    pub kind: String,
    pub score: f64,
    pub snippet: String,
}

const RRF_K: f64 = 60.0;
const BM25_WEIGHT: f64 = 1.0;
const VECTOR_WEIGHT: f64 = 1.0;

pub(super) fn rank_hits(hits: &mut [RagHitItem]) {
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path_or_id.cmp(&b.path_or_id))
            .then_with(|| a.source.cmp(&b.source))
    });
}

// Each list contributes once per unique (source, path_or_id) key. Repeated
// chunks may improve the preview, but neither vote again nor consume another
// rank. Scoping by source prevents identical relative paths across distinct
// repositories from combining scores or misattributing snippets.
pub(super) fn fuse(lexical: Vec<RagHitItem>, vectors: Vec<RagHitItem>) -> Vec<RagHitItem> {
    if vectors.is_empty() {
        return lexical;
    }
    // Move each (source, path) into the map and restore it when collecting the winners.
    // Lists are processed consecutively, so only the last voting list matters.
    use std::collections::btree_map::Entry;
    let mut merged: BTreeMap<(String, String), (RagHitItem, Option<usize>)> = BTreeMap::new();
    for (list_id, (list, weight)) in [(lexical, BM25_WEIGHT), (vectors, VECTOR_WEIGHT)]
        .into_iter()
        .enumerate()
    {
        let mut rank = 0usize;
        for mut hit in list {
            let source = std::mem::take(&mut hit.source);
            let path = std::mem::take(&mut hit.path_or_id);
            let (old, last_vote) = match merged.entry((source, path)) {
                Entry::Vacant(entry) => {
                    hit.score = ZERO_SCORE;
                    entry.insert((hit, None))
                }
                Entry::Occupied(entry) => {
                    let pair = entry.into_mut();
                    let old = &mut pair.0;
                    if hit.snippet.trim().len() > old.snippet.trim().len() {
                        old.snippet = hit.snippet;
                    }
                    if old.kind.is_empty() {
                        old.kind = hit.kind;
                    }
                    pair
                }
            };
            if *last_vote != Some(list_id) {
                rank += 1;
                old.score += weight / (RRF_K + rank as f64);
                *last_vote = Some(list_id);
            }
        }
    }
    let mut hits: Vec<_> = merged
        .into_iter()
        .map(|((source, path_or_id), (hit, _))| RagHitItem {
            source,
            path_or_id,
            ..hit
        })
        .collect();
    rank_hits(&mut hits);
    hits
}

/// A project-scoped compact index and its row-aligned, policy-safe previews.
/// Providers return None when no matching query embedding is available.
pub trait RagVectorProvider: Send + Sync {
    fn query(&self, text: &str, project: Option<&str>, metadata_only: bool)
    -> Option<CompactQuery>;

    /// Providers doing blocking work can enforce the caller's absolute deadline.
    fn search_until(
        &self,
        text: &str,
        project: Option<&str>,
        metadata_only: bool,
        top_k: usize,
        deadline: std::time::Instant,
    ) -> VectorSearch {
        if std::time::Instant::now() >= deadline {
            return VectorSearch::Fallback(VectorFallbackReason::StageTimeout);
        }
        self.search(text, project, metadata_only, top_k)
    }

    /// Ranked vector hits for `text`, or the honest reason none could be produced.
    /// Live providers that stream sharded collections override this; the default
    /// adapts [`RagVectorProvider::query`].
    fn search(
        &self,
        text: &str,
        project: Option<&str>,
        metadata_only: bool,
        top_k: usize,
    ) -> VectorSearch {
        match self.query(text, project, metadata_only) {
            Some(compact) => VectorSearch::Hits(compact.hits(top_k)),
            None => VectorSearch::Fallback(VectorFallbackReason::NoQueryEmbedding),
        }
    }
}

/// Result of one vector-stage search.
#[derive(Debug, Clone, PartialEq)]
pub enum VectorSearch {
    /// Ranked hits without chunk digest verification.
    Hits(Vec<RagHitItem>),
    /// Completed digest lookup, including any unmatched candidates.
    Verified { hits: Vec<RagHitItem>, stale: usize },
    /// Retrieval stays lexical-only for the stated reason. No semantic score is invented.
    Fallback(VectorFallbackReason),
}

/// Whether the vector stage contributed to this retrieval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorMode {
    /// BM25 and vector lists were fused with reciprocal-rank fusion.
    HybridRrf,
    /// Only lexical results are returned; see `vector_fallback_reason`.
    LexicalFallback,
}

/// Why a configured vector stage returned no vector list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VectorFallbackReason {
    /// The provider had no query embedding for this request.
    NoQueryEmbedding,
    /// No local embedder is configured or it reported itself unhealthy.
    EmbedderUnavailable,
    /// No vector collection exists for the requested project.
    NoCollection,
    /// The shard search or preview lookup failed.
    SearchFailed,
    /// The stage exceeded [`VECTOR_STAGE_TIMEOUT_MS`](super::VECTOR_STAGE_TIMEOUT_MS) (or the remaining stage budget).
    StageTimeout,
    /// All vector workers were occupied when this request arrived.
    WorkerSaturated,
    /// The provider panicked or its worker thread could not start.
    ProviderFailed,
}

pub struct CompactQuery {
    pub embedding: fw_core::rag_compact::QuantizedVector,
    pub index: Arc<fw_core::rag_compact::QuantizedIndex>,
    pub rows: Arc<[RagHitItem]>,
}

impl CompactQuery {
    fn hits(&self, limit: usize) -> Vec<RagHitItem> {
        if self.index.len() != self.rows.len() {
            return Vec::new();
        }
        let mut hits: Vec<_> = self
            .index
            .search(&self.embedding, limit)
            .unwrap_or_default()
            .into_iter()
            .map(|result| {
                let mut hit = self.rows[result.row].clone();
                hit.score = f64::from(result.score);
                hit
            })
            .collect();
        rank_hits(&mut hits);
        hits
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RagStageTimings {
    #[serde(skip)]
    pub retrieval: RetrievalReceipt,
    /// SQLite FTS5 BM25 stage (also accepted as `fts_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "fts_ms")]
    pub lexical_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_ms: Option<u64>,
    /// Reciprocal-rank fusion stage (also accepted as `rrf_ms`).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "rrf_ms")]
    pub fusion_ms: Option<u64>,
    /// Wall time of the whole retrieval; recorded only when a vector stage is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_mode: Option<VectorMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector_fallback_reason: Option<VectorFallbackReason>,
    /// True when thread retrieval errored during a hybrid search and was omitted so other sources could still contribute.
    #[serde(default, skip_serializing_if = "is_false")]
    pub threads_degraded: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl RagStageTimings {
    pub(crate) fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Outcome returned by a [`RagRetriever`] implementation.
#[derive(Debug, Clone, PartialEq)]
pub enum RagRetrievalOutcome {
    /// Index was available and returned zero or more hits.
    Hits(Vec<RagHitItem>),
    /// Index is missing, unconfigured, or unreadable (fail-open).
    Unavailable,
    /// Retrieval timed out within the backend (fail-open).
    Timeout,
}

/// Pluggable read-only retrieval backend for [`DynamicRagStage`](super::DynamicRagStage).
pub trait RagRetriever: Send + Sync {
    fn index_path(&self) -> Option<&Path> {
        None
    }

    fn retrieve(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> RagRetrievalOutcome;

    fn retrieve_timed(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> (RagRetrievalOutcome, RagStageTimings) {
        (
            self.retrieve(engine, query, project, max_hits, metadata_only, timeout),
            RagStageTimings::default(),
        )
    }
}
