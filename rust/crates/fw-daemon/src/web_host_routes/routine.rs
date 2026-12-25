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
    let obs_tail = core.take_observation_tail().unwrap_or_default();
    let packet = Packet::new(Audience::Orchestrator, project, Some(&store.source), None);
    let envelope_overhead = if core.text().is_empty() {
        crate::frozen_context::EMPTY_ENVELOPE_BYTES
    } else {
        0
    };
    // Reserve all protected history and frozen envelope framing before selecting volatile items.
    let spent = supplement_bytes(request, raw.len());
    let split = packet
        .build_split(
            core.text(),
            spent.saturating_add(envelope_overhead),
            &[("routine", &prefs), ("observation_digest", &obs_tail)],
        )
        .map_err(|e| error(413, e))?;
    core.include_packet(store, project, &split.stable_header);
    if !split.volatile_tail.is_empty() {
        request.prompt.push_str(&split.volatile_tail);
    }
    let remaining = Audience::Orchestrator
        .bytes()
        .saturating_sub(spent)
        .saturating_sub(core.len())
        .saturating_sub(split.volatile_tail.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_prefs_and_observation_digest_move_to_volatile_tail_leaving_frozen_core_identical() {
        let root = crate::storage::tests::TempDir::new("routine-kv-stable");
        std::fs::write(
            root.path().join("projects.json"),
            serde_json::json!([{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"Keep prefix stable"}]}]).to_string(),
        )
        .unwrap();
        let store = crate::frozen_context::Store::new(crate::project_rules::Source(
            root.path().to_path_buf(),
            Default::default(),
        ));
        let mem_files = crate::memory_files::MemoryFileStore::new(root.path());
        let slot = crate::memory_files::MemorySlot::ProjectShared {
            project_id: "demo".into(),
        };

        let run_turn = |pref_prompt: &str, obs_text: &str| {
            Capture::parse(Some(root.path()), pref_prompt, Some("demo"), Some("thr-1"))
                .expect("valid preference capture")
                .save(1_000, None)
                .unwrap();
            let prev = mem_files.get(&slot).unwrap();
            let content = format!(
                "<!-- orbis:frozen-context:v1 -->\n{}\n<!-- /orbis:frozen-context -->",
                serde_json::json!({"project_id":"demo","architecture_summary":"Arch v1","observation_digest":obs_text})
            );
            mem_files
                .save(&slot, &content, prev.sha256.as_deref(), !prev.exists, 1)
                .unwrap();

            let mut core = crate::frozen_context::Core::load(Some(&store), Some("demo")).unwrap();
            let mut req = ResolvedPromptRequest {
                provider: "claude".into(),
                model: Some("claude-opus-5-6".into()),
                prompt: "User task".into(),
                project: Some("demo".into()),
                attachments: vec![],
                prompt_id: None,
                effort: None,
                permission_mode: None,
                agy_mode: Default::default(),
                history: vec![],
            };
            assemble(&store, &mut core, &mut req, "User task", Some("thr-1")).unwrap();
            (core.text().to_owned(), req.prompt)
        };

        let (frozen1, prompt1) = run_turn("For this project, I prefer concise answers.", "obs turn 1");
        let (frozen2, prompt2) = run_turn("For this project, I prefer bullet points.", "obs turn 2");

        assert_eq!(
            frozen1.as_bytes(),
            frozen2.as_bytes(),
            "mutating routine prefs and observation_digest must keep Bands 0-1 byte-identical"
        );
        assert!(!frozen1.contains("concise answers") && !frozen1.contains("obs turn 1"));
        assert!(!frozen1.contains("routine"));
        assert!(prompt1.starts_with("User task"));
        assert!(prompt1.contains("concise answers") && prompt1.contains("obs turn 1"));
        assert!(prompt2.contains("bullet points") && prompt2.contains("obs turn 2"));
    }
}
