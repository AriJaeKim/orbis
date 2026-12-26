use super::{
    DeviceTier, DynamicRagRouter, ProjectScope, RAG_STAGE_TIMEOUT_MS, RAG_STAGE_WORKER_THREAD_NAME,
    RagEngineKind, RagPolicyConfig, RagPolicyError, RagPolicyStore, RagRetrievalOutcome,
    RagRetriever, RagRouteDecision, RagRouteInput, RagStageTimings, RagUiMode, RetrievalReceipt,
    attach_rag_context_to_user_tail, elapsed_ms,
    tail::{dedup_hits, format_hits_for_tail},
};
use crate::personal_rag;
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

/// Longest file walk for a prompt that did not ask for its own files or logs.
/// The walk keeps the hits found by then, or falls back to the index results.
const IMPLICIT_FILE_WALK_BUDGET_MS: u64 = 15;

/// How often a waiting stage checks whether its caller gave up.
const INTERRUPT_POLL_MS: u64 = 20;

/// Words that ask for a file, note or log. The walk then gets its full time, even
/// when the symbol index already filled the page.
fn asks_for_files(query: &str) -> bool {
    query.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(
            word.to_ascii_lowercase().as_str(),
            "personal" | "log" | "logs" | "logging" | "crash" | "crashes" | "txt"
                | "note" | "notes" | "file" | "files" | "document" | "documents" | "doc" | "docs"
                | "md" | "pdf" | "recall" | "meeting" | "summary"
        )
    })
}

/// Time for the file walk, given what is `remaining` of the retrieval timeout.
fn file_walk_budget(full_walk: bool, remaining: Duration) -> Duration {
    // Leave time for the worker to return after reaching the scanner's deadline.
    let half = remaining / 2;
    if full_walk {
        half
    } else {
        half.min(Duration::from_millis(IMPLICIT_FILE_WALK_BUDGET_MS))
    }
}

/// Status string recorded for a pre-execution RAG stage in `PromptTraceStore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RagStageStatus {
    /// Context was retrieved and appended to the user-turn tail.
    Ok,
    /// Router intentionally skipped RAG (e.g., trivial prompt or inline file provided).
    Skipped,
    /// Toggle `rag_auto_inject` was disabled globally, per-project, or per-request.
    Disabled,
    /// No index was available (fail-open; prompt proceeds unmodified).
    Unavailable,
    /// Retrieval exceeded [`RAG_STAGE_TIMEOUT_MS`] (fail-open; prompt proceeds unmodified).
    Timeout,
    /// Index was available and queried, but returned zero matching hits.
    Empty,
}

impl RagStageStatus {
    /// Canonical lowercase status string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Skipped => "skipped",
            Self::Disabled => "disabled",
            Self::Unavailable => "unavailable",
            Self::Timeout => "timeout",
            Self::Empty => "empty",
        }
    }
}

/// Structured trace metadata recorded in `PromptTraceStore` for UI Console & Orbis 3D Trace Orbit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RagTraceRecord {
    #[serde(default)]
    pub retrieval_receipt: RetrievalReceipt,
    #[serde(default)]
    pub rag_reason: String,
    pub rag_engine: String,
    pub rag_hits: usize,
    pub rag_latency_ms: u64,
    #[serde(default, skip_serializing_if = "RagStageTimings::is_empty")]
    pub stage_timings: RagStageTimings,
    pub rag_status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rag_sources: Vec<String>,
    #[serde(default)]
    pub injected_bytes: usize,
}

/// Complete output of running [`DynamicRagStage::execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RagStageResult {
    /// User-turn prompt with bounded retrieved context appended ONLY at the tail (or unmodified).
    pub prompt: String,
    /// Routing decision produced by [`DynamicRagRouter`].
    pub decision: RagRouteDecision,
    /// Structured trace payload for [`crate::web_host_routes::PromptTraceStore`].
    pub trace: RagTraceRecord,
}

