use super::{
    MAX_QUERY_TERMS, MAX_THREAD_RAG_DELEGATES, MIN_TERM_LEN, RAG_STAGE_WORKER_THREAD_NAME,
    RagEngineKind, RagHitItem, RagRetrievalOutcome, RagRetriever, RagStageTimings,
    RagVectorProvider, VECTOR_STAGE_TIMEOUT_MS, VectorFallbackReason, VectorMode, VectorSearch,
    elapsed_ms,
    retrieval::{fuse, rank_hits},
};
use crate::{
    live_routes::RagBackend,
    thread_rag::{MIN_SUBSTANTIVE_TERM_CHARS, ThreadRagQuery, is_rag_stopword, search_records},
    threads::{StoreError, ThreadStore},
};
use std::{
    collections::BTreeSet,
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize, mpsc},
    thread,
    time::{Duration, Instant},
};

const SCORE_FALLBACK_PROBE: f64 = 1.0;

const STOP_WORDS: &[&str] = &[
    "the", "and", "for", "with", "that", "this", "from", "into", "about", "what", "when", "where",
    "which", "have", "does", "should", "could", "would", "please", "help", "can", "you", "are",
    "was", "were", "will", "just", "only", "also", "then", "than", "your", "our", "their",
];

/// Production pure-Rust local retriever combining [`ThreadStore`] conversation RAG
/// and an optional read-only [`RagBackend`] (`symbols.sqlite3` / `docs.sqlite3`).
#[derive(Clone)]
pub struct CompositeLocalRagRetriever {
    thread_state_dir: Option<PathBuf>,
    store: Arc<std::sync::OnceLock<ThreadStore>>,
    rag_backend: Option<Arc<dyn RagBackend>>,
    vectors: Option<Arc<dyn RagVectorProvider>>,
    vector_workers: Arc<AtomicUsize>,
    #[cfg(test)]
    vector_stage_timeout: Duration,
    federated: Option<Arc<dyn RagRetriever>>,
}

impl fmt::Debug for CompositeLocalRagRetriever {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompositeLocalRagRetriever")
            .field("thread_state_dir", &self.thread_state_dir)
            .field("has_rag_backend", &self.rag_backend.is_some())
            .field("has_vectors", &self.vectors.is_some())
            .field("has_federated", &self.federated.is_some())
            .finish()
    }
}

