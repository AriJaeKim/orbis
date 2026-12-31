//! Re-evaluate the actual fallback target after selection, before transport.
use super::*;
use crate::auto_router::LoopbackHistory;
use crate::handoff_budget::restore_budget;
use crate::threads::{ThreadKey, profile::effective_policy};

#[derive(Clone)]
pub(crate) struct RestoreSource {
    pub(crate) store: Arc<Mutex<ThreadStore>>,
    pub(crate) id: String,
    pub(crate) provider: String,
}

impl ResolvedPromptRequest {
    /// A named native target and a pooled endpoint must check the same concrete model.
    pub(in crate::web_host_routes) fn for_endpoint(
        &self,
        policy: Option<&AutoRoutePolicy>,
        provider: &str,
        model: &str,
    ) -> Result<std::borrow::Cow<'_, Self>, PromptError> {
        let Some(policy) = policy else { return Ok(std::borrow::Cow::Borrowed(self)) };
        let key = context_provider(provider, model);
        let window = policy.restore_windows.get(&(key.to_owned(), model.to_owned()))
            .copied().or(policy.unregistered_window);
        let Some(window) = window else { return Ok(std::borrow::Cow::Borrowed(self)) };
        let mut candidate = self.clone();
        candidate.fit_loopback(window, &policy.loopback_history)?;
        Ok(std::borrow::Cow::Owned(candidate))
    }

    fn fit_loopback(
        &mut self,
        window: u64,
        plan: &LoopbackHistory,
    ) -> Result<(), PromptError> {
        if matches!(plan, LoopbackHistory::Initial) {
            return self.trim_for_restore(window).map_err(|code| PromptError::InvalidInput(code.into()));
        }
        let (prefix, history) = crate::frozen_context::split_cli(&self.history);
        let budget = restore_budget(window, &self.prompt, prefix.len() as u64, self.attachments.len());
        if cli_command_spec::history_bytes(history.iter()) <= budget {
            return Ok(());
        }
        let LoopbackHistory::Verified(required) = plan else {
            return Err(PromptError::Unavailable("fallback_context_unavailable".into()));
        };
        self.substitute(required, budget)
    }

    fn substitute(&mut self, required: &[ChatMessage], budget: usize) -> Result<(), PromptError> {
        if cli_command_spec::protected_bytes(required) > budget {
            return Err(PromptError::InvalidInput("protected_context_too_large".into()));
        }
        let (_, history) = crate::frozen_context::split_cli(&self.history);
        self.history.truncate(self.history.len() - history.len());
        self.history.extend_from_slice(required);
        Ok(())
    }

    /// Trim history that `window` no longer holds after the prompt grew.
    pub(in crate::web_host_routes) fn refit_history(&mut self, window: u64) -> Result<(), &'static str> {
        let (prefix, history) = crate::frozen_context::split_cli(&self.history);
        let budget = restore_budget(window, &self.prompt, prefix.len() as u64, self.attachments.len());
        if cli_command_spec::history_bytes(history.iter()) <= budget {
            return Ok(());
        }
        cli_command_spec::trim_restore_history(&mut self.history, budget)
    }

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
        self.prepare_candidate(req, policy, self.provider == req.provider)
    }

    pub(in crate::web_host_routes) fn prepare_candidate(
        &self,
        req: &mut ResolvedPromptRequest,
        policy: &mut AutoRoutePolicy,
        initial: bool,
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
            if policy.claude_ml_context_isolation
                && policy.ml_isolation()
                && !crate::runner::targets::ml_target(
                    &req.provider,
                    model.as_deref().unwrap_or_default(),
                )
            {
                let target = crate::runner::targets::ml_model(&req.provider)
                    .ok_or_else(|| PromptError::Unavailable("claude_ml_context_excluded".into()))?;
                *model = Some(target.to_owned());
            }
            Ok(())
        };
        promote(policy, &mut req.model)?;
        if req.history.is_empty() || (initial && !req.history.iter().any(ChatMessage::protected)) {
            return Ok(());
        }
        let global = store.context_policy().map_err(|_| unavailable())?;
        let effective = effective_policy(&global, Some(&profile)).effective_policy;
        let models = store.registry.list().map_err(|_| unavailable())?;
        let (prefix, history) = crate::frozen_context::split_cli(&req.history);
        let verified = verified.filter(|v| effective.auto_restore_enabled && !v.is_context_reset());
        let fallback_window = unregistered_window(&effective);
        policy.unregistered_window = fallback_window;
        policy.loopback_history = if initial {
            LoopbackHistory::Initial
        } else {
            // Only an overflowing endpoint needs the bookmark. An ineligible
            // bookmark must not disqualify a larger endpoint that fits as-is.
            verified.as_ref().map(|v| replacement(history, v))
                .filter(|required| {
                    !policy.claude_ml_context_isolation
                        || !required.iter().any(ChatMessage::has_ml_context)
                })
                .map_or(LoopbackHistory::Unavailable, LoopbackHistory::Verified)
        };
        if matches!(req.provider.as_str(), "auto" | "local" | "colab") {
            // The executor can try several concrete endpoints for one Auto attempt.
            policy.restore_windows = models.into_iter().filter_map(|m| {
                if !is_local_provider(&m.provider_id) && m.provider_id != COLAB_PROVIDER {
                    return None;
                }
                let window = m.capabilities.context_window_tokens?;
                let limit = effective.effective_window_tokens(window).unwrap_or(window).min(window);
                Some(((m.provider_id, m.model_id), limit))
            }).collect();
            return Ok(());
        }
        policy.restore_windows = models.iter().filter_map(|m| {
            if m.provider_id != context_provider(&req.provider, &m.model_id) {
                return None;
            }
            let window = m.capabilities.context_window_tokens?;
            let limit = effective.effective_window_tokens(window).unwrap_or(window).min(window);
            Some(((m.provider_id.clone(), m.model_id.clone()), limit))
        }).collect();
        let budget_for = |model: Option<&str>| {
            let effective_model = match model {
                Some(m) if !m.is_empty() && !m.eq_ignore_ascii_case("auto") => Some(m),
                _ if matches!(req.provider.as_str(), "agy" | "gemini" | "antigravity") => {
                    Some(AGY_DEFAULT_MODEL)
                }
                _ => None,
            };
            let window = effective_model.and_then(|model| {
                let provider = context_provider(&req.provider, model);
                let limit = models.iter()
                    .find(|m| m.provider_id == provider && m.model_id == model)?
                    .capabilities.context_window_tokens?;
                Some(effective.effective_window_tokens(limit).unwrap_or(limit).min(limit))
            }).or(fallback_window)?;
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
        let required = replacement(history, &verified.ok_or_else(unavailable)?);
        req.inspect_outbound(policy);
        if required.iter().any(ChatMessage::has_ml_context)
            && let Some(task) = &mut policy.task
        {
            task.touches_ml = Some(true);
        }
        promote(policy, &mut req.model)?;
        let budget = budget_for(req.model.as_deref()).unwrap_or(budget);
        req.substitute(&required, budget)
    }
}

fn unregistered_window(policy: &crate::context_policy::ContextPolicy) -> Option<u64> {
    policy.context_window_k_tokens?;
    policy.effective_window_tokens(crate::handoff_budget::DEFAULT_CONTEXT_WINDOW)
}

#[test]
fn unregistered_window_uses_the_policy_clamp_for_subminimum_input() {
    let policy = crate::context_policy::ContextPolicy {
        auto_select_window: Some(false), context_window_k_tokens: Some(4), ..Default::default()
    };
    assert_eq!(unregistered_window(&policy), policy.effective_window_tokens(128_000));
    assert!(unregistered_window(&policy).is_some_and(|window| window < 128_000));
}

fn replacement(
    history: &[ChatMessage],
    verified: &crate::threads::bookmark::VerifiedBookmark,
) -> Vec<ChatMessage> {
    let text = crate::harness_api::redact_text(&verified.prompt_context());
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
    required
}