/// Policy provider backing [`DynamicRagStage`].
#[derive(Debug, Clone)]
enum PolicySource {
    Static(RagPolicyConfig),
    Store(RagPolicyStore),
}

/// Pre-execution Dynamic RAG pipeline stage wired into `POST /v1/prompt` and `POST /v1/adhoc`.
#[derive(Clone)]
pub struct DynamicRagStage {
    policy: PolicySource,
    retriever: Option<Arc<dyn RagRetriever>>,
}

impl fmt::Debug for DynamicRagStage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DynamicRagStage")
            .field("policy", &self.policy)
            .field("has_retriever", &self.retriever.is_some())
            .finish()
    }
}

impl Default for DynamicRagStage {
    fn default() -> Self {
        Self::with_static_policy(RagPolicyConfig::default(), None)
    }
}

impl DynamicRagStage {
    /// Construct a stage with an in-memory [`RagPolicyConfig`] and optional retriever.
    #[must_use]
    pub fn with_static_policy(
        config: RagPolicyConfig,
        retriever: Option<Arc<dyn RagRetriever>>,
    ) -> Self {
        Self {
            policy: PolicySource::Static(config),
            retriever,
        }
    }

    /// Construct a stage backed by a live persisted [`RagPolicyStore`] and optional retriever.
    #[must_use]
    pub fn with_policy_store(
        store: RagPolicyStore,
        retriever: Option<Arc<dyn RagRetriever>>,
    ) -> Self {
        Self {
            policy: PolicySource::Store(store),
            retriever,
        }
    }

    fn load_policy(&self) -> Result<RagPolicyConfig, RagPolicyError> {
        match &self.policy {
            PolicySource::Static(cfg) => Ok(cfg.clone()),
            PolicySource::Store(store) => store.load(),
        }
    }

    /// Execute the toggleable, KV-cache-safe pre-execution RAG stage.
    ///
    /// Never mutates system prompts or prepends to `user_prompt`. Retrieved context is
    /// redacted, capped at `<= 6144` bytes, bounded by `<= 1500` ms, appended strictly
    /// to the user-turn tail, and fails open cleanly when no index is available.
    #[must_use]
    pub fn execute(&self, input: &RagRouteInput<'_>, user_prompt: &str) -> RagStageResult {
        self.execute_until(input, user_prompt, &|| false)
    }

