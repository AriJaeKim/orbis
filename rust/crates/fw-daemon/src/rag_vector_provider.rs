//! Live vector provider for hybrid retrieval: embeds the query with a pluggable local
//! embedder, scans the project's compact int8 shards with the SIMD kernel in
//! `fw_core::rag_compact`, and resolves the matching chunk digests to policy-safe
//! previews. Any missing piece degrades to lexical-only retrieval with a stated reason;
//! a semantic score is never invented.
use crate::{
    dynamic_rag::{
        CompactQuery, RagHitItem, RagVectorProvider, VECTOR_STAGE_TIMEOUT_MS, VectorFallbackReason,
        VectorSearch, extract_query_terms,
    },
    rag_collections::{ShardSearchError, search_sharded},
    rag_sqlite::{self, MAX_QUERY_TOP_K, SQLITE_QUERY_DEADLINE_MS},
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

/// Vector candidates fetched per requested hit so path demotion can reorder before the cut.
const CANDIDATE_OVERFETCH: usize = 2;
/// Directory (under the Fleet Watch dir) holding the sharded compact vector collections.
const VECTORS_SUBDIR: &str = "index/vectors";
/// Tokens-per-line estimate used when a chunk row carries no token count (matches the lexical probe).
const FALLBACK_TOKENS_PER_LINE: i64 = 10;

/// A query embedding and the vector namespace (`scope`) its producer wrote shards under.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryEmbedding {
    /// Indexers store vectors under a scope string, normally the embedding model id.
    pub scope: String,
    pub vector: Vec<f32>,
}

/// Why a query could not be embedded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmbedError {
    /// No embedder is configured, or it reports itself unhealthy.
    Unavailable,
    /// The embedder did not answer within the budget.
    Timeout,
}

/// Pluggable query embedder (local model, loopback server, or a deterministic test double).
pub trait QueryEmbedder: Send + Sync {
    /// Embed `text`, giving up after `budget`.
    fn embed(&self, text: &str, budget: Duration) -> Result<QueryEmbedding, EmbedError>;
}

/// Embedder used when no local embedding model is configured: always reports unavailable.
#[derive(Clone, Copy, Debug, Default)]
pub struct UnavailableEmbedder;

impl QueryEmbedder for UnavailableEmbedder {
    fn embed(&self, _: &str, _: Duration) -> Result<QueryEmbedding, EmbedError> {
        Err(EmbedError::Unavailable)
    }
}

/// [`RagVectorProvider`] over `<fw_dir>/index/vectors` compact shards.
pub struct CompactCollectionVectorProvider {
    vectors_root: PathBuf,
    embedder: Arc<dyn QueryEmbedder>,
    chunk_dbs: Vec<PathBuf>,
    cross_project: bool,
}

struct ChunkPreview {
    source: String,
    file: String,
    lines: i64,
    tokens_est: i64,
}

impl CompactCollectionVectorProvider {
    /// `chunk_dbs` hold the `chunks(embed_digest, file, ...)` rows the shard digests refer to.
    #[must_use]
    pub fn new(
        vectors_root: impl Into<PathBuf>,
        embedder: Arc<dyn QueryEmbedder>,
        chunk_dbs: Vec<PathBuf>,
    ) -> Self {
        Self {
            vectors_root: vectors_root.into(),
            embedder,
            chunk_dbs,
            cross_project: false,
        }
    }

    /// Build the provider for a Fleet Watch dir, or `None` when it has no vector collections dir.
    /// `symbols_db` is the primary index; its sibling `docs.sqlite3` is read too.
    #[must_use]
    pub fn for_fw_dir(
        fw_dir: &Path,
        embedder: Arc<dyn QueryEmbedder>,
        symbols_db: Option<&Path>,
    ) -> Option<Self> {
        let root = fw_dir.join(VECTORS_SUBDIR);
        if !root.is_dir() {
            return None;
        }
        let mut dbs = Vec::new();
        if let Some(symbols) = symbols_db {
            dbs.push(symbols.to_owned());
            if let Some(parent) = symbols.parent() {
                dbs.push(parent.join("docs.sqlite3"));
            }
        }
        Some(Self::new(root, embedder, dbs))
    }

