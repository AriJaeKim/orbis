use serde::{Deserialize, Serialize};
/// One retrieved context item returned by a [`RagRetriever`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RagHitItem {
    pub source: String,
    pub path_or_id: String,
    pub kind: String,
    pub score: f64,
    pub snippet: String,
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
    /// The stage exceeded `VECTOR_STAGE_TIMEOUT_MS` (or the remaining stage budget).
    StageTimeout,
    /// All vector workers were occupied when this request arrived.
    WorkerSaturated,
    /// The provider panicked or its worker thread could not start.
    ProviderFailed,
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectScope {
    #[default]
    Unscoped,
    Project,
}

/// Per-query evidence only. No user-controlled text, project identifiers or paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetrievalReceipt {
    /// An index was available in scope, independently of matches and visibility filtering.
    pub indexed_present: bool,
    /// None means no embedding was checked against a chunk digest.
    pub embedding_fresh: Option<bool>,
    pub visibility_filtered_count: usize,
    pub injected_count: usize,
    pub stale_excluded_count: usize,
    pub project_scope: ProjectScope,
}

/// Retrieval engine selected by `DynamicRagRouter`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RagEngineKind {
    /// Symbol / AST + Callers RAG (`symbols.sqlite3`).
    SymbolAst,
    /// Documentation + Thread Conversation RAG (`docs.sqlite3` + `thread_rag`).
    DocThread,
    /// Hybrid FTS5 + Embeddings / Thread RRF retrieval.
    #[default]
    Hybrid,
    /// Federated Tailscale Peer RAG (preferred for thin/wearable devices when peer available).
    Federated,
    /// Local Markdown outlines from scoped native document snapshots.
    TreeIndex,
    /// Skip retrieval completely (zero extra tokens/latency).
    None,
}

impl RagEngineKind {
    /// All supported engine kinds in canonical order.
    pub const ALL: [Self; 6] = [
        Self::SymbolAst,
        Self::DocThread,
        Self::Hybrid,
        Self::Federated,
        Self::TreeIndex,
        Self::None,
    ];

    /// Canonical lowercase snake_case wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SymbolAst => "symbol_ast",
            Self::DocThread => "doc_thread",
            Self::Hybrid => "hybrid",
            Self::Federated => "federated",
            Self::TreeIndex => "tree_index",
            Self::None => "none",
        }
    }

    /// Parse a canonical lowercase snake_case wire string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "symbol_ast" => Some(Self::SymbolAst),
            "doc_thread" => Some(Self::DocThread),
            "hybrid" => Some(Self::Hybrid),
            "federated" => Some(Self::Federated),
            "tree_index" => Some(Self::TreeIndex),
            "none" | "off" => Some(Self::None),
            _ => None,
        }
    }

    /// Returns `true` when this engine performs retrieval.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}
/// Raw hit returned by [`RagSqliteProbeRunner::query_terms`] before Rust-side scrubbing and ranking.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct RawRagProbeHit {
    pub path: String,
    #[serde(default)]
    pub symbol: String,
    #[serde(default)]
    pub snippet: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_hit_lines")]
    pub lines: u64,
    #[serde(default)]
    pub score: Option<f64>,
    #[serde(default)]
    pub tokens_est: u64,
    #[serde(default)]
    pub file_tokens_est: Option<u64>,
}

fn default_hit_lines() -> u64 {
    1
}
pub const DEFAULT_EMBED_MODEL: &str = "BAAI/bge-small-en-v1.5";