    /// `execute`, given up as soon as `interrupted` says the caller no longer waits.
    /// It is asked on the calling thread.
    #[must_use]
    pub fn execute_until(
        &self,
        input: &RagRouteInput<'_>,
        user_prompt: &str,
        interrupted: &dyn Fn() -> bool,
    ) -> RagStageResult {
        let started = Instant::now();
        let mut retrieval_receipt = RetrievalReceipt {
            project_scope: if input.project.is_some() {
                ProjectScope::Project
            } else {
                ProjectScope::Unscoped
            },
            ..Default::default()
        };
        let config = match self.load_policy() {
            Ok(cfg) => cfg,
            Err(_) => {
                // Corrupt policy store fails closed for retrieval (zero injection) while
                // failing open for prompt execution so the user turn is never blocked.
                let elapsed = elapsed_ms(started);
                return RagStageResult {
                    prompt: user_prompt.to_owned(),
                    decision: RagRouteDecision {
                        engine: RagEngineKind::None,
                        token_budget: 0,
                        max_inject_bytes: 0,
                        max_hits: 0,
                        timeout_ms: RAG_STAGE_TIMEOUT_MS,
                        metadata_only: false,
                        device_tier: DeviceTier::Desktop,
                        mode: RagUiMode::Default,
                        reason: "policy_unavailable".to_owned(),
                        custom_source_ids: Vec::new(),
                    },
                    trace: RagTraceRecord {
                        retrieval_receipt,
                        rag_reason: "policy_unavailable".to_owned(),
                        rag_engine: RagEngineKind::None.as_str().to_owned(),
                        rag_hits: 0,
                        stage_timings: RagStageTimings::default(),
                        rag_latency_ms: elapsed,
                        rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                        rag_sources: Vec::new(),
                        injected_bytes: 0,
                    },
                };
            }
        };

        let router = DynamicRagRouter::new(config);
        let (selection, active_engine_cfg) = match &self.policy {
            PolicySource::Static(_) => (None, None),
            PolicySource::Store(store) => {
                use crate::modular_choices::{ModularChoicesStore, RagEngineType};
                let choices = ModularChoicesStore::new(store.state_dir());
                match choices.load_rag_engine() {
                    Ok(cfg) => {
                        let sel = match cfg.engine {
                            RagEngineType::Off => Some(RagEngineKind::None),
                            RagEngineType::TreeIndex => Some(RagEngineKind::TreeIndex),
                            RagEngineType::Hybrid
                            | RagEngineType::HybridBgeSmall
                            | RagEngineType::BinaryCompact1Bit
                            | RagEngineType::ExternalHttp => Some(RagEngineKind::Hybrid),
                            RagEngineType::Fts5KeywordOnly => None,
                        };
                        (sel, Some(cfg))
                    }
                    Err(_) => (Some(RagEngineKind::None), None),
                }
            }
        };
        let mut decision = router.route_with_selection(input, selection);
        if crate::context_packet::private_query(&router.config().excluded_paths,input.prompt,input.touched_paths) {
            decision.engine=RagEngineKind::None;
            decision.reason="excluded_path".into();
        }

        if !decision.engine.is_active() {
            let status = if decision.reason == "rag_auto_inject_disabled" {
                RagStageStatus::Disabled
            } else {
                RagStageStatus::Skipped
            };
            return RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_reason: decision.reason.clone(),
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings: RagStageTimings::default(),
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: status.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            };
        }

