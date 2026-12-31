impl SessionService {
    pub fn new(store: ThreadStore, runner: Arc<dyn AgentRunner>) -> Self {
        Self::with_optional_runner(store, Some(runner))
    }

    /// Create a [`SessionService`] without a configured [`AgentRunner`].
    ///
    /// Thread endpoints stay operational while delegate creation fails closed with
    /// [`ServiceError::RunnerUnconfigured`] without persisting phantom runs.
    pub fn without_runner(store: ThreadStore) -> Self {
        Self::with_optional_runner(store, None)
    }

    /// Create a [`SessionService`] with an optional [`AgentRunner`].
    pub fn with_optional_runner(store: ThreadStore, runner: Option<Arc<dyn AgentRunner>>) -> Self {
        Self::for_daemon(store, runner, false, None)
    }

    /// `delivered` runs for every completion that reaches the wake inbox, including
    /// the completions recovered here, before this returns.
    pub(crate) fn for_daemon(
        store: ThreadStore,
        runner: Option<Arc<dyn AgentRunner>>,
        shared_state: bool,
        delivered: Option<DeliveryHook>,
    ) -> Self {
        let inbox = WakeInbox::open_for_role(store.state_dir(), shared_state).unwrap_or_else(|e| {
            eprintln!("completion outbox unavailable: {e}");
            WakeInbox::unavailable()
        });
        let (retry, requests) = delivery::RetryWorker::new();
        let mut service = Self {
            delegate_registry: crate::provider_ingest::CustomProviderStore::new(store.state_dir()),
            project_memory: crate::project_memory::Store::new(store.state_dir()),
            store: Arc::new(Mutex::new(store)),
            project_rules: None,
            loopback_executor: None,
            outages: None,
            prefix_gate: Default::default(),
            delegate_logs_enabled: false,
            verify_endpoint_enabled: false,
            runner,
            write_placement: Mutex::new(()),
            pending_writes: Arc::new(()),
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
            retries: Arc::default(),
            wakeups: Arc::new(Mutex::new(Vec::new())),
            subscribers: Arc::new(Mutex::new(Vec::new())),
            cancel_reasons: Arc::new(Mutex::new(HashMap::new())),
            cancel_scan: Mutex::default(),
            checkpoints: Arc::default(),
            relaunch_context: Mutex::default(),
            loopback_cancels: Arc::default(),
            inbox: Arc::new(inbox),
            delivered,
            retry,
            worktrees: None,
            pr_watcher: Default::default(),
            pr_watch_config: None,
            pr_watch_enabled: Default::default(),
            policy_host_home: None,
            admission: Default::default(),
        };
        let sink = service.coordinated_sink();
        service.retry.start(requests, sink);
        if let Err(e) = service.recover_completions() {
            eprintln!("completion recovery failed: {e}");
        }
        service
    }

    /// Shared wake inbox receiving delegate completions and PR watch transitions.
    pub fn wake_inbox(&self) -> Arc<WakeInbox> {
        Arc::clone(&self.inbox)
    }

    /// Configure the worktree manager used for `isolation: "worktree"` delegates.
    pub fn set_worktree_provisioner(&mut self, worktrees: Option<Arc<dyn DelegateWorktrees>>) {
        self.worktrees = worktrees;
    }

    /// Attach the PR/CI watcher served under `/v1/prs`.
    pub fn set_pr_watcher(&mut self, watcher: Option<Arc<crate::pr_watch::PrWatcher>>) {
        *self.pr_watch_enabled.get_mut() = watcher.is_some();
        self.pr_watcher = watcher.map(Into::into).unwrap_or_default();
    }

    /// The configured PR/CI watcher, when enabled.
    pub fn pr_watcher(&self) -> Option<&Arc<crate::pr_watch::PrWatcher>> {
        if self.pr_watch_enabled.load(Ordering::Acquire) {
            self.pr_watcher.get()
        } else {
            None
        }
    }

    /// Keep a single watcher across off/on transitions, including any in-flight poll.
    pub(crate) fn prepare_pr_watcher(&self) -> std::io::Result<()> {
        if self.pr_watcher.get().is_none() {
            let dir = self
                .store
                .lock()
                .map_err(|_| std::io::Error::other("thread lock"))?
                .state_dir()
                .to_owned();
            let watcher = crate::pr_watch::PrWatcher::new(
                Arc::new(crate::pr_watch::GhCli::default()),
                self.wake_inbox(),
                Some(&dir),
            )?;
            let _ = self.pr_watcher.set(Arc::new(watcher));
        }
        Ok(())
    }

    pub(crate) fn delegate_log_page(
        &self,
        id: &str,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<DelegateLogPage, ServiceError> {
        self.get_delegate(id)?;
        let page = self
            .runner
            .as_ref()
            .map(|runner| runner.log_page(id, cursor, max_bytes))
            .transpose()
            .map_err(|code| ServiceError::InvalidInput(code.into()))?;
        Ok(page.flatten().unwrap_or(DelegateLogPage {
            logs: None,
            next_cursor: None,
            gap: false,
            gap_reason: None,
        }))
    }

    /// Register a wakeup listener that receives every delegate [`CompletionEvent`]
    /// and best-effort live [`OutputChunk`]s via a dedicated bounded non-blocking queue.
    pub fn subscribe(&self, sink: Arc<dyn CompletionSink>) {
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push(SubscriberSlot::new(sink));
        }
    }

    /// Total live [`OutputChunk`]s dropped across all subscribers due to
    /// backpressure (slow or blocking consumers) or worker unavailability.
    pub fn dropped_output_chunks(&self) -> u64 {
        self.subscribers
            .lock()
            .map(|subs| {
                subs.iter()
                    .map(|s| s.dropped_output_chunks.load(Ordering::Relaxed))
                    .sum()
            })
            .unwrap_or(0)
    }

    /// Return all recorded parent-thread wakeup completion events in emission order.
    pub fn wakeup_events(&self) -> Vec<CompletionEvent> {
        self.wakeups.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Return recorded wakeup completion events targeting one parent thread.
    pub fn wakeups_for_thread(&self, parent_thread_id: &str) -> Vec<CompletionEvent> {
        self.wakeup_events()
            .into_iter()
            .filter(|e| e.parent_thread_id == parent_thread_id)
            .collect()
    }

    pub(super) fn coordinated_sink(&self) -> Arc<CoordinatedSink> {
        self.launch_sink(false)
    }

    /// `owns_refill` is true only for a launch that this daemon's own backlog claimed.
    pub(super) fn launch_sink(&self, owns_refill: bool) -> Arc<CoordinatedSink> {
        Arc::new(CoordinatedSink {
            owns_refill,
            managed_policy_path: self.managed_policy_path.clone(),
            store: self.store.clone(),
            retries: self.retries.clone(),
            wakeups: self.wakeups.clone(),
            subscribers: self.subscribers.clone(),
            cancel_reasons: self.cancel_reasons.clone(),
            inbox: self.inbox.clone(),
            retry: self.retry.sender(),
            delivered: self.delivered.clone(),
            checkpoints: self.checkpoints.clone(),
        })
    }

    pub fn list_threads(&self) -> Result<Vec<ThreadRecord>, ServiceError> {
        self.list_thread_page(None, None, None)
    }

    pub(crate) fn read_store(&self) -> Result<ThreadStore, ServiceError> {
        self.store
            .lock()
            .map(|store| store.clone())
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))
    }

    pub(crate) fn list_thread_page(
        &self,
        project: Option<&str>,
        archived: Option<bool>,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, ServiceError> {
        Ok(self.read_store()?.list_page(project, archived, limit)?)
    }

    pub fn list_threads_by_project(
        &self,
        project_id: &str,
        limit: Option<usize>,
    ) -> Result<Vec<ThreadRecord>, ServiceError> {
        Ok(self.read_store()?.list_by_project(project_id, limit)?)
    }

    /// Create a thread. Credentials in the title (often derived from the first
    /// prompt) are redacted before it is stored.
    pub fn create_thread(
        &self,
        input: NewThread,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let input = redact_title(input);
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.create_thread(input, now)?)
    }

    /// Create a thread and, when `initial_message` is non-empty, write it as
    /// the first user message in the same atomic creation, so a thread created
    /// for a first prompt never exists without that prompt. Credentials in the
    /// message are redacted before it is stored.
    pub fn create_thread_with_initial_message(
        &self,
        input: NewThread,
        initial_message: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        self.create_chat(input, initial_message, false, None, now)
    }

    pub(crate) fn create_chat(
        &self,
        input: NewThread,
        initial_message: Option<&str>,
        pending_title: bool,
        effort: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        super::create_chat(&store, input, initial_message, pending_title, effort, now)
    }

    pub fn get_thread(&self, id: &str) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_thread(id)?)
    }

    pub fn get_thread_tail_page(
        &self,
        id: &str,
        max_bytes: usize,
        before_id: Option<&str>,
    ) -> Result<crate::threads::ThreadTailPage, ServiceError> {
        self.thread_history(id, max_bytes, usize::MAX, before_id)
    }

    pub(crate) fn thread_history(
        &self,
        id: &str,
        max_bytes: usize,
        max_rows: usize,
        before_id: Option<&str>,
    ) -> Result<crate::threads::ThreadTailPage, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_thread_tail_limited(id, max_bytes, max_rows, before_id)?)
    }

    pub(crate) fn thread_store(&self) -> Arc<Mutex<ThreadStore>> {
        Arc::clone(&self.store)
    }

    pub fn patch_thread(&self, id: &str, patch: ThreadPatch) -> Result<ThreadRecord, ServiceError> {
        if let Some(raw) = patch.permission_ceiling.as_deref() {
            let mode = PermissionMode::parse(raw)
                .map_err(|_| ServiceError::InvalidInput("invalid_permission_ceiling".into()))?;
            let policy = read_managed_policy_file(&self.managed_policy_path)
                .map_err(|_| ServiceError::Unavailable(crate::managed::UNAVAILABLE))?;
            if let Some(max_mode) = policy.and_then(|p| p.limits.max_runtime_mode)
                && mode.dispatch_modes().runtime_mode.is_above(Some(max_mode))
            {
                return Err(ServiceError::RuntimeModeCeiling);
            }
        }
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.patch_thread(id, patch)?)
    }

    pub fn delete_thread(&self, id: &str) -> Result<(), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.delete_thread(id)?)
    }

    pub fn append_message(
        &self,
        thread_id: &str,
        input: NewMessage,
        now: DateTime<Utc>,
    ) -> Result<(ThreadMessage, ThreadRecord), ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.append_message(thread_id, input, now)?)
    }

    pub fn context_policy(&self) -> Result<ContextPolicy, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.context_policy()?)
    }

    pub fn with_policy_host_home(mut self, host_home: PathBuf) -> Self {
        self.policy_host_home = Some(host_home);
        self
    }

    pub(crate) fn policy_write_home(&self) -> (Option<PathBuf>, bool) {
        match &self.policy_host_home {
            Some(home) => (Some(home.clone()), true),
            None => crate::context_policy::resolve_policy_write_host_home(),
        }
    }

    pub fn set_context_policy(&self, policy: ContextPolicy) -> Result<ContextPolicy, ServiceError> {
        let (host_home, explicit_home) = self.policy_write_home();
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.set_context_policy_checked(policy, host_home.as_deref(), explicit_home)?)
    }

    pub fn clear_with_handoff(
        &self,
        id: &str,
        expected_last_message_id: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<ThreadRecord, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.clear_with_handoff(id, expected_last_message_id, summary, now)?)
    }

    pub fn get_delegate(&self, id: &str) -> Result<DelegateRun, ServiceError> {
        let store = self
            .store
            .lock()
            .map_err(|_| ServiceError::Internal("store lock poisoned".into()))?;
        Ok(store.get_delegate(id)?)
    }

    pub(crate) fn refill_occupancy(&self, persisted: usize, own_permit: bool) -> Option<usize> {
        self.runner
            .as_ref()?
            .refill_occupancy(persisted, own_permit)
    }

    pub(crate) fn require_runner(&self) -> Result<&Arc<dyn AgentRunner>, ServiceError> {
        self.runner.as_ref().ok_or(ServiceError::RunnerUnconfigured)
    }

    pub(crate) fn active_write_count(&self) -> Option<usize> {
        // Read pending first. Promotion may briefly count twice, never zero.
        let pending = Arc::strong_count(&self.pending_writes) - 1;
        pending.checked_add(self.runner.as_ref()?.active_write_count()?)
    }

    pub(crate) fn active_delegate_count(&self) -> Option<usize> {
        self.runner.as_ref()?.active_delegate_count()
    }

    /// Running delegates for the restart census; `None` when the runner cannot tell.
    pub(crate) fn drain_delegate_count(&self) -> Option<usize> {
        // A run that waits for its launch, a provider or an HTTP reply has no child to count.
        let waiting = self
            .loopback_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len();
        let Some(runner) = &self.runner else {
            return Some(waiting);
        };
        // A checkpoint handover has no live child between the two runs.
        let handover = usize::from(self.checkpoints.has_active_handover());
        Some(runner.active_delegate_count()?.max(handover).max(waiting))
    }

    pub(crate) fn set_relaunch_context(
        &self,
        providers: serde_json::Value,
        live: Option<crate::live_routes::LiveServices>,
        telemetry: Option<Arc<crate::resource_telemetry::ResourceTelemetry>>,
    ) {
        if let Ok(mut ctx) = self.relaunch_context.lock() {
            *ctx = RelaunchContext {
                providers,
                live,
                telemetry,
            };
        }
    }

    pub(crate) fn has_live_or_unknown_delegates(&self) -> bool {
        self.checkpoints.has_active_handover()
            || self
                .runner
                .as_ref()
                .is_some_and(|r| r.active_delegate_count().is_none_or(|n| n > 0))
    }

    pub fn list_delegates(&self, limit: usize) -> Result<Vec<DelegateRun>, ServiceError> {
        let runs = self.read_store()?.latest_delegates(limit)?;
        Ok(Self::redact_delegates(runs))
    }

    pub(crate) fn list_peer_delegates(
        &self,
        limit: usize,
        owner: &str,
    ) -> Result<Vec<DelegateRun>, ServiceError> {
        let runs = self.read_store()?.latest_peer_delegates(limit, owner)?;
        Ok(Self::redact_delegates(runs))
    }

    fn redact_delegates(mut runs: Vec<DelegateRun>) -> Vec<DelegateRun> {
        for run in &mut runs {
            run.summary = run.summary.as_deref().map(crate::harness_api::redact_text);
        }
        runs
    }
}

#[cfg(test)]
impl SessionService {
    pub(crate) fn test_launch_sink(&self) -> Arc<dyn CompletionSink> {
        self.coordinated_sink()
    }

    pub(crate) fn mark_cancelling(&self, id: &str) {
        self.cancel_reasons
            .lock()
            .unwrap()
            .insert(id.into(), "stop".into());
    }
}
