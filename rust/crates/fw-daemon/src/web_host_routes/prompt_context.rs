//! Apply core and project context before provider selection and validate the resulting history.

use super::*;

pub(super) struct PromptContext {
    pub raw_prompt: String,
    pub evidence: bool,
    pub core: crate::frozen_context::Core,
    pub original_len: usize,
    pub history_messages: Vec<ChatMessage>,
}

pub(super) fn apply_context(
    req: &mut PromptRequest,
    config: Option<&WebHostConfig>,
) -> Result<PromptContext, Response> {
    let raw_prompt = req.prompt.clone();
    let mut evidence = false;
    if let Some(id) = req.core_id.as_deref() {
        match crate::cores::apply(
            config.and_then(|c| c.core_dir.as_deref()),
            id,
            &mut req.prompt,
            &mut req.provider,
            &mut req.model,
            true,
        ) {
            Ok(required) => evidence = required,
            Err(code) => return Err(error(400, code)),
        }
        req.resolved_model = None;
    }
    let mut core = crate::frozen_context::Core::default();
    let original_len = req.prompt.len();
    if let Some(turn) = config.and_then(|cfg| cfg.scheduled_compute.as_deref()) {
        if turn.project != req.project {
            return Err(error(409, "schedule_project_changed"));
        }
        req.prompt.clone_from(&turn.prompt);
    } else if let Some(store) = config.and_then(|cfg| cfg.frozen_context.as_ref()) {
        core = match crate::frozen_context::Core::load(Some(store), req.project.as_deref()) {
            Ok(core) => core,
            Err(code) => return Err(error(413, code)),
        };
        core.classify(&mut req.prompt);
    } else if let Some(exec) = config.and_then(|cfg| cfg.prompt_executor.as_deref()) {
        exec.append_project_rules(req.project.as_deref(), &mut req.prompt);
    }
    if req.prompt.len() > MAX_PROMPT_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let history_messages = match validate_and_extract_prompt_history(req.history.take()) {
        Ok(msgs) => msgs,
        Err((status, code)) => return Err(error(status, code)),
    };
    Ok(PromptContext {
        raw_prompt,
        evidence,
        core,
        original_len,
        history_messages,
    })
}