impl CompositeLocalRagRetriever {
    /// Construct an empty composite retriever (fails open with `Unavailable` until backends are attached).
    #[must_use]
    pub fn new() -> Self {
        Self {
            thread_state_dir: None,
            store: Default::default(),
            rag_backend: None,
            vectors: None,
            vector_workers: Default::default(),
            #[cfg(test)]
            vector_stage_timeout: Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS),
            federated: None,
        }
    }

    /// Attach `<state_dir>` containing `threads.json` for pure-Rust `DocThread` / `Hybrid` retrieval.
    #[must_use]
    pub fn with_thread_state_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.thread_state_dir = Some(dir.into());
        self.store = Default::default();
        self
    }

    /// Attach a read-only [`RagBackend`] (`symbols.sqlite3` / `docs.sqlite3`).
    #[must_use]
    pub fn with_rag_backend(mut self, backend: Arc<dyn RagBackend>) -> Self {
        self.rag_backend = Some(backend);
        self
    }

    /// Attach an optional federated peer retriever.
    #[must_use]
    pub fn with_federated(mut self, federated: Arc<dyn RagRetriever>) -> Self {
        self.federated = Some(federated);
        self
    }

    /// Attach a vector provider for hybrid BM25 + vector reciprocal-rank fusion.
    #[must_use]
    pub fn with_vectors(mut self, provider: Arc<dyn RagVectorProvider>) -> Self {
        self.vectors = Some(provider);
        self
    }

    /// Allow recall tests to tolerate scheduling delays on shared runners.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_vector_stage_timeout(mut self, timeout: Duration) -> Self {
        self.vector_stage_timeout = timeout;
        self
    }

    fn query_threads(
        &self,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
    ) -> Result<Option<Vec<RagHitItem>>, StoreError> {
        let Some(dir) = self.thread_state_dir.as_deref() else {
            return Ok(None);
        };
        let store = if let Some(store) = self.store.get() {
            store
        } else {
            let opened = ThreadStore::open(dir)?;
            self.store.get_or_init(|| opened)
        };
        let scope = project.map(str::trim).filter(|p| !p.is_empty());
        // Filter thread scope from lightweight metadata before loading any `.jsonl` message logs.
        let metadata = store.list_metadata()?;
        let mut threads = Vec::new();
        for meta in metadata {
            if meta.project_id.as_deref() != scope {
                continue;
            }
            match store.get_thread(&meta.id) {
                Ok(thread) if thread.project_id.as_deref() == scope => threads.push(thread),
                Ok(_) | Err(StoreError::NotFound(_)) => continue,
                Err(err) => return Err(err),
            }
        }
        // An empty project is available (the unfiltered store always includes Main Console).
        let delegates = if threads.is_empty() {
            Vec::new()
        } else {
            store.latest_delegates(MAX_THREAD_RAG_DELEGATES)?
        };
        let req = ThreadRagQuery {
            query: query.to_owned(),
            project_id: project.map(str::to_owned),
            thread_id: None,
            role: None,
            limit: Some(max_hits.max(1)),
            include_delegates: Some(true),
        };
        let Ok(res) = search_records(&threads, &delegates, &req) else {
            return Ok(None);
        };
        let hits = res
            .hits
            .into_iter()
            .map(|h| {
                let snippet = if metadata_only {
                    format!("title={} role={}", h.thread_title, h.role)
                } else {
                    h.snippet
                };
                RagHitItem {
                    source: "thread_rag".to_owned(),
                    path_or_id: format!("thread:{}", h.thread_id),
                    kind: h.kind.to_owned(),
                    score: h.score,
                    snippet,
                }
            })
            .collect();
        Ok(Some(hits))
    }

    fn query_tree(
        &self,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
    ) -> Option<Vec<RagHitItem>> {
        let db = self.rag_backend.as_deref()?.symbol_rebuild_path()?;
        let hits = crate::rag_sqlite::documents::tree_search(
            db,
            query,
            &extract_query_terms(query),
            project,
            max_hits,
        )?;
        Some(
            hits.into_iter()
                .map(|hit| RagHitItem {
                    source: hit.source,
                    path_or_id: hit.path,
                    kind: hit.kind,
                    score: hit.score.unwrap_or(SCORE_FALLBACK_PROBE),
                    snippet: if metadata_only {
                        String::new()
                    } else {
                        hit.snippet
                    },
                })
                .collect(),
        )
    }

    fn query_index_probe(
        &self,
        query: &str,
        max_hits: usize,
        symbols_only: bool,
        project: Option<&str>,
    ) -> Option<Vec<RagHitItem>> {
        let backend = self.rag_backend.as_deref()?;
        let terms = extract_query_terms(query);
        if terms.is_empty() {
            return Some(Vec::new());
        }
        let report = if let Some(project) = project {
            backend.probe_project(&terms, project, !symbols_only)
        } else if symbols_only {
            backend.probe_symbols_only(&terms)
        } else {
            backend.probe(&terms)
        };
        if !report.available {
            return None;
        }
        let hits = report
            .hits
            .into_iter()
            .filter(|h| project.is_none_or(|id| h.source == id))
            .take(max_hits.max(1))
            .map(|h| RagHitItem {
                source: if h.source.is_empty() {
                    "symbol_index".to_owned()
                } else {
                    h.source
                },
                path_or_id: h.path,
                kind: h.kind,
                score: h.score.unwrap_or(SCORE_FALLBACK_PROBE),
                snippet: format!("lines={} est_tokens={}", h.lines, h.tokens_est),
            })
            .collect();
        Some(hits)
    }
}

impl Default for CompositeLocalRagRetriever {
    fn default() -> Self {
        Self::new()
    }
}