        let retriever = self.retriever.clone();
        let personal_enabled = input.project.is_none()
            && router.config().pc_indexing_enabled
            && !router.config().pc_roots.is_empty()
            && !decision.metadata_only
            && !matches!(
                decision.engine,
                RagEngineKind::Federated | RagEngineKind::TreeIndex
            );
        // A selected backend belongs only to the global route. Even a forced Hybrid
        // project must not be silently redirected to a global external endpoint.
        let active_engine_cfg = active_engine_cfg.filter(|_| {
            decision.engine != RagEngineKind::Federated
                && !router.project_override(input).is_some_and(|o| o.forced_engine.is_some())
        });
        let external_engine_active = active_engine_cfg
            .as_ref()
            .is_some_and(|c| c.engine == crate::modular_choices::RagEngineType::ExternalHttp);
        let binary_engine_active = active_engine_cfg
            .as_ref()
            .is_some_and(|c| c.engine == crate::modular_choices::RagEngineType::BinaryCompact1Bit);
        if retriever.is_none() && !personal_enabled && !external_engine_active && !binary_engine_active {
            return RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_reason: decision.reason.clone(),
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings: RagStageTimings::default(),
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            };
        };

        let timeout = Duration::from_millis(decision.timeout_ms.min(RAG_STAGE_TIMEOUT_MS));
        let engine = decision.engine;
        let query = fw_core::secrets::redact_rule(input.prompt);
        let project = input.project.map(str::to_owned);
        let max_hits = decision.max_hits;
        let metadata_only = decision.metadata_only;

        let policy_dir = match &self.policy {
            PolicySource::Static(_) => None,
            PolicySource::Store(store) => Some(store.state_dir().to_owned()),
        };
        let (outcome, mut stage_timings) = run_retriever_with_timeout(timeout, interrupted, move |times| {
            let retrieval_started = Instant::now();
            if let (Some(cfg), Some(state_dir)) = (active_engine_cfg.as_ref(), policy_dir.as_deref())
                && cfg.engine == crate::modular_choices::RagEngineType::ExternalHttp
            {
                return crate::rag_admin::stage_retrieve_engine(
                    cfg,
                    state_dir,
                    None,
                    &query,
                    project.as_deref(),
                    max_hits,
                    metadata_only,
                    RagRetrievalOutcome::Unavailable,
                );
            }
            let mut existing =
                retriever
                    .as_ref()
                    .map_or(RagRetrievalOutcome::Unavailable, |retriever| {
                        let (result, measured) = retriever.retrieve_timed(
                            engine,
                            &query,
                            project.as_deref(),
                            max_hits,
                            metadata_only,
                            timeout,
                        );
                        *times = measured;
                        result
                    });
            if let (Some(cfg), Some(state_dir)) = (active_engine_cfg.as_ref(), policy_dir.as_deref())
                && matches!(
                    cfg.engine,
                    crate::modular_choices::RagEngineType::BinaryCompact1Bit
                        | crate::modular_choices::RagEngineType::HybridBgeSmall
                )
            {
                existing = crate::rag_admin::stage_retrieve_engine(
                    cfg,
                    state_dir,
                    retriever.as_ref().and_then(|r| r.index_path()),
                    &query,
                    project.as_deref(),
                    max_hits,
                    metadata_only,
                    existing,
                );
            }
            if super::cancel::cancelled() {
                return RagRetrievalOutcome::Timeout;
            }
            // Load after retrieval so a concurrent visibility edit wins.
            let revision = || crate::file_policy::revision(policy_dir.as_deref());
            let before = if personal_enabled {
                match revision() {
                    Ok(stamp) => stamp,
                    Err(_) => return RagRetrievalOutcome::Unavailable,
                }
            } else {
                None
            };
            let Ok(visibility) = crate::file_policy::load(policy_dir.as_deref()) else {
                return RagRetrievalOutcome::Unavailable;
            };
            let supplement = || {
                // A filled symbol page needs no synchronous filesystem walk.
                // Keep the configured personal search for explicit file/log requests.
                if !personal_enabled {
                    return existing;
                }
                let explicit_files = asks_for_files(&query);
                if engine == RagEngineKind::SymbolAst
                    && !explicit_files
                    && matches!(&existing, RagRetrievalOutcome::Hits(hits) if hits.len() >= max_hits)
                {
                    return existing;
                }
                // Without an index the files are the only source.
                let full_walk = explicit_files || retriever.is_none();
                let remaining = timeout.saturating_sub(retrieval_started.elapsed());
                let Some(personal) = personal_rag::search(
                    &visibility,
                    router.config(),
                    &query,
                    max_hits,
                    file_walk_budget(full_walk, remaining),
                ) else {
                    return existing;
                };
                match existing {
                    RagRetrievalOutcome::Hits(hits) if !personal.is_empty() => {
                        RagRetrievalOutcome::Hits(merge_personal_hits(
                            hits,
                            personal,
                            max_hits,
                            metadata_only,
                        ))
                    }
                    RagRetrievalOutcome::Unavailable | RagRetrievalOutcome::Timeout
                        if !personal.is_empty() =>
                    {
                        RagRetrievalOutcome::Hits(personal)
                    }
                    RagRetrievalOutcome::Unavailable => RagRetrievalOutcome::Hits(personal),
                    _ => existing,
                }
            };
            let mut outcome = supplement();
            if super::cancel::cancelled() {
                return RagRetrievalOutcome::Timeout;
            }
            if personal_enabled && !revision().is_ok_and(|now| now == before) {
                return RagRetrievalOutcome::Unavailable;
            }
            if let RagRetrievalOutcome::Hits(hits) = &mut outcome {
                let db = retriever.as_ref().and_then(|r| r.index_path());
                if times
                    .retrieval
                    .filter(hits, policy_dir.as_deref(), db, router.config(), visibility)
                    .is_none()
                {
                    return RagRetrievalOutcome::Unavailable;
                }
                dedup_hits(hits, metadata_only);
            }
            outcome
        });
        stage_timings.retrieval.project_scope = retrieval_receipt.project_scope;
        retrieval_receipt = std::mem::take(&mut stage_timings.retrieval);

        match outcome {
            RagRetrievalOutcome::Unavailable => RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_reason: decision.reason.clone(),
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings,
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Unavailable.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            },
            RagRetrievalOutcome::Timeout => RagStageResult {
                prompt: user_prompt.to_owned(),
                trace: RagTraceRecord {
                    retrieval_receipt,
                    rag_reason: decision.reason.clone(),
                    rag_engine: decision.engine.as_str().to_owned(),
                    rag_hits: 0,
                    stage_timings,
                    rag_latency_ms: elapsed_ms(started),
                    rag_status: RagStageStatus::Timeout.as_str().to_owned(),
                    rag_sources: Vec::new(),
                    injected_bytes: 0,
                },
                decision,
            },
            RagRetrievalOutcome::Hits(hits) => {
                if hits.is_empty() {
                    return RagStageResult {
                        prompt: user_prompt.to_owned(),
                        trace: RagTraceRecord {
                            retrieval_receipt,
                            rag_reason: decision.reason.clone(),
                            rag_engine: decision.engine.as_str().to_owned(),
                            rag_hits: 0,
                            stage_timings,
                            rag_latency_ms: elapsed_ms(started),
                            rag_status: RagStageStatus::Empty.as_str().to_owned(),
                            rag_sources: Vec::new(),
                            injected_bytes: 0,
                        },
                        decision,
                    };
                }

                let (formatted_body, injected, sources) = format_hits_for_tail(
                    decision.engine,
                    &hits,
                    decision.max_hits,
                    decision.metadata_only,
                    decision.max_inject_bytes,
                );
                let (attached_prompt, injected_bytes) = attach_rag_context_to_user_tail(
                    user_prompt,
                    &formatted_body,
                    decision.max_inject_bytes,
                );
                retrieval_receipt.injected_count = injected;
                let status = if injected_bytes > 0 {
                    RagStageStatus::Ok
                } else {
                    RagStageStatus::Empty
                };
                RagStageResult {
                    prompt: attached_prompt,
                    trace: RagTraceRecord {
                        retrieval_receipt,
                        rag_reason: decision.reason.clone(),
                        rag_engine: decision.engine.as_str().to_owned(),
                        rag_hits: hits.len().min(decision.max_hits),
                        stage_timings,
                        rag_latency_ms: elapsed_ms(started),
                        rag_status: status.as_str().to_owned(),
                        rag_sources: sources,
                        injected_bytes,
                    },
                    decision,
                }
            }
        }
    }
}

