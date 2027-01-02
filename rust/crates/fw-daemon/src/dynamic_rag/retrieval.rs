use super::RagEngineKind;
use fw_core::rag_mrl_funnel::search_with_funnel;
use std::path::Path;
use std::{sync::Arc, time::Duration};

pub use crate::ports::retrieval::{
    RagHitItem, RagRetrievalOutcome, RagStageTimings, VectorFallbackReason, VectorMode,
};

pub(super) const RRF_K: f64 = 60.0;
#[cfg(test)]
const BM25_WEIGHT: f64 = 1.0;
#[cfg(test)]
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
#[cfg(test)]
pub(super) fn fuse(lexical: Vec<RagHitItem>, vectors: Vec<RagHitItem>) -> Vec<RagHitItem> {
    super::intent::fuse_rrf_weighted(lexical, vectors, BM25_WEIGHT, VECTOR_WEIGHT, RRF_K)
}

/// A project-scoped compact index and its row-aligned, policy-safe previews.
/// Providers return None when no matching query embedding is available.
pub trait RagVectorProvider: Send + Sync {
    /// Nonblocking hint checked before the vector worker starts.
    fn vector_budget(&self) -> Duration {
        Duration::from_millis(super::VECTOR_STAGE_TIMEOUT_MS)
    }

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
        let found = if self.index.dimensions() == fw_core::rag_compact::SIGN_DIMS
            && fw_core::rag_mrl_funnel::funnel_applies(&self.index, limit)
        {
            let sidecar = self.index.binary_sign_sidecar();
            self.index.search_with_sign_filter(
                sidecar.as_ref(),
                &self.embedding,
                limit,
                fw_core::rag_mrl_funnel::DEFAULT_MRL_OVERSAMPLE_FACTOR,
            )
        } else {
            search_with_funnel(&self.index, &self.embedding, limit)
        };
        let mut hits: Vec<_> = found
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
