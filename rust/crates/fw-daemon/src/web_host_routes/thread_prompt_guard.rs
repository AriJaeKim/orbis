//! Per-thread prompt interrupt signal and active-prompt guard.

use super::*;

pub(super) const PROMPT_RUNNING: u8 = 0;
pub(super) const PROMPT_INTERRUPTED: u8 = 1;
pub(super) const PROMPT_FINISHING: u8 = 2;

thread_local! {
    // Prompt executors run synchronously on the HTTP worker. Keep the cancellation signal
    // on that worker so scheduled/unrelated runs cannot observe another thread's interrupt.
    pub(super) static PROMPT_INTERRUPT: RefCell<Option<Arc<AtomicU8>>> = const { RefCell::new(None) };
}

pub(super) fn thread_prompt_interrupted() -> bool {
    PROMPT_INTERRUPT.with_borrow(|signal| {
        signal.as_ref().is_some_and(|signal| signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED)
    })
}

pub(super) struct ThreadPromptState {
    pub(super) signal: Arc<AtomicU8>,
    pub(super) recorded: bool,
}

pub(super) struct ActiveThreadPrompt<'a> {
    pub(super) config: &'a WebHostConfig,
    pub(super) id: String,
    pub(super) signal: Arc<AtomicU8>,
    pub(super) previous: Option<Arc<AtomicU8>>,
    /// Cross-process OS file lock held until after `Drop::drop` finishes
    /// settling `restart-runs/<id>.json`.
    pub(super) _file_lock: Option<crate::storage::FileLock>,
}

impl ActiveThreadPrompt<'_> {
    pub(super) fn finish(&self) -> bool {
        let _active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.signal.compare_exchange(
            PROMPT_RUNNING, PROMPT_FINISHING, Ordering::AcqRel, Ordering::Acquire,
        ).is_ok()
    }

    pub(super) fn record_run(&self, message_id: String, now: DateTime<Utc>) -> Result<bool, StoreError> {
        let mut active = self.config.active_thread_prompts.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.signal.load(Ordering::Acquire) == PROMPT_INTERRUPTED {
            return Ok(false);
        }
        let state = active.get_mut(&self.id).expect("active prompt owns its map entry");
        let store = self.config.prompt_threads.as_ref().expect("recording requires a thread store");
        store.lock().map_err(|_| io::Error::other("thread store lock poisoned"))?
            .begin_recorded_run(&self.id, message_id, now)?;
        state.recorded = true;
        Ok(true)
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
        if let Some(state) = active.remove(&self.id)
            && state.recorded
            && let Err(error) = self.config.finish_recorded_prompt(
                &self.id, crate::restart_continuation::RunStatus::Failed,
            )
        {
            eprintln!("warning: failed to settle recorded prompt: {error}");
        }
        PROMPT_INTERRUPT.replace(self.previous.take());
    }
}
