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
        let release_claim = receipt.is_none() || (response.status >= 400 && !dispatched && !mutated);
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
        // Publish only after the record and reply are durable. An ambiguous
        // dispatch stays fenced while the journal reconciles its outcome.
        if let Some(claim) = self.replay_claim {
            let saved = if release_claim {
                claim.release()
            } else if response.status >= 500 {
                Ok(())
            } else {
                claim.finish_prompt(response, self.delegate_id.as_deref())
            };
            if saved.is_err() {
                eprintln!("prompt replay receipt persistence failed");
            }
        }
        if let Some((queue, pid, tid)) = steer_carry_over {
            let _ = queue.carry_over(&pid, &tid);
        }
        drop(restore_reservation);
        drop(active);
    }
}

/// Insert volatile turn context (git state, routine preferences, observation digest) into
/// `prompt` BEFORE any `RAG_TAIL_MARKER_BEGIN` so `qwen::prepare` never wraps trusted user
/// preferences inside an untrusted `<tail-data-*>` RAG block.
pub(crate) fn insert_before_rag_tail(prompt: &mut String, extra: &str) {
    if extra.is_empty() {
        return;
    }
    if let Some(at) = prompt.find(crate::dynamic_rag::RAG_TAIL_MARKER_BEGIN) {
        prompt.insert_str(at, extra);
    } else {
        prompt.push_str(extra);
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
    insert_before_rag_tail(&mut request.prompt, &split.volatile_tail);
    let remaining = packet.limit()
        .saturating_sub(spent)
        .saturating_sub(core.len())
        .saturating_sub(split.volatile_tail.len())
        .min(split.history_capacity);
    select_history(&mut request.history, remaining);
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
    select_history(&mut request.history, remaining);
    Ok(())
}

/// Replay both limits before taking a suffix. A sliding suffix alone loses the
/// previous eviction boundary. Keep a single fitting turn even above low water.
pub(crate) fn epoch_len(sizes: impl Iterator<Item = usize>, bytes: usize, items: usize) -> usize {
    let mut retained = std::collections::VecDeque::new();
    let mut used = 0;
    for size in sizes {
        retained.push_back(size);
        used += size;
        if used > bytes.saturating_mul(85) / 100 || retained.len() > items.saturating_mul(85) / 100 {
            while used > bytes.saturating_mul(60) / 100 || retained.len() > items.saturating_mul(60) / 100 {
                if retained.len() == 1 && size <= bytes && items > 0 {
                    break;
                }
                used -= retained.pop_front().unwrap();
            }
        }
    }
    retained.len()
}

fn select_history(history: &mut Vec<ChatMessage>, budget: usize) {
    let sizes = history.iter().filter(|m| !m.protected()).map(|m| m.content.len());
    let mut skip = sizes.clone().count() - epoch_len(sizes, budget, usize::MAX);
    history.retain(|message| {
        if message.protected() || skip == 0 {
            return true;
        }
        skip -= 1;
        false
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_web_packet_charges_supplements_and_keeps_only_fitting_history() {
        use crate::context_policy::{BudgetProfile, ContextPolicy};
        let root = crate::storage::tests::TempDir::new("web-budget");
        let threads = crate::threads::ThreadStore::open(root.path()).unwrap();
        threads.set_context_policy(ContextPolicy {
            budget_profile: Some(BudgetProfile::Compact), ..Default::default()
        }).unwrap();
        let store = crate::frozen_context::Store::new(crate::project_rules::Source(
            root.path().to_path_buf(), Default::default(),
        ));
        let mut request = ResolvedPromptRequest {
            provider: "claude".into(), model: None, prompt: "task".into(), project: None,
            attachments: vec![], prompt_id: None, effort: None, permission_mode: None,
            agy_mode: Default::default(),
            history: vec![ChatMessage::user("x".repeat(9000)), ChatMessage::assistant("latest")],
        };
        let mut core = crate::frozen_context::Core::load(Some(&store), None).unwrap();
        assemble(&store, &mut core, &mut request, "task", None).unwrap();
        assert_eq!(request.history, [ChatMessage::assistant("latest")]);
        request.prompt.push_str(&"\u{754c}".repeat(1600));
        let mut core = crate::frozen_context::Core::load(Some(&store), None).unwrap();
        assert_eq!(assemble(&store, &mut core, &mut request, "task", None).unwrap_err().status, 413);
    }

    #[test]
    fn newest_fitting_turn_survives_low_water_eviction() {
        let newest = ChatMessage::assistant("b".repeat(65));
        let mut history = vec![ChatMessage::user("a".repeat(25)), newest.clone()];
        select_history(&mut history, 100);
        assert_eq!(history, [newest]);
    }

    #[test]
    fn rebuilt_history_advances_only_at_epoch_boundaries() {
        let turns: Vec<_> = (0..23).map(|i| ChatMessage::user(format!("{i:05}"))).collect();
        for (count, cut) in [(17, 0), (18, 6), (19, 6), (23, 6)] {
            let mut history = turns[..count].to_vec();
            select_history(&mut history, 100);
            assert_eq!(history, turns[cut..count]);
        }
        let mut history = turns;
        history.push(ChatMessage::assistant("00023"));
        let expected = history[12..].to_vec();
        select_history(&mut history, 100);
        assert_eq!(history, expected);
    }

    #[test]
    fn eviction_skips_protected_messages_and_never_splits_a_turn() {
        let mut pin = ChatMessage::user("pinned");
        pin.pinned = true;
        let mut history = vec![
            ChatMessage::user("aaaa"), pin.clone(), ChatMessage::assistant("bbb"),
            ChatMessage::user("cc"), ChatMessage::assistant("ddd"),
        ];
        select_history(&mut history, 10);
        assert_eq!(history, [pin.clone(), ChatMessage::assistant("bbb"),
            ChatMessage::user("cc"), ChatMessage::assistant("ddd")]);
        select_history(&mut history, 0);
        assert_eq!(history, [pin]);
    }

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

    #[test]
    fn routine_preferences_stay_before_rag_tail_marker_and_outside_untrusted_qwen_block() {
        let root = crate::storage::tests::TempDir::new("routine-before-rag");
        std::fs::write(
            root.path().join("projects.json"),
            serde_json::json!([{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"Rule 1"}]}]).to_string(),
        )
        .unwrap();
        let store = crate::frozen_context::Store::new(crate::project_rules::Source(
            root.path().to_path_buf(),
            Default::default(),
        ));
        Capture::parse(
            Some(root.path()),
            "For this project, I prefer concise answers.",
            Some("demo"),
            Some("thr-rag"),
        )
        .unwrap()
        .save(1_000, None)
        .unwrap();

        let rag_marker = crate::dynamic_rag::RAG_TAIL_MARKER_BEGIN;
        let mut core = crate::frozen_context::Core::load(Some(&store), Some("demo")).unwrap();
        let mut req = ResolvedPromptRequest {
            provider: "qwen4".into(),
            model: Some(crate::native_harness::DEFAULT_QWEN4_LOCAL_MODEL.into()),
            prompt: format!("User question{rag_marker}\nretrieved snippet"),
            project: Some("demo".into()),
            attachments: vec![],
            prompt_id: Some("p-rag-1".into()),
            effort: None,
            permission_mode: None,
            agy_mode: Default::default(),
            history: vec![],
        };
        assemble(&store, &mut core, &mut req, "User question", Some("thr-rag")).unwrap();

        let pref_pos = req.prompt.find("concise answers").expect("routine pref present");
        let rag_pos = req.prompt.find(rag_marker).expect("rag marker present");
        assert!(
            pref_pos < rag_pos,
            "routine preferences must be placed BEFORE RAG_TAIL_MARKER_BEGIN: {}",
            req.prompt
        );

        let endpoint = &default_loopback_prompt_endpoints()[0];
        let (chat, local_qwen) = super::loopback_text::packet(&req, endpoint).unwrap();
        assert!(local_qwen);
        let user_msg = &chat.messages.last().unwrap().content;
        let tail_start = user_msg.find("<tail-data-").expect("tail spotlight present");
        assert!(
            user_msg.find("concise answers").unwrap() < tail_start,
            "routine preferences must stay OUTSIDE untrusted <tail-data-*> block: {user_msg}"
        );
    }
}
