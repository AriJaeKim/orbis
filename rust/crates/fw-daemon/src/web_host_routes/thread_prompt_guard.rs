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
}

impl ActiveThreadPrompt<'_> {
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
        raw_prompt: &str,
        now: DateTime<Utc>,
        receipt: &mut Option<crate::execution_journal::Ticket>,
        prepare: impl FnOnce(&ThreadStore) -> Result<(), Response>,
    ) -> Result<ThreadMessage, Response> {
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
        prepare(&store)?;
        let message_id = crate::threads::generate_id("msg")
            .map_err(|_| error(500, "thread_user_message_save_failed"))?;
        if store
            .begin_recorded_run(&self.id, message_id.clone(), now)
            .is_err()
        {
            drop(store);
            drop(active);
            // This failure predates both history append and provider handoff. A keyed
            // retry must not get stuck behind an outcome-unknown execution receipt.
            if let Some(ticket) = receipt.take()
                && let Err(err) = ticket.release()
            {
                eprintln!("warning: failed to release unsubmitted prompt receipt: {err}");
            }
            return Err(error(500, "thread_run_save_failed"));
        }
        // An append failure leaves the guard responsible for settling this ID as failed.
        state.recorded = true;
        let mut message = prompt_inputs::prompt_message("user", raw_prompt);
        message.id = Some(message_id);
        store
            .append_message(&self.id, message, now)
            .map(|(message, _)| message)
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