impl RagRetriever for CompositeLocalRagRetriever {
    fn index_path(&self) -> Option<&Path> {
        self.rag_backend.as_deref()?.sync_path()
    }

    fn retrieve(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> RagRetrievalOutcome {
        self.retrieve_timed(engine, query, project, max_hits, metadata_only, timeout)
            .0
    }

    fn retrieve_timed(
        &self,
        engine: RagEngineKind,
        query: &str,
        project: Option<&str>,
        max_hits: usize,
        metadata_only: bool,
        timeout: Duration,
    ) -> (RagRetrievalOutcome, RagStageTimings) {
        let mut times = RagStageTimings::default();
        let started = Instant::now();
        let outcome = match engine {
            RagEngineKind::TreeIndex => {
                let hits = self.query_tree(query, project, max_hits, metadata_only);
                times.lexical_ms = Some(elapsed_ms(started));
                times.retrieval.indexed_present = hits.as_ref().is_some_and(|h| !h.is_empty());
                hits.map_or(RagRetrievalOutcome::Unavailable, RagRetrievalOutcome::Hits)
            }
            RagEngineKind::None => RagRetrievalOutcome::Hits(Vec::new()),
            RagEngineKind::SymbolAst => {
                match self.query_index_probe(query, max_hits, true, project) {
                    Some(hits) => RagRetrievalOutcome::Hits(hits),
                    None => RagRetrievalOutcome::Unavailable,
                }
            }
            RagEngineKind::DocThread => {
                match self.query_threads(query, project, max_hits, metadata_only) {
                    Ok(Some(hits)) => RagRetrievalOutcome::Hits(hits),
                    Ok(None) | Err(_) => RagRetrievalOutcome::Unavailable,
                }
            }
            RagEngineKind::Hybrid => 'hybrid: {
                // Degrade gracefully when thread storage fails so healthy local/vector sources still contribute.
                let threads = match self.query_threads(query, project, max_hits, metadata_only) {
                    Ok(threads) => threads,
                    Err(err) => {
                        eprintln!("fw-daemon: hybrid rag thread search degraded: {err}");
                        times.threads_degraded = true;
                        None
                    }
                };
                let probe = self.query_index_probe(query, max_hits, false, project);
                let tree = self.query_tree(query, project, max_hits, metadata_only);
                let mut available = probe.is_some() || threads.is_some() || tree.is_some();
                let mut hits = tree.unwrap_or_default();
                for hit in probe.unwrap_or_default() {
                    if !hits.iter().any(|h| {
                        h.kind == "tree_index"
                            && h.source == hit.source
                            && h.path_or_id == hit.path_or_id
                    }) {
                        hits.push(hit);
                    }
                }
                times.retrieval.indexed_present = !hits.is_empty();
                hits.extend(threads.unwrap_or_default());
                rank_hits(&mut hits);
                if self.rag_backend.is_some() || self.thread_state_dir.is_some() {
                    times.lexical_ms = Some(elapsed_ms(started));
                }
                if let Some(provider) = &self.vectors {
                    let vector_start = Instant::now();
                    #[cfg(not(test))]
                    let cap = Duration::from_millis(VECTOR_STAGE_TIMEOUT_MS);
                    #[cfg(test)]
                    let cap = self.vector_stage_timeout;
                    let budget = cap.min(timeout.saturating_sub(started.elapsed()));
                    let top_k = max_hits.max(1);
                    let result = run_vector_stage(
                        &self.vector_workers,
                        provider,
                        query,
                        project,
                        metadata_only,
                        top_k,
                        budget,
                    );
                    if let VectorSearch::Verified { hits, stale } = &result {
                        times.retrieval.stale_excluded_count = *stale;
                        if *stale > 0 || !hits.is_empty() {
                            times.retrieval.embedding_fresh = Some(*stale == 0);
                            times.retrieval.indexed_present = true;
                        }
                    }
                    match result {
                        VectorSearch::Hits(vectors)
                        | VectorSearch::Verified { hits: vectors, .. } => {
                            available = true;
                            times.vector_ms = Some(elapsed_ms(vector_start));
                            times.vector_mode = Some(VectorMode::HybridRrf);
                            if !vectors.is_empty() {
                                times.retrieval.indexed_present = true;
                                let fusion_start = Instant::now();
                                hits = fuse(hits, vectors);
                                times.fusion_ms = Some(elapsed_ms(fusion_start));
                            }
                        }
                        VectorSearch::Fallback(reason) => {
                            if reason == VectorFallbackReason::StageTimeout {
                                times.vector_ms = Some(elapsed_ms(vector_start));
                            }
                            times.vector_mode = Some(VectorMode::LexicalFallback);
                            times.vector_fallback_reason = Some(reason);
                        }
                    }
                    times.total_ms = Some(elapsed_ms(started));
                }
                if !available && hits.is_empty() && !times.retrieval.indexed_present {
                    break 'hybrid RagRetrievalOutcome::Unavailable;
                }
                hits.truncate(max_hits.max(1));
                RagRetrievalOutcome::Hits(hits)
            }
            RagEngineKind::Federated => match self.federated.as_deref() {
                Some(peer) => {
                    peer.retrieve(engine, query, project, max_hits, metadata_only, timeout)
                }
                None => RagRetrievalOutcome::Unavailable,
            },
        };
        if (engine == RagEngineKind::SymbolAst && self.rag_backend.is_some())
            || (engine == RagEngineKind::DocThread && self.thread_state_dir.is_some())
        {
            times.lexical_ms = Some(elapsed_ms(started));
        }
        crate::rag_telemetry::record_retrieval(engine, query, &outcome, &times, elapsed_ms(started));
        (outcome, times)
    }
}

