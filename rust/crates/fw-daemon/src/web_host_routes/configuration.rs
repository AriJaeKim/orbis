/// Injectable fallback runner for cloud CLI providers (`claude`, `codex`, `gemini`)
/// when `HarnessService` has no API-key target configured for that provider.
pub trait CliPromptRunner: Send + Sync {
    fn run_prompt(
        &self,
        request: &ResolvedPromptRequest,
    ) -> Result<PromptExecutionOutput, PromptError>;

    fn vision_provider_available(&self, provider: &str) -> bool {
        is_vision_provider(provider)
    }

    /// Run a cloud CLI prompt while optionally streaming parsed [`PromptTraceEvent`]
    /// entries into `trace_store` as stdout lines arrive.
    fn run_prompt_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        let _ = trace_store;
        self.run_prompt(request)
    }

    fn run_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace: Option<&PromptTraceStore>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        handoff();
        self.run_prompt_with_trace(request, trace)
    }
}

#[derive(Debug, Clone)]
struct CachedWebUiIndex {
    demo_mode: bool,
    path: PathBuf,
    mtime: SystemTime,
    len: u64,
    /// Size of the stitched page before compaction, for the size limit.
    uncompacted_len: usize,
    raw_bytes: Arc<[u8]>,
    gzip: OnceLock<Option<(Vec<u8>, String)>>,
    zstd: OnceLock<Option<(Vec<u8>, String)>>,
    etag: String,
    asset_stamps: Vec<web_ui::AssetStamp>,
}

#[derive(Debug, Default)]
struct WebUiIndexCacheState {
    entry: Option<Arc<CachedWebUiIndex>>,
    manifest: Option<Arc<web_ui::CachedManifest>>,
    hits: u64,
    misses: u64,
}

/// Configuration and injectable backends for the Stage-1 web host routes.
#[derive(Clone)]
pub struct WebHostConfig {
    pub(crate) journal: Option<Arc<durable_turn::Journal>>,
    pub(crate) accept_prompt: Option<Arc<dyn Fn(Response) + Send + Sync>>,
    pub(crate) demo_mode: bool,
    /// Explicitly enabled with no configured or discovered disk bundle.
    pub(crate) bundled_web_ui: bool,
    pub web_ui_index_path: Option<PathBuf>,
    pub ui_dir: Option<PathBuf>,
    pub max_web_ui_bytes: usize,
    pub max_web_ui_asset_bytes: usize,
    pub apk_download_path: Option<PathBuf>,
    pub apk_download_filename: String,
    pub max_apk_bytes: usize,
    pub uploads_dir: Option<PathBuf>,
    pub prompt_executor: Option<Arc<dyn PromptExecutor>>,
    pub thread_output_reader: Option<Arc<dyn ThreadOutputReader>>,
    pub prompt_history_path: Option<PathBuf>,
    pub(crate) core_dir: Option<PathBuf>,
    /// Set only on a request authenticated with the private bearer.
    pub(crate) harness_dir: Option<PathBuf>,
    pub prompt_trace_store: Arc<PromptTraceStore>,
    pub prompt_steer_queue: Arc<PromptSteerQueue>,
    active_thread_prompts: Arc<Mutex<BTreeMap<String, ThreadPromptState>>>,
    active_prompt_count: Arc<std::sync::atomic::AtomicUsize>,
    pub(crate) authenticated_user: bool,
    pub(crate) interactive_browser: bool,
    scheduled_turn: bool,
    pub(crate) schedule_orchestrator: bool,
    /// Set by every `scheduled_turn` caller that may use tools. A scheduled turn
    /// without it, such as a read-only schedule, runs in Plan mode.
    pub(crate) schedule_unattended: bool,
    /// Set for a turn that reads X posts, whose text anybody can write.
    account_watch: bool,
    pub(crate) schedule_target_limit: Option<PermissionMode>,
    pub(crate) schedule_auto: bool,
    pub(crate) schedule_pinned_quota_fallback: bool,
    /// The schedule's compute context. Thread admission applies it again to a pin.
    pub(crate) schedule_context: fw_core::policy_eval::compute::ComputeContext,
    pub(crate) scheduled_compute: Option<Arc<crate::http::schedule_dispatch::ScheduledConsole>>,
    held_prompts: Option<Arc<Mutex<BTreeMap<String, HeldPrompt>>>>,
    pub(crate) outages: Option<Arc<crate::provider_outage::ProviderOutages>>,
    prompt_threads: Option<Arc<Mutex<ThreadStore>>>,
    prompt_wake_inbox: Arc<WakeInbox>,
    pub dynamic_rag: Option<Arc<DynamicRagStage>>,
    pub(crate) frozen_context: Option<Arc<crate::frozen_context::Store>>,
    pub(crate) t3_quota: crate::t3_quota::T3QuotaConfig,
    pub(crate) task_routing_toggles: Option<ToggleStore>,
    pub(crate) cache_monitor: Arc<crate::cache_advice::Monitor>,
    pub(crate) local_llm: Arc<crate::local_llm::LocalLlm>,
    index_cache: Arc<Mutex<WebUiIndexCacheState>>,
    /// Managed policy file with the `limits.max_runtime_mode` ceiling. Tests inject their own.
    pub(crate) managed_policy_path: PathBuf,
}

impl WebHostConfig {
    #[cfg(test)]
    pub(crate) fn hold_schedule_test_prompt<'a>(&'a self, id: &str) -> impl Drop + 'a {
        self.begin_thread_prompt(id).unwrap()
    }

    #[cfg(test)]
    pub(crate) fn index_cache_stats(&self) -> (u64, u64) {
        let guard = self
            .index_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (guard.hits, guard.misses)
    }
}
impl crate::uploads::UploadConfig for WebHostConfig {
    fn uploads_dir(&self) -> Option<&Path> {
        self.uploads_dir.as_deref()
    }
}

struct PendingWakeConsumption {
    journal: Option<Arc<durable_turn::Journal>>,
    inbox: Arc<WakeInbox>,
    thread_id: Option<String>,
    applied_wakes: std::collections::HashSet<u64>,
}

impl PendingWakeConsumption {
    fn consume(self) {
        if let (Some(journal), Some(tid)) = (self.journal.as_deref(), self.thread_id.as_deref()) {
            let events = self.inbox.events_for(tid);
            let children = durable_turn::completed_children(
                events
                    .iter()
                    .filter(|e| self.applied_wakes.contains(&e.sequence)),
            );
            let _ = journal.consume_children(tid, &children);
        }
        self.inbox.mark_applied_to_prompt(&self.applied_wakes);
    }
}

impl crate::managed::ManagedPath for WebHostConfig {
    fn policy_path(&self) -> &std::path::Path {
        &self.managed_policy_path
    }
}
