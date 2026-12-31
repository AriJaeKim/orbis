//! Per-thread prompt interrupt signal and active-prompt guard.

use super::*;

pub(super) struct UnthreadedPrompt<'a>(pub(super) &'a WebHostConfig);

impl Drop for UnthreadedPrompt<'_> {
    fn drop(&mut self) {
        self.0.active_prompt_count.fetch_sub(1, Ordering::Release);
    }
}

pub(super) const PROMPT_RUNNING: u8 = 0;
pub(super) const PROMPT_INTERRUPTED: u8 = 1;
pub(super) const PROMPT_FINISHING: u8 = 2;

thread_local! {
    // Prompt executors run synchronously on the HTTP worker. Keep the cancellation signal
    // on that worker so scheduled/unrelated runs cannot observe another thread's interrupt.
    pub(super) static PROMPT_INTERRUPT: RefCell<Option<Arc<AtomicU8>>> = const { RefCell::new(None) };
}

pub(super) fn thread_prompt_interrupted() -> bool {
    // A committed restart ends every prompt, including one without its own signal.
    crate::runtime::interrupt::thread_interrupted()
        || PROMPT_INTERRUPT.with_borrow(|signal| {
            signal.as_ref().is_some_and(|signal| signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED)
        })
}

pub(super) struct ThreadPromptState {
    // Published only after validation and recording have succeeded.
    pub(super) client_request_id: Option<String>,
    pub(super) prompt_id: Option<String>,
    pub(super) signal: Arc<AtomicU8>,
    pub(super) recorded: bool,
}

pub(super) struct ActiveThreadPrompt<'a> {
    pub(super) config: &'a WebHostConfig,
    pub(super) id: String,
    pub(super) signal: Arc<AtomicU8>,
    pub(super) previous: Option<Arc<AtomicU8>>,
    /// Cross-process OS file lock held until after `Drop::drop` finishes
    /// settling the thread's restart lineage rows.
    pub(super) _file_lock: Option<crate::storage::FileLock>,
}

impl ActiveThreadPrompt<'_> {
    pub(super) fn bind_request(&self, key: Option<String>, prompt_id: Option<String>) {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The guard owns its entry until drop. A pending request may not
        // receive corrections intended for an already-running remote turn.
        let state = active.get_mut(&self.id).expect("active prompt owns its entry");
        state.client_request_id = key;
        state.prompt_id = prompt_id;
    }

    pub(super) fn finish(&self) -> bool {
        let _active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.signal.compare_exchange(
            PROMPT_RUNNING, PROMPT_FINISHING, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }

    /// Follow the interrupt path's lock order. Stage the restart ID before appending
    /// history, so a rejected interrupt or failed run write cannot leave an unsent turn.
    pub(super) fn record_run(
        &self,
        account_watch: bool,
        raw_prompt: &str,
        image_ids: &[String],
        now: DateTime<Utc>,
        mutated: &mut bool,
        prepare: impl FnOnce(&ThreadStore) -> Result<(Option<crate::harness_api::Pending>, Option<ThreadMessage>), Response>,
    ) -> Result<(ThreadMessage, Option<(String, u64)>), Response> {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED {
            return Err(error(409, "prompt_interrupted"));
        }
        let state = active
            .get_mut(&self.id)
            .expect("active prompt owns its map entry");
        let store = self
            .config
            .prompt_threads
            .as_ref()
            .expect("recording requires a thread store");
        let store = store
            .lock()
            .map_err(|_| error(503, "threads_unavailable"))?;
        // Keep the prompt lock across the lineage check and run creation. A pending
        // wake survives a crash halt and must not start a fresh restart budget.
        if account_watch && store.recorded_run(&self.id)
            .map_err(|_| error(500, "thread_run_read_failed"))?
            .is_some_and(|record| record.halt_reason.as_deref() == Some("crash_loop_halted"))
        {
            return Err(error(409, "crash_loop_halted"));
        }
        let (pending, retry) = prepare(&store)?;
        let message_id = match &retry {
            Some(message) => message.id.clone(),
            None => crate::threads::generate_id("msg")
                .map_err(|_| error(500, "thread_user_message_save_failed"))?,
        };
        store
            .begin_recorded_run(&self.id, message_id.clone(), now)
            .map_err(|_| error(500, "thread_run_save_failed"))?;
        *mutated = true;
        // An append failure leaves the guard responsible for settling this ID as failed.
        state.recorded = true;
        if let Some(user) = retry {
            let deferred = pending.map(|action| action.commit_with_user(&store, None))
                .transpose()?.flatten();
            return Ok((user, deferred));
        }
        let mut message = prompt_inputs::prompt_message("user", raw_prompt);
        message.id = Some(message_id);
        let metadata = if account_watch {
            Some(json!({"account_watch": true}))
        } else {
            (!image_ids.is_empty()).then(|| json!({ "upload_ids": image_ids }))
        };
        if let Some(action) = pending {
            let user = store.prepare_recorded_user(message, metadata, now)
                .map_err(|_| error(500, "thread_user_message_save_failed"))?;
            let deferred = action.commit_with_user(&store, Some(user.clone()))?;
            return Ok((user, deferred));
        }
        store
            .append_message_with_metadata(&self.id, message, metadata, now)
            .map(|(message, _)| (message, None))
            .map_err(|_| error(500, "thread_user_message_save_failed"))
    }

    pub(super) fn clear_recorded(&self) {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = active.get_mut(&self.id) {
            state.recorded = false;
        }
    }
}

