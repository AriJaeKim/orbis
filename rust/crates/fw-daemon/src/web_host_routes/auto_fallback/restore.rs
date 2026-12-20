//! Re-evaluate the actual fallback target after selection, before transport.
use super::*;
use crate::handoff_budget::restore_budget;
use crate::threads::{ThreadKey, profile::effective_policy};

#[derive(Clone)]
pub(crate) struct RestoreSource {
    pub(crate) store: Arc<Mutex<ThreadStore>>,
    pub(crate) id: String,
    pub(crate) provider: String,
}

impl ResolvedPromptRequest {
    pub(in crate::web_host_routes) fn trim_for_restore(&mut self, window: u64) -> Result<(), &'static str> {
        let (prefix, _) = crate::frozen_context::split_cli(&self.history);
        let budget = restore_budget(window, &self.prompt, prefix.len() as u64, self.attachments.len());
        cli_command_spec::trim_restore_history(&mut self.history, budget)
    }
}

impl RestoreSource {
    pub(in crate::web_host_routes) fn prepare(
        &self,
        req: &mut ResolvedPromptRequest,
        policy: &mut AutoRoutePolicy,
    ) -> Result<(), PromptError> {
        let unavailable = || PromptError::Unavailable("fallback_context_unavailable".into());
        let key = ThreadKey::parse(&self.id).map_err(|_| unavailable())?;
        let store = self.store.lock().map_err(|_| unavailable())?;
        let (profile, verified) = store
            .load_bookmark_with_profile(&key)
            .map_err(|_| unavailable())?;
        if profile.bindings.ml_claude_excluded == Some(true) {
            policy
                .task
                .get_or_insert_with(|| DispatchEvalRequest::inferred("", &[]))
                .touches_ml = Some(true);
        }
        let promote = |policy: &AutoRoutePolicy, model: &mut Option<String>| {
            if policy.ml_isolation() {
                let target = crate::runner::targets::ml_model(&req.provider)
                    .ok_or_else(|| PromptError::Unavailable("claude_ml_context_excluded".into()))?;
                *model = Some(target.to_owned());
            }
            Ok(())
        };
        promote(policy, &mut req.model)?;
        let initial = self.provider == req.provider;
        if req.history.is_empty() || (initial && !req.history.iter().any(|m| m.verified_handoff)) {
            return Ok(());
        }
        let global = store.context_policy().map_err(|_| unavailable())?;
        let effective = effective_policy(&global, Some(&profile)).effective_policy;
        let models = store.registry.list().map_err(|_| unavailable())?;
        if req.provider == "auto" {
            // The executor can try several concrete endpoints for one Auto attempt.
            policy.restore_windows = models.into_iter().filter_map(|m| {
                if !is_local_provider(&m.provider_id) && m.provider_id != COLAB_PROVIDER {
                    return None;
                }
                let window = m.capabilities.context_window_tokens?;
                let limit = effective.effective_window_tokens(window).unwrap_or(window);
                Some(((m.provider_id, m.model_id), limit))
            }).collect();
            return Ok(());
        }
        let provider = crate::model_registry::catalog_provider(&req.provider);
        let (prefix, history) = crate::frozen_context::split_cli(&req.history);
        let budget_for = |model: Option<&str>| {
            let model = model?;
            let window = models
                .iter()
                .find(|m| m.provider_id == provider && m.model_id == model)?
                .capabilities
                .context_window_tokens?;
            let window = effective.effective_window_tokens(window).unwrap_or(window);
            Some(restore_budget(window, &req.prompt, prefix.len() as u64, req.attachments.len()))
        };
        let Some(budget) = budget_for(req.model.as_deref()) else {
            return Ok(());
        };
        // Initial assembly has already selected the bookmark. Recheck the
        // concrete model after promotion without injecting a second copy.
        if initial {
            return cli_command_spec::trim_restore_history(&mut req.history, budget)
                .map_err(|code| PromptError::InvalidInput(code.into()));
        }
        if cli_command_spec::history_bytes(history.iter()) <= budget {
            return Ok(());
        }
        let verified = verified
            .filter(|_| effective.auto_restore_enabled)
            .ok_or_else(unavailable)?;
        let text = crate::harness_api::redact_text(&verified.prompt_context());
        req.inspect_outbound(policy);
        if let Some(task) = &mut policy.task {
            task.inspect_prompt(&text);
        }
        promote(policy, &mut req.model)?;
        let budget = budget_for(req.model.as_deref()).unwrap_or(budget);
        // Keep the frozen prefix, ordinary instructions and protected turns in order.
        // Build separately so a rejected attempt leaves the original history untouched.
        let mut required: Vec<_> = history.iter().filter(|m| m.protected()).cloned().collect();
        let summary = verified.bookmark.summary.trim();
        if !required.iter().any(|m| {
            m.verified_handoff
                // Assembly may append the complete digest-bearing bundle to a clear.
                && (m.content.strip_suffix(&text)
                    .is_some_and(|prefix| prefix.is_empty() || prefix.ends_with('\n'))
                    || (verified.is_summary_only()
                        && !summary.is_empty()
                        && m.content.trim() == summary))
        }) {
            required.push(ChatMessage {
                verified_handoff: true,
                ..ChatMessage::assistant(text)
            });
        }
        if cli_command_spec::protected_bytes(&required) > budget {
            return Err(PromptError::InvalidInput(
                "protected_context_too_large".into(),
            ));
        }
        req.history.truncate(req.history.len() - history.len());
        req.history.extend(required);
        Ok(())
    }
}
