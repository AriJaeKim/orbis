//! Re-evaluate the actual fallback target after selection, before transport.
use super::*;
use crate::handoff_budget::{
    AttachmentKind, DEFAULT_HANDOFF_TOKEN_CAP, HandoffBudgetInput, handoff_budget,
};
use crate::threads::{ThreadKey, profile::effective_policy};

#[derive(Clone)]
pub(crate) struct RestoreSource {
    pub(crate) store: Arc<Mutex<ThreadStore>>,
    pub(crate) id: String,
    pub(crate) provider: String,
}

impl RestoreSource {
    pub(in crate::web_host_routes) fn prepare(
        &self,
        req: &mut ResolvedPromptRequest,
        policy: &mut AutoRoutePolicy,
    ) -> Result<(), PromptError> {
        if self.provider == req.provider {
            return Ok(());
        }
        let unavailable = || PromptError::Unavailable("fallback_context_unavailable".into());
        let key = ThreadKey::parse(&self.id).map_err(|_| unavailable())?;
        let store = self.store.lock().map_err(|_| unavailable())?;
        let (profile, verified) = store
            .load_bookmark_with_profile(&key)
            .map_err(|_| unavailable())?;
        let model = req.model.as_deref().unwrap_or_default();
        let allowed = crate::wake_inbox::mailbox::verified_binding(&req.provider, model);
        let excluded = || PromptError::Unavailable("claude_ml_context_excluded".into());
        if profile.bindings.ml_claude_excluded == Some(true) && !allowed {
            return Err(excluded());
        }
        if req.history.is_empty() {
            return Ok(());
        }
        let window = store
            .registry
            .list()
            .map_err(|_| unavailable())?
            .into_iter()
            .find(|m| m.provider_id == req.provider && m.model_id == model)
            .and_then(|m| m.capabilities.context_window_tokens);
        let global = store.context_policy().map_err(|_| unavailable())?;
        let effective = effective_policy(&global, Some(&profile)).effective_policy;
        let (prefix, history) = crate::frozen_context::split_cli(&req.history);
        let Some(window) = window else { return Ok(()) };
        let attachments = vec![AttachmentKind::Image; req.attachments.len()];
        let budget = handoff_budget(&HandoffBudgetInput {
            token_cap: DEFAULT_HANDOFF_TOKEN_CAP,
            user_text: &req.prompt,
            attachments: &attachments,
            context_usage: None,
            native_context_estimate: prefix.len() as u64,
            model_context_window: Some(window),
        }) as usize;
        if history.iter().map(|m| m.content.len()).sum::<usize>() <= budget {
            return Ok(());
        }
        let verified = verified
            .filter(|_| effective.auto_restore_enabled)
            .ok_or_else(unavailable)?;
        let text =
            crate::harness_api::redact_text(&verified.restore_bundle(None, None).restore_prompt);
        if crate::dispatch_eval::ml_isolation::marker(&text) && !allowed {
            return Err(excluded());
        }
        // Keep the frozen prefix, ordinary instructions and protected turns in order.
        // Build separately so a rejected attempt leaves the original history untouched.
        let mut required: Vec<_> = history.iter().filter(|m| m.protected()).cloned().collect();
        if !required.iter().any(|m| m.verified_handoff && m.content == text) {
            required.push(ChatMessage {
                verified_handoff: true,
                ..ChatMessage::assistant(text)
            });
        }
        if cli_command_spec::protected_bytes(&required) > budget {
            return Err(PromptError::InvalidInput("protected_context_too_large".into()));
        }
        req.history.truncate(req.history.len() - history.len());
        req.history.extend(required);
        req.inspect_outbound(policy);
        if policy
            .task
            .as_ref()
            .is_some_and(DispatchEvalRequest::has_ml_context)
            && !allowed
        {
            return Err(excluded());
        }
        Ok(())
    }
}
