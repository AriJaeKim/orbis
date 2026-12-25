use super::*;
use crate::project_memory::routine::Capture;

impl PromptTurn<'_> {
    pub(super) fn capture(
        &mut self,
        cfg: Option<&WebHostConfig>,
        submitted: Option<&str>,
        project: Option<&str>,
        options: &PromptOptions,
    ) {
        let Some((cfg, raw)) = cfg.zip(submitted) else {
            return;
        };
        let dir = cfg
            .prompt_threads
            .as_ref()
            .and_then(|s| s.lock().ok().map(|s| s.state_dir().to_owned()));
        self.preference =
            Capture::parse(dir.as_deref(), raw, project, options.thread_id.as_deref());
    }
}
impl PromptTurn<'_> {
    pub(super) fn handoff_memory(&self) {
        if let Some(pref) = &self.preference
            && pref
                .save(
                    chrono::Utc::now().timestamp_millis(),
                    self.worker.as_deref(),
                )
                .is_err()
        {
            eprintln!("routine memory unavailable");
        }
    }

    /// Keep how long retrieval took with the durable turn.
    pub(super) fn note_retrieval(&mut self, augmentation: &prompt_preparation::PromptAugmentation) {
        if let Some((running, (trace, _))) = self.durable.as_mut().zip(augmentation.rag.as_ref()) {
            running.rag_ms = Some(trace.rag_latency_ms);
        }
    }

    /// Keep the spawn and first-output times seen so far with the durable turn.
    pub(super) fn note_marks(&mut self, store: Option<&PromptTraceStore>, prompt_id: Option<&str>) {
        if let Some(running) = self.durable.as_mut()
            && let Some(marks) = store.zip(prompt_id).and_then(|(store, id)| store.marks(id))
        {
            running.marks = marks;
        }
    }

    /// Saves the logged turn's outcome while the thread's prompt slot is
    /// still held, then releases the slot.
    pub(super) fn finish(self, response: &Response) {
        if self.dispatched
            && self.worker.is_none()
            && let Some(pref) = self.preference
            && pref.complete().is_err()
        {
            eprintln!("routine archive unavailable");
        }
        let Self {
            active,
            restore_reservation,
            durable, log,
            receipt,
            dispatched,
            mutated,
            steer_carry_over,
            pending_wakes,
            created_thread,
            ..
        } = self;
        // Nothing recorded the prompt, so nothing refers to its new thread. The
        // prompt slot is still held, so a retry cannot be using it.
        if let Some(created) = created_thread
            && (400..=599).contains(&response.status)
            && !dispatched && !mutated && durable.is_none()
        {
            created.discard();
        }
        if let Some(ticket) = receipt {
            let saved = match response.status {
                400..=599 if !dispatched && !mutated => ticket.release(),
                500.. => ticket.unknown(),
                status => ticket.confirm(status),
            };
            if let Err(e) = saved {
                eprintln!("prompt receipt persistence failed: {e}");
            }
        }
        let passive = log.is_some();
        let saved = log.and_then(|log| log.finish(response));
        if saved.is_some()
            && let Some(wakes) = pending_wakes
        {
            wakes.consume();
        }
        if let Some(mut running) = durable {
            if passive {
                running.reply_id = saved;
            }
            let missing_reply = passive && running.reply_id.is_none();
            running.finish(response, missing_reply);
        }
        if let Some((queue, pid, tid)) = steer_carry_over {
            let _ = queue.carry_over(&pid, &tid);
        }
        drop(restore_reservation);
        drop(active);
    }
}

pub(crate) fn assemble(
    store: &Arc<crate::frozen_context::Store>,
    core: &mut crate::frozen_context::Core,
    request: &mut ResolvedPromptRequest,
    raw: &str,
    thread: Option<&str>,
) -> Result<(), Response> {
    use crate::context_packet::{Audience, Packet};
    let project = request.project.as_deref();
    let prefs = crate::project_memory::Store::new(&store.source.0).preferences(project, thread);
    let packet = Packet::new(Audience::Orchestrator, project, Some(&store.source), None);
    core.include_packet(store, project, "");
    // Reserve all protected history before selecting optional preferences.
    let spent = supplement_bytes(request, raw.len());
    let block = packet
        .build(core.text(), spent, &[("routine", &prefs)])
        .map_err(|e| error(413, e))?;
    let remaining = Audience::Orchestrator.bytes() - spent - core.len() - block.len();
    core.include_packet(store, project, &block);
    select_history(request, remaining);
    Ok(())
}

/// Bytes sent on top of the user's own `raw_bytes`: text added to the prompt and
/// all protected history.
fn supplement_bytes(request: &ResolvedPromptRequest, raw_bytes: usize) -> usize {
    request.history.iter().filter(|item| item.protected())
        .fold(request.prompt.len().saturating_sub(raw_bytes), |sum, item| sum.saturating_add(item.content.len()))
}

/// Hold an assembled request to `limit` after its prompt grew, or refuse it when
/// text that cannot be dropped is already over.
pub(super) fn refit_supplement(request: &mut ResolvedPromptRequest, raw_bytes: usize, limit: usize) -> Result<(), ()> {
    let remaining = limit.checked_sub(supplement_bytes(request, raw_bytes)).ok_or(())?;
    select_history(request, remaining);
    Ok(())
}

/// Keep protected turns. Select only complete turns, newest first.
fn select_history(request: &mut ResolvedPromptRequest, mut remaining: usize) {
    request.history.reverse();
    request.history.retain(|item| {
        if item.protected() {
            return true;
        }
        if item.content.len() > remaining {
            remaining = 0;
            return false;
        }
        remaining -= item.content.len();
        true
    });
    request.history.reverse();
}
