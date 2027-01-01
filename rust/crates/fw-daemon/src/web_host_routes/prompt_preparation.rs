//! Assemble attachments, queued steers, workspace grounding and retrieval context.

use super::prompt_provider_selection::PromptTarget;
use super::prompt_retrieval::{AdmittedLimits, RagTrace, Retrieval};
use super::*;

fn record_rag(config: Option<&WebHostConfig>, prompt_id: Option<&str>, (record, payload): &RagTrace) {
    if let Some((cfg, id)) = config.zip(prompt_id) {
        cfg.prompt_trace_store.record_rag_stage_with_trace(id, record.clone(), payload.clone());
    }
}

#[derive(Default)]
pub(super) struct PromptAugmentation {
    uploads: prompt_inputs::StagedUploads,
    reservation: Option<SteerReservation>,
    pub applied_steers: Vec<PromptSteerItem>,
    pub applied_wakes: std::collections::HashSet<u64>,
    pub rag: Option<RagTrace>,
    /// Retrieval an asynchronous turn still owes after its acknowledgement.
    pending_retrieval: Option<Retrieval>,
}

impl PromptAugmentation {
    /// Use only the locked snapshot. Leave steers, mail, worker completions and
    /// later arrivals in the queue, and never add workspace retrieval to a post.
    pub(super) fn account_watch(prompt: &mut String, batch: &[crate::wake_inbox::InboxEvent]) -> Self {
        prompt.push_str("\n\n[Queued account posts]:\n");
        let mut notices = batch_wake_notice::AccountNotices::new(prompt.len(), batch);
        let mut augmentation = Self::default();
        for wake in batch {
            steer_queue::append_wake_notice(prompt, wake, &mut notices);
            augmentation.applied_wakes.insert(wake.sequence);
        }
        augmentation
    }

    /// Run the retrieval that preparation left for after the acknowledgement. An
    /// interrupted turn skips it: dispatch ends that turn without a provider.
    pub(super) fn retrieve_accepted(
        &mut self,
        resolved: &mut ResolvedPromptRequest,
        policy: &mut Option<AutoRoutePolicy>,
        limits: &AdmittedLimits,
        config: Option<&WebHostConfig>,
    ) {
        let Some(retrieval) = self.pending_retrieval.take().filter(|_| !thread_prompt_interrupted()) else {
            return;
        };
        let trace = retrieval.run_accepted(resolved, policy, limits);
        record_rag(config, resolved.prompt_id.as_deref(), &trace);
        self.rag = Some(trace);
    }

    /// Retain the staged batch independently of provider submission. A recorded
    /// image can already be visible to a reader before steers are consumed.
    pub(super) fn commit_uploads(&mut self) {
        self.uploads.commit();
    }