    /// Also merge the global scope and every other project's shards into one ranking.
    #[must_use]
    pub fn with_cross_project(mut self, enabled: bool) -> Self {
        self.cross_project = enabled;
        self
    }

    fn previews(&self, digests: &[String], deadline: Instant) -> HashMap<String, ChunkPreview> {
        let mut found = HashMap::new();
        let marks = vec!["?"; digests.len()].join(",");
        let sql = format!(
            "SELECT embed_digest, file, start_line, end_line, token_estimate
             FROM chunks WHERE embed_digest IN ({marks})"
        );
        for db in &self.chunk_dbs {
            let Some(conn) = rag_sqlite::open_readonly_sqlite(db, deadline) else {
                continue;
            };
            let source = db
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("index")
                .to_owned();
            // A database without a digest-bearing chunks table simply contributes nothing.
            let Ok(mut stmt) = conn.prepare(&sql) else {
                continue;
            };
            let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(digests.iter())) else {
                continue;
            };
            while let Ok(Some(row)) = rows.next() {
                let (Ok(digest), Ok(file)) = (row.get::<_, String>(0), row.get::<_, String>(1))
                else {
                    continue;
                };
                let start: i64 = row.get(2).unwrap_or(1);
                let end: i64 = row.get(3).unwrap_or(start);
                let lines = end.saturating_sub(start).saturating_add(1).max(1);
                let tokens_est = row
                    .get::<_, Option<i64>>(4)
                    .ok()
                    .flatten()
                    .unwrap_or_else(|| lines.saturating_mul(FALLBACK_TOKENS_PER_LINE));
                found.entry(digest).or_insert(ChunkPreview {
                    source: source.clone(),
                    file,
                    lines,
                    tokens_est,
                });
            }
        }
        found
    }
}

impl RagVectorProvider for CompactCollectionVectorProvider {
    /// The live provider streams shards instead of materialising an in-memory index.
    fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<CompactQuery> {
        None
    }

    fn search(
        &self,
        text: &str,
        project: Option<&str>,
        _metadata_only: bool,
        top_k: usize,
    ) -> VectorSearch {
        use VectorFallbackReason as Reason;
        let embedding = match self
            .embedder
            .embed(text, Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS))
        {
            Ok(embedding) => embedding,
            Err(EmbedError::Unavailable) => {
                return VectorSearch::Fallback(Reason::EmbedderUnavailable);
            }
            Err(EmbedError::Timeout) => return VectorSearch::Fallback(Reason::StageTimeout),
        };
        let top_k = top_k.max(1);
        let fetch = top_k
            .saturating_mul(CANDIDATE_OVERFETCH)
            .min(MAX_QUERY_TOP_K);
        let shard_hits = match search_sharded(
            &self.vectors_root,
            project,
            self.cross_project,
            &embedding.scope,
            &embedding.vector,
            fetch,
        ) {
            Ok(hits) => hits,
            Err(ShardSearchError::NoShards) => return VectorSearch::Fallback(Reason::NoCollection),
            Err(ShardSearchError::DeadlineExceeded) => {
                return VectorSearch::Fallback(Reason::StageTimeout);
            }
            Err(ShardSearchError::Failed) => return VectorSearch::Fallback(Reason::SearchFailed),
        };
        let digests: Vec<String> = shard_hits.iter().map(|hit| hit.digest.clone()).collect();
        let previews = if digests.is_empty() {
            HashMap::new()
        } else {
            let deadline = Instant::now() + Duration::from_millis(SQLITE_QUERY_DEADLINE_MS);
            self.previews(&digests, deadline)
        };
        let terms = extract_query_terms(text);
        let mut hits: Vec<RagHitItem> = shard_hits
            .into_iter()
            .filter_map(|hit| {
                let chunk = previews.get(&hit.digest)?;
                let weight = rag_sqlite::path_weight(&chunk.file, &terms);
                Some(RagHitItem {
                    source: chunk.source.clone(),
                    path_or_id: chunk.file.clone(),
                    kind: "chunk".to_owned(),
                    score: f64::from(hit.score) * weight,
                    snippet: format!("lines={} est_tokens={}", chunk.lines, chunk.tokens_est),
                })
            })
            .collect();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path_or_id.cmp(&b.path_or_id))
        });
        hits.truncate(top_k);
        VectorSearch::Hits(hits)
    }
}
