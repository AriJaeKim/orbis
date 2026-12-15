//! Assemble attachments, queued steers, workspace grounding and retrieval context.

use super::prompt_provider_selection::PromptTarget;
use super::*;

pub(super) struct PromptAugmentation {
    pub applied_steers: Vec<PromptSteerItem>,
    pub applied_wakes: std::collections::HashSet<u64>,
    pub rag_trace: RagTraceRecord,
    pub rag_trace_payload: RagTracePayload,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn prepare_prompt(
    req: PromptRequest,
    services: PromptServices<'_>,
    raw_prompt: &str,
    truncate_to: Option<usize>,
    options: &PromptOptions,
    auto_route_policy: Option<&AutoRoutePolicy>,
    target: PromptTarget,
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
    let (processed_attachments, saved_paths) =
        prepare_prompt_attachments(req.attachments, uploads_dir, now)?;
    let mut prompt_text = req.prompt;
    if let Some(len) = truncate_to {
        prompt_text.truncate(len);
    }
    prepend_orbis_delegation_context(&mut prompt_text, delegate_mode, max_agents);
    if !saved_paths.is_empty() {
        prompt_text.push_str("\n\nAttached files:\n");
        for path in &saved_paths {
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

    let mut applied_steers = Vec::new();
    let mut applied_wakes = std::collections::HashSet::new();
    if let (Some(tid), Some(cfg)) = (thread_id, config) {
        let (drained, wakes) =
            cfg.prompt_steer_queue
                .apply_to_prompt(tid, &cfg.prompt_wake_inbox, &mut prompt_text);
        applied_wakes = wakes;
        if !drained.is_empty() {
            if let Some(pid) = prompt_id {
                let summary = drained
                    .iter()
                    .map(|s| s.message.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                cfg.prompt_trace_store.push_event(
                    pid,
                    PromptTraceEvent::new(
                        "status",
                        &format!("Applied {} queued steer(s)", drained.len()),
                        &summary,
                        "running",
                        0,
                    ),
                );
            }
            applied_steers = drained;
        }
    }

    let resolved_project = req.project;

    // Pre-execution Dynamic RAG stage: runs right after AutoPolicy classification and before
    // provider dispatch. KV-cache safe: never mutates static system prompts in `history`,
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
    let has_inline_file_context = !saved_paths.is_empty() || !processed_attachments.is_empty();
    let rag_input = RagRouteInput {
        prompt: raw_prompt,
        category: Some(rag_category.as_str()),
        touched_paths: &req.touched_paths,
        project: resolved_project.as_deref(),
        mode: req.mode.as_deref(),
        device_tier_override,
        rag_auto_inject_override: req.rag_auto_inject,
        has_inline_file_context,
    };
    let rag_stage = config
        .and_then(|cfg| cfg.dynamic_rag.clone())
        .unwrap_or_default();
    append_workspace_grounding(&mut prompt_text, resolved_project.as_deref());
    let pre_rag_prompt_len = prompt_text.len();
    let rag_result = rag_stage.execute(&rag_input, &prompt_text);
    let rag_trace_payload =
        build_rag_trace_payload(&rag_result.trace, pre_rag_prompt_len, &rag_result.prompt);
    prompt_text = rag_result.prompt;
    if let (Some(pid), Some(cfg)) = (prompt_id, config) {
        cfg.prompt_trace_store.record_rag_stage_with_trace(
            pid,
            rag_result.trace.clone(),
            rag_trace_payload.clone(),
        );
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
    };
    Ok((
        resolved,
        PromptAugmentation {
            applied_steers,
            applied_wakes,
            rag_trace: rag_result.trace,
            rag_trace_payload,
        },
    ))
}
