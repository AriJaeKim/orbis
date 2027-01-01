impl RagVectorProvider for CompactCollectionVectorProvider {
    fn vector_budget(&self) -> Duration {
        use crate::dynamic_rag::{VECTOR_RELOAD_ALLOWANCE_MS, VECTOR_STAGE_TIMEOUT_MS};
        let extra = if self.embedder.needs_reload() { VECTOR_RELOAD_ALLOWANCE_MS } else { 0 };
        Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS + extra)
    }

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
        self.search_until(
            text,
            project,
            _metadata_only,
            top_k,
            Instant::now() + self.vector_budget(),
        )
    }

    fn search_until(
        &self,
        text: &str,
        project: Option<&str>,
        _metadata_only: bool,
        top_k: usize,
        deadline: Instant,
    ) -> VectorSearch {
        use VectorFallbackReason as Reason;
        let Ok(left) = time_left(deadline) else {
            return VectorSearch::Fallback(Reason::StageTimeout);
        };
        let clean = fw_core::secrets::redact_rule(text);
        let text = clean.as_str();
        let embedding = match self.embedder.embed(
            text,
            left.min(self.vector_budget()),
        ) {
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
        let shard_hits = match search_sharded_until(
            &self.vectors_root,
            ShardSelection {
                project,
                cross_project: self.cross_project,
                domains: &[Domain::Docs, Domain::Symbols, Domain::MemoryPatterns],
            },
            &embedding.scope,
            &embedding.vector,
            fetch,
            deadline,
        ) {
            Ok(hits) => hits,
            Err(ShardSearchError::NoShards) => return VectorSearch::Fallback(Reason::NoCollection),
            Err(ShardSearchError::DeadlineExceeded) => {
                return VectorSearch::Fallback(Reason::StageTimeout);
            }
            Err(ShardSearchError::Failed) => return VectorSearch::Fallback(Reason::SearchFailed),
        };
        if shard_hits.is_empty() {
            return VectorSearch::Hits(Vec::new());
        }
        let Some(mut previews) = self.previews(&shard_hits, deadline) else {
            return VectorSearch::Fallback(if Instant::now() >= deadline {
                Reason::StageTimeout
            } else {
                Reason::SearchFailed
            });
        };
        let terms = extract_query_terms(text);
        let candidates = shard_hits.len();
        let mut hits: Vec<RagHitItem> = shard_hits
            .into_iter()
            .enumerate()
            .filter_map(|(index, hit)| {
                // Sanitized patterns are self-contained and have no backing SQLite preview.
                if hit.key.domain == Domain::MemoryPatterns {
                    return Some(RagHitItem {
                        source: "memory_patterns".into(),
                        path_or_id: hit.digest.clone(),
                        kind: "pattern".into(),
                        score: f64::from(hit.score),
                        snippet: hit.digest,
                    });
                }
                let chunk = previews.remove(&index)?;
                let weight = rag_sqlite::path_weight(&chunk.file, &terms);
                Some(RagHitItem {
                    source: chunk.source,
                    path_or_id: chunk.file,
                    kind: chunk.kind.to_owned(),
                    score: f64::from(hit.score) * weight,
                    snippet: format!("lines={} est_tokens={}", chunk.lines, chunk.tokens_est),
                })
            })
            .collect();
        let stale = candidates - hits.len();
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path_or_id.cmp(&b.path_or_id))
        });
        hits.truncate(top_k);
        VectorSearch::Verified { hits, stale }
    }
}