// An uncooperative third-party provider may outlive its receiver. Charge
// admission until the actual worker exits, including panic and spawn failure.
const MAX_VECTOR_WORKERS: usize = 8;
struct WorkerSlot(Arc<AtomicUsize>);

impl WorkerSlot {
    fn acquire(active: &Arc<AtomicUsize>) -> Result<Self, VectorFallbackReason> {
        use std::sync::atomic::Ordering::Relaxed;
        #[allow(deprecated)] // try_update is newer than the daemon's Rust 1.89 minimum.
        active
            .fetch_update(Relaxed, Relaxed, |n| {
                (n < MAX_VECTOR_WORKERS).then_some(n + 1)
            })
            .map(|_| Self(Arc::clone(active)))
            .map_err(|_| VectorFallbackReason::WorkerSaturated)
    }
}
impl Drop for WorkerSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Run one vector search on a worker so a slow embedder or shard scan cannot stall the turn.
fn run_vector_stage(
    active: &Arc<AtomicUsize>,
    provider: &Arc<dyn RagVectorProvider>,
    query: &str,
    project: Option<&str>,
    metadata_only: bool,
    top_k: usize,
    budget: Duration,
) -> VectorSearch {
    if budget.is_zero() {
        return VectorSearch::Fallback(VectorFallbackReason::StageTimeout);
    }
    let deadline = Instant::now() + budget;
    let slot = match WorkerSlot::acquire(active) {
        Ok(slot) => slot,
        Err(reason) => return VectorSearch::Fallback(reason),
    };
    let (tx, rx) = mpsc::channel();
    let provider = Arc::clone(provider);
    let (query, project) = (query.to_owned(), project.map(str::to_owned));
    let spawned = thread::Builder::new()
        .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
        .spawn(move || {
            let _slot = slot;
            let result =
                provider.search_until(&query, project.as_deref(), metadata_only, top_k, deadline);
            let _ = tx.send(result);
        });
    if spawned.is_err() {
        return VectorSearch::Fallback(VectorFallbackReason::ProviderFailed);
    }
    match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(result) if Instant::now() < deadline => result,
        Ok(_) => VectorSearch::Fallback(VectorFallbackReason::StageTimeout),
        Err(mpsc::RecvTimeoutError::Timeout) => {
            VectorSearch::Fallback(VectorFallbackReason::StageTimeout)
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            VectorSearch::Fallback(VectorFallbackReason::ProviderFailed)
        }
    }
}