impl Drop for ActiveThreadPrompt<'_> {
    fn drop(&mut self) {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(state) = active.remove(&self.id) {
            if state.recorded
                && let Err(error) = self.config.finish_recorded_prompt(
                    &self.id, crate::restart_continuation::RunStatus::Failed,
                )
            {
                eprintln!("warning: failed to settle recorded prompt: {error}");
            }
            self.config.active_prompt_count.fetch_sub(1, Ordering::Release);
        }
        PROMPT_INTERRUPT.replace(self.previous.take());
    }
}

#[test]
fn thread_prompt_guard_slot_refill_counts_prompts_without_locking_the_map() {
    use crate::runner::{SessionService, StartDelegateRequest, StubAgentRunner};
    use crate::threads::NewThread;
    use std::sync::mpsc;
    use std::time::Duration;

    let root = crate::storage::tests::TempDir::new("prompt-refill-lock-order");
    let svc = SessionService::new(ThreadStore::open(root.path()).unwrap(), Arc::new(StubAgentRunner::new()));
    let now = Utc::now();
    let parent = svc.create_thread(NewThread {
        id: None, title: "Refill".into(), provider: "codex".into(),
        model: "gpt-6.3-astra".into(), project_id: None,
    }, now).unwrap();
    let store = svc.thread_store();
    let web = WebHostConfig::new();
    let cfg = web.clone().with_prompt_threads(store.clone());
    let anonymous = cfg.begin_unthreaded_prompt().unwrap();
    let prompt = cfg.begin_thread_prompt(&parent.id).unwrap();
    assert_eq!(web.active_prompt_count(), Some(2));
    drop(anonymous);
    assert_eq!(web.active_prompt_count(), Some(1));
    assert!(cfg.begin_thread_prompt(&parent.id).is_none());
    let request = StartDelegateRequest {
        parent_thread_id: parent.id.clone(), provider: parent.provider, model: parent.model,
        prompt: "Review docs".into(), ..Default::default()
    };
    let (sampled, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        let map = cfg.active_thread_prompts.lock().unwrap();
        let worker = scope.spawn(|| {
            svc.create_refill_delegate(request, None, |_, _| true, &mut |active, _| {
                assert_eq!(active, 0);
                assert!(store.try_lock().is_err());
                sampled.send(web.active_prompt_count()).unwrap();
                Ok(())
            }, &mut || Ok(()), now)
        });
        // Bound the wait: on regression, unwinding releases the map before joining.
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), Some(1));
        let threads = store.lock().unwrap();
        assert_eq!(map.len(), 1);
        drop(threads);
        drop(map);
        worker.join().unwrap().unwrap();
    });
    drop(prompt);
    assert_eq!(web.active_prompt_count(), Some(0));
    let lock = store.lock().unwrap().try_lock_thread_prompt(&parent.id).unwrap().unwrap();
    let recovered = cfg.begin_thread_prompt_with_lock(&parent.id, Some(lock)).unwrap();
    assert_eq!(web.active_prompt_count(), Some(1));
    drop(recovered);
    assert_eq!(web.active_prompt_count(), Some(0));
}