fn merge_personal_hits(
    mut hits: Vec<super::RagHitItem>,
    personal: Vec<super::RagHitItem>,
    max_hits: usize,
    metadata_only: bool,
) -> Vec<super::RagHitItem> {
    if personal.is_empty() || max_hits == 0 {
        dedup_hits(&mut hits, metadata_only);
        hits.truncate(max_hits);
        return hits;
    }
    // Deduplicate before applying hit limits so duplicate snippets do not waste slots.
    dedup_hits(&mut hits, metadata_only);
    // Reserve a slot for the best personal match when other sources fill the result,
    // preserving displaced distinct hits to backfill if personal only adds duplicates.
    let keep = max_hits.saturating_sub(1);
    let displaced = if hits.len() > keep {
        hits.split_off(keep)
    } else {
        Vec::new()
    };
    hits.extend(personal);
    hits.extend(displaced);
    dedup_hits(&mut hits, metadata_only);
    hits.truncate(max_hits);
    hits
}

fn run_retriever_with_timeout(
    timeout: Duration,
    interrupted: &dyn Fn() -> bool,
    retrieve: impl FnOnce(&mut RagStageTimings) -> RagRetrievalOutcome + Send + 'static,
) -> (RagRetrievalOutcome, RagStageTimings) {
    static ACTIVE: std::sync::LazyLock<Arc<std::sync::atomic::AtomicUsize>> =
        std::sync::LazyLock::new(Arc::default);
    let Ok(slot) = super::local::WorkerSlot::acquire(&ACTIVE) else {
        return (RagRetrievalOutcome::Unavailable, RagStageTimings::default());
    };
    let cancel = super::cancel::Cancel::default();
    let install = cancel.worker();
    let (tx, rx) = mpsc::channel();
    let spawn_res = thread::Builder::new()
        .name(RAG_STAGE_WORKER_THREAD_NAME.to_owned())
        .spawn(move || {
            let _slot = slot;
            install();
            if super::cancel::cancelled() {
                return;
            }
            let mut times = RagStageTimings::default();
            let _ = tx.send((retrieve(&mut times), times));
        });
    if spawn_res.is_err() {
        return (RagRetrievalOutcome::Unavailable, RagStageTimings::default());
    }
    let deadline = Instant::now() + timeout;
    let poll = Duration::from_millis(INTERRUPT_POLL_MS);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(poll)) {
            Ok(outcome) => return outcome,
            Err(mpsc::RecvTimeoutError::Timeout) if left > poll && !interrupted() => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cancel.signal();
                return (RagRetrievalOutcome::Timeout, RagStageTimings::default());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return (RagRetrievalOutcome::Unavailable, RagStageTimings::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::RagHitItem;
    use super::*;

    struct DuplicateSnippetRetriever(Vec<RagHitItem>);

    impl RagRetriever for DuplicateSnippetRetriever {
        fn retrieve(
            &self,
            _: RagEngineKind,
            _: &str,
            _: Option<&str>,
            _: usize,
            _: bool,
            _: Duration,
        ) -> RagRetrievalOutcome {
            RagRetrievalOutcome::Hits(self.0.clone())
        }
    }

    #[test]
    fn stage_deduplicates_normalized_snippets_before_applying_hit_limit() {
        let config = RagPolicyConfig {
            rag_auto_inject: true,
            ..Default::default()
        };

        let mut hits = vec![
            RagHitItem {
                source: "thread_rag".into(),
                path_or_id: "thread:dup-1".into(),
                kind: "message".into(),
                score: 0.99,
                snippet: "Verify   Session\nGuard".into(),
            },
            RagHitItem {
                source: "thread_rag".into(),
                path_or_id: "thread:dup-2".into(),
                kind: "message".into(),
                score: 0.98,
                snippet: "verify session guard".into(),
            },
            RagHitItem {
                source: "thread_rag".into(),
                path_or_id: "thread:dup-3".into(),
                kind: "message".into(),
                score: 0.97,
                snippet: "  VERIFY\tSESSION  GUARD  ".into(),
            },
        ];
        for idx in 1..super::super::MAX_RAG_HITS_PER_STAGE {
            hits.push(RagHitItem {
                source: "thread_rag".into(),
                path_or_id: format!("thread:uniq-{idx}"),
                kind: "message".into(),
                score: 0.90 - (idx as f64) * 0.01,
                snippet: format!("Distinct hit number {idx} survives limit"),
            });
        }

        let stage = DynamicRagStage::with_static_policy(
            config,
            Some(Arc::new(DuplicateSnippetRetriever(hits))),
        );
        let prompt = "What did we decide about session guard resilience in earlier threads?";
        let result = stage.execute(&RagRouteInput::for_prompt(prompt), prompt);
        assert_eq!(result.trace.rag_status, "ok");
        assert_eq!(result.trace.rag_hits, super::super::MAX_RAG_HITS_PER_STAGE);
        assert_eq!(
            result.trace.retrieval_receipt.injected_count,
            super::super::MAX_RAG_HITS_PER_STAGE
        );
        assert!(result.prompt.contains("thread:dup-1"));
        assert!(!result.prompt.contains("thread:dup-2"));
        assert!(!result.prompt.contains("thread:dup-3"));
        assert!(result.prompt.contains(&format!(
            "thread:uniq-{}",
            super::super::MAX_RAG_HITS_PER_STAGE - 1
        )));
    }

    #[test]
    fn merge_personal_hits_backfills_displaced_hit_when_personal_only_duplicates() {
        let hit = |source: &str, path: &str, snippet: &str, score: f64| RagHitItem {
            source: source.into(),
            path_or_id: path.into(),
            kind: "chunk".into(),
            score,
            snippet: snippet.into(),
        };

        let existing = vec![
            hit("thread_rag", "thread:1", "Alpha  shared  snippet", 0.99),
            hit("thread_rag", "thread:2", "Beta distinct snippet", 0.95),
            hit("thread_rag", "thread:3", "Gamma displaced distinct snippet", 0.90),
            hit("thread_rag", "thread:4", "Delta fourth snippet", 0.85),
        ];

        // 1. Personal only contains duplicates of already-retained hits -> backfill thread:3.
        let personal_dups = vec![
            hit("personal", "notes/dup-a.md", "alpha shared snippet", 0.98),
            hit("personal", "notes/dup-b.md", "  BETA DISTINCT SNIPPET ", 0.94),
        ];
        let merged = merge_personal_hits(existing.clone(), personal_dups, 3, false);
        assert_eq!(
            merged
                .iter()
                .map(|h| h.path_or_id.as_str())
                .collect::<Vec<_>>(),
            vec!["thread:1", "thread:2", "thread:3"]
        );

        // 2. Personal contains a distinct hit -> it takes the reserved 3rd slot.
        let personal_fresh = vec![
            hit("personal", "notes/dup-a.md", "alpha shared snippet", 0.98),
            hit("personal", "notes/fresh.md", "Personal unique finding", 0.92),
        ];
        let merged_fresh = merge_personal_hits(existing, personal_fresh, 3, false);
        assert_eq!(
            merged_fresh
                .iter()
                .map(|h| h.path_or_id.as_str())
                .collect::<Vec<_>>(),
            vec!["thread:1", "thread:2", "notes/fresh.md"]
        );
    }

    #[test]
    fn a_caller_that_gives_up_ends_the_wait_and_cancels_the_retriever() {
        let (cancelled, seen) = mpsc::channel();
        let polls = std::cell::Cell::new(0);
        let interrupted = || {
            polls.set(polls.get() + 1);
            polls.get() == 2
        };
        // Only a cancel ends this retriever, so a missed one fails the test.
        let (outcome, _) = run_retriever_with_timeout(Duration::from_secs(60), &interrupted, move |_| {
            while !super::super::cancel::cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            cancelled.send(()).unwrap();
            RagRetrievalOutcome::Timeout
        });
        assert!(matches!(outcome, RagRetrievalOutcome::Timeout));
        seen.recv_timeout(Duration::from_secs(5)).expect("the retriever was cancelled");
    }

    #[test]
    fn implicit_file_walk_is_capped_and_never_exceeds_half_the_remaining_time() {
        let stage = Duration::from_millis(RAG_STAGE_TIMEOUT_MS);
        assert_eq!(file_walk_budget(false, stage), Duration::from_millis(IMPLICIT_FILE_WALK_BUDGET_MS));
        assert_eq!(file_walk_budget(true, stage), stage / 2);
        let nearly_out = Duration::from_millis(IMPLICIT_FILE_WALK_BUDGET_MS);
        assert_eq!(file_walk_budget(false, nearly_out), nearly_out / 2);
        assert_eq!(file_walk_budget(false, Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn only_words_for_files_notes_or_logs_ask_for_the_longer_walk() {
        for query in ["show the crash logs", "Personal notes", "open notes.TXT",
            "recall quartzguide", "that README.md", "last meeting", "Summary of the PDF"] {
            assert!(asks_for_files(query), "{query}");
        }
        for query in ["explain the login flow", "architecture of the catalog", "profile the documentary", ""] {
            assert!(!asks_for_files(query), "{query}");
        }
    }
}