    pub(super) fn handoff(&mut self, config: Option<&WebHostConfig>, prompt_id: Option<&str>) {
        self.commit_uploads();
        let Some(reservation) = self.reservation.take() else {
            return;
        };
        self.applied_steers = reservation.commit();
        if !self.applied_steers.is_empty()
            && let Some((cfg, pid)) = config.zip(prompt_id)
        {
            let summary = self
                .applied_steers
                .iter()
                .map(|s| s.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            cfg.prompt_trace_store.push_event(
                pid,
                PromptTraceEvent::new(
                    "status",
                    &format!("Applied {} queued steer(s)", self.applied_steers.len()),
                    &summary,
                    "running",
                    0,
                ),
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate result of routing or context assembly"
)]
pub(super) fn prepare_prompt(
    req: PromptRequest,
    services: PromptServices<'_>,
    raw_prompt: &str,
    truncate_to: Option<usize>,
    options: &PromptOptions,
    auto_route_policy: Option<&AutoRoutePolicy>,
    settings: Option<&ToggleState>,
    mut target: PromptTarget,
    history: Vec<ChatMessage>,
) -> Result<(ResolvedPromptRequest, PromptAugmentation), Response> {
    let PromptServices {
        config,
        auto_policy,
        now,
        ..
    } = services;
    let thread_id = options.thread_id.as_deref();
    let prompt_id = options.prompt_id.as_deref();
    let delegate_mode = options.delegate_mode;
    let max_agents = options.max_agents.as_deref();
    let device_tier_override = options.device_tier_override;
    let uploads_dir = config.and_then(|cfg| cfg.uploads_dir.as_deref());
    if req.attachments.iter().any(|v| v.get("data_url").is_some())
        && let Some(dir) = uploads_dir
        && let Some(store) = config.and_then(|cfg| cfg.prompt_threads.as_deref())
    {
        expire_uploads(dir, store, &req.attachments);
    }
    let (processed_attachments, uploads) =
        prompt_inputs::stage_prompt_attachments(req.attachments, uploads_dir, now)?;
    let saved_paths = &uploads.paths;
    let mut prompt_text = req.prompt;
    if let Some(len) = truncate_to {
        prompt_text.truncate(len);
    }
    prepend_orbis_delegation_context(&mut prompt_text, delegate_mode, max_agents);
    if !saved_paths.is_empty() {
        prompt_text.push_str("\n\nAttached files:\n");
        for path in saved_paths {
            // Reference by daemon-issued file name only; never embed the host's absolute path.
            let label = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            prompt_text.push_str("- uploads/");
            prompt_text.push_str(&label);
            prompt_text.push('\n');
        }
    }

    let (reservation, applied_wakes) = if let Some((tid, cfg)) = thread_id.zip(config) {
        let ml_isolation = if cfg.task_routing_toggles.is_some() {
            settings.is_none_or(|s| s.safety_guardrails.claude_ml_context_isolation)
        } else if let Some(state) = settings {
            state.safety_guardrails.claude_ml_context_isolation
        } else if let Some(store) = cfg.prompt_threads.as_deref() {
            store
                .lock()
                .ok()
                .is_none_or(|guard| crate::toggles::ml_isolation_enabled(guard.state_dir()))
        } else {
            true
        };
        let (batch, wakes, applied_account_watch) = cfg.prompt_steer_queue
            .try_apply_to_prompt(
                tid, &cfg.prompt_wake_inbox, &mut prompt_text,
                &target.provider, target.resolved_model.as_deref(), ml_isolation,
            )
            .map_err(|(status, code)| error(status, code))?;
        if applied_account_watch {
            // Untrusted social posts entered this prompt; apply the X watch unset
            // default (`AutoAcceptEdits`) unless the thread has an explicit choice.
            let limit = super::prompt_provider_selection::thread_permission_limit_with_unset(
                Some(tid),
                Some(cfg),
                PermissionMode::AutoAcceptEdits,
            );
            target.agy_mode = target.agy_mode.limit(limit);
        }
        if let Some(journal) = cfg.journal.as_deref() && !wakes.is_empty() {
            let events = cfg.prompt_wake_inbox.events_for(tid);
            let children = super::durable_turn::completed_children(
                events.iter().filter(|e| wakes.contains(&e.sequence)),
            );
            super::durable_turn::record_child_deliveries(journal, &children);
        }
        (Some(batch), wakes)
    } else {
        (None, Default::default())
    };

    let resolved_project = req.project;

    // Pre-execution Dynamic RAG stage: runs right after AutoPolicy classification and before
    // provider dispatch. An asynchronous turn runs it after its 202. KV-cache safe: never mutates static system prompts in `history`,
    // attaching bounded retrieved context (<= 6144 bytes, <= 1500ms) ONLY at the user-turn tail.
    let rag_category = match auto_route_policy {
        Some(policy) => policy.category.clone(),
        None => {
            auto_policy
                .and_then(|store| store.load().ok())
                .unwrap_or_default()
                .classify_prompt(&prompt_text, &req.touched_paths)
                .suggested_category
        }
    };
    let build = req.read_only != Some(true) && crate::oss_reuse::is_build(&rag_category, raw_prompt);
    let retrieval = Retrieval {
        stage: config.and_then(|cfg| cfg.dynamic_rag.clone()).unwrap_or_default(),
        raw_prompt: raw_prompt.to_owned(),
        category: rag_category,
        project: resolved_project.clone(),
        mode: req.mode,
        device_tier_override,
        auto_inject_override: req.rag_auto_inject.or_else(|| {
            prompt_fast_path::skips_auto_rag(
                raw_prompt, thread_id, resolved_project.as_deref(), &req.touched_paths,
                config.is_some_and(|cfg| cfg.scheduled_turn),
            ).then_some(false)
        }),
        touched_paths: req.touched_paths,
        has_inline_file_context: !saved_paths.is_empty() || !processed_attachments.is_empty(),
    };
    append_workspace_grounding(&mut prompt_text, resolved_project.as_deref());
    let (rag, pending_retrieval) = if req.asynchronous {
        (None, Some(retrieval))
    } else {
        let (prompt, trace) = retrieval.run(&prompt_text, &history);
        prompt_text = prompt;
        record_rag(config, prompt_id, &trace);
        (Some(trace), None)
    };
    if build && let Some(settings) = settings {
        crate::oss_reuse::append(&mut prompt_text, settings);
    }

    let resolved = ResolvedPromptRequest {
        prompt: prompt_text,
        provider: target.provider,
        model: target.resolved_model,
        effort: target.effort,
        project: resolved_project,
        attachments: processed_attachments,
        history,
        prompt_id: options.prompt_id.clone(),
        permission_mode: target.permission_mode,
        agy_mode: target.agy_mode,
    };
    Ok((
        resolved,
        PromptAugmentation {
            reservation,
            uploads,
            applied_steers: Vec::new(),
            applied_wakes,
            rag,
            pending_retrieval,
        },
    ))
}
