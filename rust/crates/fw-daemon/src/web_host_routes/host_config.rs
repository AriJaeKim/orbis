//! Web host configuration, prompt lifecycle, and recovery.

use super::*;

impl Default for WebHostConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for WebHostConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebHostConfig")
            .field("web_ui_index_path", &self.web_ui_index_path)
            .field("ui_dir", &self.ui_dir)
            .field("max_web_ui_bytes", &self.max_web_ui_bytes)
            .field("max_web_ui_asset_bytes", &self.max_web_ui_asset_bytes)
            .field("apk_download_path", &self.apk_download_path)
            .field("apk_download_filename", &self.apk_download_filename)
            .field("max_apk_bytes", &self.max_apk_bytes)
            .field("uploads_dir", &self.uploads_dir)
            .field("has_prompt_executor", &self.prompt_executor.is_some())
            .field(
                "has_thread_output_reader",
                &self.thread_output_reader.is_some(),
            )
            .field("prompt_history_path", &self.prompt_history_path)
            .field("has_dynamic_rag", &self.dynamic_rag.is_some())
            .finish()
    }
}

impl WebHostConfig {
    #[cfg(test)]
    pub(super) fn begin_thread_prompt(&self, id: &str) -> Option<ActiveThreadPrompt<'_>> {
        self.begin_thread_prompt_with_lock(id, None)
    }

    pub(super) fn begin_thread_prompt_with_lock(
        &self,
        id: &str,
        prelocked: Option<crate::storage::FileLock>,
    ) -> Option<ActiveThreadPrompt<'_>> {
        use std::collections::btree_map::Entry;

        let mut active = self
            .active_thread_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active.contains_key(id) {
            return None;
        }
        // Always lock prompt map -> store, including recovery with a prelocked file.
        // Keep the store through publication so refill's count + Starting write
        // cannot interleave with prompt admission.
        let store = self.prompt_threads.as_ref().map(|s| s.lock()).transpose().ok()?;
        let file_lock = if let Some(lock) = prelocked {
            Some(lock)
        } else if let Some(store) = &store {
            match store.try_lock_thread_prompt(id) {
                Ok(Some(lock)) => Some(lock),
                Ok(None) => return None,
                Err(error) => {
                    eprintln!("warning: thread prompt lock failed for {id}: {error}");
                    return None;
                }
            }
        } else {
            None
        };
        let Entry::Vacant(entry) = active.entry(id.to_owned()) else {
            return None;
        };
        let signal = Arc::new(AtomicU8::new(PROMPT_RUNNING));
        self.active_prompt_count.fetch_add(1, Ordering::Release);
        entry.insert(ThreadPromptState {
            client_request_id: None,
            prompt_id: None,
            signal: Arc::clone(&signal),
            recorded: false,
        });
        let previous = PROMPT_INTERRUPT.replace(Some(Arc::clone(&signal)));
        Some(ActiveThreadPrompt {
            config: self,
            id: id.to_owned(),
            signal,
            previous,
            _file_lock: file_lock,
        })
    }

    pub(crate) fn with_usage_limit_recovery(mut self) -> Self {
        self.held_prompts = Some(Arc::default());
        self
    }

    /// Returns `true` when `thread_id` currently has a queued or in-flight usage-limit
    /// recovery prompt waiting to resume.
    pub(crate) fn has_held_prompt(&self, thread_id: &str) -> bool {
        self.held_prompts.as_ref().is_some_and(|held| {
            held.lock()
                .map(|map| map.contains_key(thread_id))
                .unwrap_or(true)
        })
    }

    /// Acquire a thread's `.prompt.lock` only when no interactive usage-limit recovery
    /// prompt is queued or in-flight for `thread_id`, holding the same `held_prompts` ->
    /// `ThreadStore` lock order as [`Self::take_due_prompt`].
    pub(crate) fn try_lock_thread_prompt_for_drain(
        &self,
        store: &Mutex<ThreadStore>,
        thread_id: &str,
    ) -> Result<Option<crate::storage::FileLock>, ()> {
        let held_guard = match &self.held_prompts {
            Some(held) => Some(held.lock().map_err(|_| ())?),
            None => None,
        };
        if held_guard
            .as_ref()
            .is_some_and(|map| map.contains_key(thread_id))
        {
            return Ok(None);
        }
        let store_guard = store.lock().map_err(|_| ())?;
        store_guard.try_lock_thread_prompt(thread_id).map_err(|_| ())
    }

    pub(crate) fn take_due_prompt(
        &self,
        store: &Mutex<ThreadStore>,
        status: &Value,
        now: DateTime<Utc>,
    ) -> Option<(HeldPrompt, crate::storage::FileLock)> {
        use crate::usage_limit_recovery::{LimitRecoveryCommand, limit_recovery_command};

        let mut held = self.held_prompts.as_ref()?.lock().ok()?;
        let mut picked = None;
        for (id, prompt) in held.iter() {
            if prompt.in_flight_gen.is_some()
                || self.is_thread_prompt_active(id)
                || !matches!(
                    limit_recovery_command(&prompt.candidate, true, now.timestamp_millis(), false),
                    Some(LimitRecoveryCommand::Resume { .. })
                )
                || crate::dispatch_eval::exhausted_reset_ms(status, &prompt.provider, now).is_some()
            {
                continue;
            }
            let Ok(store) = store.lock() else {
                continue;
            };
            if !store.allows_limit_recovery(id, now.timestamp_millis())
                || store.has_active_thread_restore_lock(id).unwrap_or(true)
            {
                continue;
            }
            if let Ok(Some(lock)) = store.try_lock_thread_prompt(id) {
                picked = Some((id.clone(), lock));
                break;
            }
        }
        let (id, lock) = picked?;
        let prompt = held.get_mut(&id)?;
        let generation = held_prompt::next_held_gen();
        prompt.in_flight_gen = Some(generation);
        let prompt = prompt.clone();
        drop(held);
        self.claim_due_prompt(&prompt, now.timestamp_millis()).then_some((prompt, lock))
    }

    /// Queue a prompt for recovery. Fails when no more prompts can wait.
    pub(crate) fn restore_held_prompt(&self, mut prompt: HeldPrompt) -> Result<(), &'static str> {
        let generation = prompt.in_flight_gen.take();
        let saved = prompt.clone();
        if let Some(held) = &self.held_prompts
            && let Ok(mut held) = held.lock()
        {
            let len = held.len();
            match held.entry(prompt.candidate.id.clone()) {
                std::collections::btree_map::Entry::Occupied(mut entry) => {
                    let current = entry.get().in_flight_gen;
                    if current.is_none() || (generation.is_some() && current != generation) {
                        return Ok(());
                    }
                    entry.insert(prompt);
                }
                std::collections::btree_map::Entry::Vacant(entry) if len < MAX_HELD_PROMPTS => {
                    entry.insert(prompt);
                }
                std::collections::btree_map::Entry::Vacant(_) => {
                    return Err(held_prompt::HELD_PROMPT_CAPACITY);
                }
            }
            drop(held);
            self.save_held_prompt(&saved);
        }
        Ok(())
    }

    pub(crate) fn release_in_flight_held_prompt(&self, id: &str, generation: u64) {
        if let Some(held) = &self.held_prompts
            && let Ok(mut held) = held.lock()
            && held
                .get(id)
                .is_some_and(|prompt| prompt.in_flight_gen == Some(generation))
        {
            held.remove(id);
        }
    }

    pub(super) fn begin_unthreaded_prompt(&self) -> Option<UnthreadedPrompt<'_>> {
        // Serialize publication with the refill check and Starting write.
        let _store = self.prompt_threads.as_ref().map(|s| s.lock()).transpose().ok()?;
        self.active_prompt_count.fetch_add(1, Ordering::Release);
        Some(UnthreadedPrompt(self))
    }

    /// One web host must own prompt admission for the local refill pool.
    /// ThreadStore has per-thread exclusion locks, not a live prompt registry.
    /// Recorded turns can outlive a crash and omit unlogged requests. Prompts
    /// served by another daemon therefore cannot share this pool's quota.
    pub(crate) fn active_prompt_count(&self) -> Option<usize> {
        // Called with ThreadStore held. Never take the prompt map lock here.
        let count = self.active_prompt_count.load(Ordering::Acquire);
        (!self.active_thread_prompts.is_poisoned()).then_some(count)
    }

    pub(crate) fn signal_mailbox(&self, id: &str, now: DateTime<Utc>) {
        let Ok(active) = self.active_thread_prompts.lock() else { return };
        if active.get(id).is_some_and(|turn| turn.prompt_id.is_some()) {
            let _ = self.prompt_steer_queue.enqueue(id, "An urgent mailbox message is waiting. Check your inbox.", now);
        }
    }

    pub(crate) fn is_thread_prompt_active(&self, id: &str) -> bool {
        self.active_thread_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains_key(id)
    }

    pub(super) fn finish_recorded_prompt(
        &self,
        id: &str,
        status: crate::restart_continuation::RunStatus,
    ) -> Result<(), StoreError> {
        if let Some(store) = &self.prompt_threads {
            store
                .lock()
                .map_err(|_| io::Error::other("thread store lock poisoned"))?
                .finish_recorded_run(id, status, Utc::now())?;
        }
        Ok(())
    }

    pub(crate) fn interrupt_thread_prompt(&self, id: &str, expected_prompt_id: Option<&str>) -> Response {
        let mut active = self
            .active_thread_prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(state) = active.get_mut(id) else {
            return error(409, "no_active_thread_prompt");
        };
        // Check the accepted identity while holding the same lock that protects
        // cancellation. A replacement turn cannot slip between lookup and signal.
        if expected_prompt_id.is_some_and(|expected| state.prompt_id.as_deref() != Some(expected)) {
            return error(409, "interrupt_turn_mismatch");
        }
        if state.signal.load(Ordering::Acquire) == PROMPT_FINISHING {
            return error(409, "no_active_thread_prompt");
        }
        if state.recorded {
            if self
                .finish_recorded_prompt(id, crate::restart_continuation::RunStatus::Cancelled)
                .is_err()
            {
                return error(500, "thread_interrupt_save_failed");
            }
            state.recorded = false;
        }
        if state.signal.compare_exchange(
            PROMPT_RUNNING,
            PROMPT_INTERRUPTED,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) == Err(PROMPT_FINISHING)
        {
            return error(409, "no_active_thread_prompt");
        }
        json_response(202, &json!({"thread_id":id,"interrupt_requested":true}))
    }

    // A scheduled turn already has a durable occurrence claim. It must not arm
    // or clear interactive quota recovery holds (enforced via `scheduled_turn`),
    // while keeping `held_prompts` readable so background drains defer to holds.
    pub(crate) fn for_schedule(mut self) -> Self {
        self.scheduled_turn = true;
        self
    }

    /// An account-watch turn is a scheduled turn with no read-only option of its own.
    /// It reads posts written by strangers, so it gets full access only when somebody
    /// chose full access on the watch thread.
    pub(crate) fn for_account_watch(self) -> Self {
        Self { schedule_unattended: true, account_watch: true, ..self.for_schedule() }
    }

    pub(crate) fn prompt_state_dir(&self) -> Result<Option<std::path::PathBuf>, ()> {
        self.prompt_threads.as_ref().map(|threads| {
            threads.lock().map(|store| store.state_dir().to_owned()).map_err(|_| ())
        }).transpose()
    }

    pub(crate) fn with_prompt_threads(mut self, store: Arc<Mutex<ThreadStore>>) -> Self {
        self.prompt_threads = Some(store);
        self
    }

    pub(crate) fn with_prompt_wake_inbox(mut self, inbox: Arc<WakeInbox>) -> Self {
        self.prompt_wake_inbox = inbox;
        self
    }

    #[must_use]
    pub fn new() -> Self {
        Self {
            demo_mode: false,
            bundled_web_ui: false,
            web_ui_index_path: None,
            ui_dir: None,
            max_web_ui_bytes: DEFAULT_MAX_WEB_UI_BYTES,
            max_web_ui_asset_bytes: DEFAULT_MAX_WEB_UI_ASSET_BYTES,
            apk_download_path: None,
            apk_download_filename: DEFAULT_APK_DOWNLOAD_FILENAME.to_owned(),
            max_apk_bytes: DEFAULT_MAX_APK_BYTES,
            uploads_dir: None,
            prompt_executor: None,
            thread_output_reader: None,
            prompt_history_path: None,
            core_dir: None,
            harness_dir: None,
            journal: None,
            accept_prompt: None,
            prompt_trace_store: Arc::new(PromptTraceStore::new()),
            prompt_steer_queue: Arc::new(PromptSteerQueue::new()),
            active_thread_prompts: Arc::default(),
            active_prompt_count: Arc::default(),
            authenticated_user: false,
            interactive_browser: false,
            scheduled_turn: false,
            schedule_orchestrator: false,
            schedule_unattended: false,
            account_watch: false,
            schedule_target_limit: None,
            schedule_auto: false,
            schedule_pinned_quota_fallback: false,
            schedule_context: Default::default(),
            scheduled_compute: None,
            held_prompts: None,
            outages: None,
            prompt_threads: None,
            prompt_wake_inbox: Arc::new(WakeInbox::new()),
            dynamic_rag: None,
            frozen_context: None,
            t3_quota: Default::default(),
            task_routing_toggles: None,
            cache_monitor: Arc::default(),
            local_llm: Arc::default(),
            index_cache: Arc::new(Mutex::new(WebUiIndexCacheState::default())),
            managed_policy_path: managed_policy_path(PolicyPlatform::current()),
        }
    }

    /// Read the managed policy ceiling from `path` instead of the platform default.
    #[must_use]
    pub fn with_managed_policy_path(mut self, path: PathBuf) -> Self {
        self.managed_policy_path = path;
        self
    }

    #[must_use]
    pub fn with_prompt_trace_store(mut self, store: Arc<PromptTraceStore>) -> Self {
        self.prompt_trace_store = store;
        self
    }

    #[must_use]
    pub fn with_prompt_steer_queue(mut self, queue: Arc<PromptSteerQueue>) -> Self {
        self.prompt_steer_queue = queue;
        self
    }

    #[must_use]
    pub fn with_dynamic_rag(mut self, stage: Arc<DynamicRagStage>) -> Self {
        self.dynamic_rag = Some(stage);
        self
    }

    /// The daemon's state directory, which also holds the login.
    #[must_use]
    pub fn with_core_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.core_dir = Some(dir.into());
        self
    }

    #[must_use]
    pub fn with_web_ui_index_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.web_ui_index_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_ui_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.ui_dir = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_max_web_ui_bytes(mut self, max_bytes: usize) -> Self {
        self.max_web_ui_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_max_web_ui_asset_bytes(mut self, max_bytes: usize) -> Self {
        self.max_web_ui_asset_bytes = max_bytes;
        self
    }

    /// Only a configured disk bundle, explicitly enabled embedded UI or demo
    /// host serves browser content. A default disabled config stays inert.
    #[must_use]
    pub fn has_web_ui(&self) -> bool {
        self.bundled_web_ui || self.demo_mode || self.ui_dir.is_some() || self.web_ui_index_path.is_some()
    }

    /// Returns the effective `index.html` path (`<ui_dir>/index.html` when present,
    /// otherwise the legacy single-file `web_ui_index_path`).
    #[must_use]
    pub fn effective_web_ui_index_path(&self) -> Option<PathBuf> {
        if let Some(ref dir) = self.ui_dir {
            let bundled = dir.join(WEB_UI_INDEX_FILENAME);
            if !matches!(regular_exists_no_follow(&bundled), Ok(false))
                || self.web_ui_index_path.is_none()
            {
                return Some(bundled);
            }
        }
        self.web_ui_index_path.clone()
    }

    #[must_use]
    pub fn with_apk_download_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.apk_download_path = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_apk_download_filename(mut self, filename: impl Into<String>) -> Self {
        self.apk_download_filename = sanitize_apk_filename(&filename.into());
        self
    }

    #[must_use]
    pub fn with_max_apk_bytes(mut self, max_bytes: usize) -> Self {
        self.max_apk_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_uploads_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.uploads_dir = Some(path.into());
        self
    }

    #[must_use]
    pub fn with_prompt_executor(mut self, executor: Arc<dyn PromptExecutor>) -> Self {
        self.prompt_executor = Some(executor);
        self
    }

    #[must_use]
    pub fn with_thread_output_reader(mut self, reader: Arc<dyn ThreadOutputReader>) -> Self {
        self.thread_output_reader = Some(reader);
        self
    }

    #[must_use]
    pub fn with_prompt_history_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.prompt_history_path = Some(path.into());
        self
    }
}
