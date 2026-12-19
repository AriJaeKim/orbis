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
            durable, log,
            receipt,
            dispatched,
            mutated,
            steer_carry_over,
            pending_wakes,
            ..
        } = self;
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
    let mut spent = request.prompt.len().saturating_sub(raw.len());
    // Reserve every protected system message before selecting optional preferences.
    for item in &request.history {
        if item.role == crate::native_harness::ChatRole::System {
            spent = spent.saturating_add(item.content.len());
        }
    }
    let block = packet
        .build(core.text(), spent, &[("routine", &prefs)])
        .map_err(|e| error(413, e))?;
    let mut remaining = Audience::Orchestrator.bytes() - spent - core.len() - block.len();
    // Keep protected system messages. Select only complete turns, newest first.
    request.history.reverse();
    request.history.retain(|item| {
        if item.role == crate::native_harness::ChatRole::System {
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
    core.include_packet(store, project, &block);
    Ok(())
}