/// Extract bounded, normalized lowercase search terms from a prompt for index probing.
#[must_use]
pub fn extract_query_terms(prompt: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut terms = Vec::new();
    let mut current = String::new();
    let push_term = |raw: &str, seen: &mut BTreeSet<String>, terms: &mut Vec<String>| {
        let trimmed = raw.trim_matches(|c| c == '_' || c == '-' || c == '.');
        let min_chars = MIN_TERM_LEN.max(MIN_SUBSTANTIVE_TERM_CHARS);
        if trimmed.chars().count() < min_chars
            || STOP_WORDS.contains(&trimmed)
            || is_rag_stopword(trimmed)
        {
            return;
        }
        if (trimmed.contains('-') || trimmed.contains('_'))
            && !trimmed.split(['-', '_', '.']).any(|part| {
                part.chars().count() >= min_chars
                    && !STOP_WORDS.contains(&part)
                    && !is_rag_stopword(part)
            })
        {
            return;
        }
        if terms.len() < MAX_QUERY_TERMS && seen.insert(trimmed.to_owned()) {
            terms.push(trimmed.to_owned());
        }
    };

    for ch in prompt.chars() {
        if ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.') {
            for lc in ch.to_lowercase() {
                current.push(lc);
            }
        } else if !current.is_empty() {
            push_term(&current, &mut seen, &mut terms);
            current.clear();
            if terms.len() >= MAX_QUERY_TERMS {
                break;
            }
        }
    }
    if !current.is_empty() && terms.len() < MAX_QUERY_TERMS {
        push_term(&current, &mut seen, &mut terms);
    }
    terms
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_busy_workers_report_saturation_without_charging_a_ninth_slot() {
        use std::sync::atomic::Ordering::Relaxed;
        let retriever = CompositeLocalRagRetriever::new();
        let active = &retriever.vector_workers;
        let mut workers: Vec<_> = (0..8)
            .map(|_| WorkerSlot::acquire(active).unwrap())
            .collect();
        assert!(matches!(
            WorkerSlot::acquire(&retriever.clone().vector_workers),
            Err(VectorFallbackReason::WorkerSaturated)
        ));
        assert_eq!(active.load(Relaxed), 8);
        let other = CompositeLocalRagRetriever::new();
        assert!(WorkerSlot::acquire(&other.vector_workers).is_ok());
        workers.pop();
        assert!(WorkerSlot::acquire(active).is_ok());
        drop(workers);
        assert_eq!(active.load(Relaxed), 0);
    }

    #[test]
    fn warmed_thread_search_reports_delegate_directory_failure() {
        let dir = crate::storage::tests::temp_root("warm-delegate-error");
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
        let query = |engine| {
            retriever.retrieve(
                engine,
                "turboprobe",
                None,
                10,
                false,
                Duration::from_secs(1),
            )
        };
        assert!(matches!(
            query(RagEngineKind::DocThread),
            RagRetrievalOutcome::Hits(_)
        ));
        assert!(
            matches!(query(RagEngineKind::Hybrid), RagRetrievalOutcome::Hits(h) if !h.is_empty())
        );
        let delegates = retriever.store.get().unwrap().delegates_dir();
        std::fs::remove_dir(delegates).unwrap();
        std::fs::write(delegates, b"not a directory").unwrap();
        assert!(
            matches!(query(RagEngineKind::SymbolAst), RagRetrievalOutcome::Hits(h) if !h.is_empty())
        );
        assert!(matches!(
            query(RagEngineKind::DocThread),
            RagRetrievalOutcome::Unavailable
        ));
        let (hybrid_outcome, hybrid_times) = retriever.retrieve_timed(
            RagEngineKind::Hybrid,
            "turboprobe",
            None,
            10,
            false,
            Duration::from_secs(1),
        );
        assert!(matches!(hybrid_outcome, RagRetrievalOutcome::Hits(h) if !h.is_empty()));
        assert!(hybrid_times.threads_degraded);
        let _ = std::fs::remove_dir_all(dir);
    }

    struct StaticVectorProvider(VectorSearch);

    impl RagVectorProvider for StaticVectorProvider {
        fn query(&self, _: &str, _: Option<&str>, _: bool) -> Option<super::super::CompactQuery> {
            None
        }

        fn search(&self, _: &str, _: Option<&str>, _: bool, _: usize) -> VectorSearch {
            self.0.clone()
        }
    }

    #[test]
    fn hybrid_degrades_with_healthy_vectors_and_fails_when_all_sources_fail() {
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
    fn query_threads_filters_scope_before_loading_jsonl_logs() {
        use crate::threads::{NewMessage, NewThread};
        let dir = crate::storage::tests::temp_root("scope-before-load");
        let store = ThreadStore::open(&dir).unwrap();
        let retriever = CompositeLocalRagRetriever::new().with_thread_state_dir(&dir);
        let now = chrono::Utc::now();
        for project in ["alpha", "bravo"] {
            store
                .create_thread(
                    NewThread {
                        id: Some(project.into()),
                        title: project.into(),
                        provider: "codex".into(),
                        model: "m".into(),
                        project_id: Some(project.into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    project,
                    NewMessage {
                        id: Some("first".into()),
                        role: "user".into(),
                        content: "turboprobe scoped payload".into(),
                        finish_reason: None,
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }
        // Corrupt bravo's JSONL log; out-of-scope queries must never read it.
        let bravo_log = store.threads_dir().join("bravo.messages.jsonl");
        std::fs::write(&bravo_log, b"{not valid jsonl\n").unwrap();

        let alpha_hits = retriever
            .query_threads("turboprobe", Some("alpha"), 10, false)
            .expect("alpha query must not load bravo log")
            .unwrap();
        assert_eq!(alpha_hits.len(), 1);
        assert_eq!(alpha_hits[0].path_or_id, "thread:alpha");

        let unscoped_hits = retriever
            .query_threads("turboprobe", None, 10, false)
            .expect("unscoped query must not load project logs")
            .unwrap();
        assert!(unscoped_hits.is_empty());

        assert!(
            retriever
                .query_threads("turboprobe", Some("bravo"), 10, false)
                .is_err(),
            "in-scope corrupt log must still fail"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn warm_thread_search_tracks_edits_scope_and_deletion() {
        use crate::threads::{NewMessage, NewThread};
        let dir = crate::storage::tests::temp_root("warm-scope");
        let store = ThreadStore::open(&dir).unwrap();
        let retriever = CompositeLocalRagRetriever::new().with_thread_state_dir(&dir);
        let now = chrono::Utc::now();
        for project in ["alpha", "bravo"] {
            store
                .create_thread(
                    NewThread {
                        id: Some(project.into()),
                        title: project.into(),
                        provider: "codex".into(),
                        model: "m".into(),
                        project_id: Some(project.into()),
                    },
                    now,
                )
                .unwrap();
            store
                .append_message(
                    project,
                    NewMessage {
                        id: Some("first".into()),
                        role: "user".into(),
                        content: "turboprobe turboprobe".into(),
                        finish_reason: None,
                        partial: false,
                    },
                    now,
                )
                .unwrap();
        }
        let query = |scope, metadata_only| {
            retriever
                .query_threads("turboprobe", Some(scope), 10, metadata_only)
                .unwrap()
                .unwrap()
        };
        assert!(retriever.query_threads("turboprobe", None, 10, false).unwrap().unwrap().is_empty());
        let hits = query("alpha", false);
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|h| h.path_or_id == "thread:alpha"));
        assert_eq!(hits, query("alpha", false));
        assert!(!query("alpha", true)[0].snippet.contains("turboprobe"));
        let path = store.threads_dir().join("alpha.messages.jsonl");
        let bytes = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, bytes.replace("turboprobe", "otherprobe")).unwrap();
        assert!(query("alpha", false).is_empty());
        store.delete_thread("bravo").unwrap();
        assert!(query("bravo", false).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
