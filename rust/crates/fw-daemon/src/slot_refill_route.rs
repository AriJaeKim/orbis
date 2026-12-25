use super::*;
use crate::{
    auto_policy::{AutoDelegateMode, AutoPolicy, AutoPolicyStore},
    auto_router::AutoRoutePolicy,
    dispatch_eval::{TaskKind, TierSelection},
    runner::SessionService,
};

pub(super) struct Selection {
    pub model: String,
    pub effort: Option<crate::dispatch_eval::EffortLevel>,
    pub revision: String,
    pub position: (String, i64),
    pub refill_mode: fw_core::elastic_pools::RefillMode,
}

pub(super) struct Routes<'a> {
    store: AutoPolicyStore,
    pub cursor: Option<(String, i64)>,
    policy: Option<AutoPolicy>,
    toggles: &'a ToggleState,
    status: &'a Value,
    pub providers: &'a Value,
    pub sample_heavy: fn() -> Option<usize>,
    pub rows_left: usize,
    sessions: Option<&'a SessionService>,
    pub checks: crate::worktrees::RefillChecks,
    pub selected: BTreeMap<String, Selection>,
    /// Queued work goes to a burn provider, including work skipped because the pool is full.
    pub burn_queued: bool,
    /// Providers eligible for `RefillMode::BurnUntilOnPace` (explicit burn or `CatchUp`).
    pub burn_eligible: std::collections::BTreeSet<String>,
    /// Pace-deficit / headroom weights for multi-provider balancing.
    pub burn_weights: BTreeMap<String, u64>,
    /// Number of tasks assigned to each provider during this refill pass.
    pub burn_assigned: BTreeMap<String, u64>,
    /// True when no claimable backlog work exists globally.
    pub empty_backlog: bool,
    /// Set only when project pools are saved.
    pub budget: Option<pools::Budget>,
    pub resting: pools::Resting,
}

impl<'a> Routes<'a> {
    #[cfg(test)]
    pub fn new(
        dir: &Path,
        toggles: &'a ToggleState,
        status: &'a Value,
        sessions: Option<&'a SessionService>,
    ) -> Self {
        Self {
            sample_heavy: || Some(0),
            ..Self::with_store(AutoPolicyStore::new(dir), toggles, status, &status["providers"], sessions)
        }
    }

    pub fn with_store(
        store: AutoPolicyStore,
        toggles: &'a ToggleState,
        status: &'a Value,
        providers: &'a Value,
        sessions: Option<&'a SessionService>,
    ) -> Self {
        let policy = store.load().ok();
        Self {
            store,
            cursor: None,
            policy,
            toggles,
            status,
            providers,
            sample_heavy: jobs::sample,
            rows_left: MAX_SCAN_ROWS,
            sessions,
            checks: Default::default(),
            selected: BTreeMap::new(),
            burn_queued: false,
            burn_eligible: Default::default(),
            burn_weights: BTreeMap::new(),
            burn_assigned: BTreeMap::new(),
            empty_backlog: false,
            budget: None,
            resting: Default::default(),
        }
    }

    pub fn available(&self, provider: &str) -> bool {
        // Keep the meter key for pacing, but check the canonical runner target.
        let Ok(target) = crate::runner::delegate_provider(provider) else {
            return false;
        };
        let provider = target.as_str();
        self.sessions.is_none_or(|svc| {
            svc.delegate_policy(Some(provider)).is_ok()
                && svc.thread_store().lock().is_ok_and(|store| {
                    SessionService::check_stream_limits(&store, self.toggles, provider, None).is_ok()
                })
        })
    }

    pub fn admission(&self, toggles: &ToggleState, prompt: &str) -> Option<AutoRoutePolicy> {
        // Reload mutable grants while retaining the startup-frozen security flags.
        self.classify_with(toggles, &self.store.load().ok()?, prompt)
    }

    fn classify(&self, admitted: &AutoPolicy, prompt: &str) -> Option<AutoRoutePolicy> {
        self.classify_with(self.toggles, admitted, prompt)
    }

    fn classify_with(&self, t: &ToggleState, admitted: &AutoPolicy, prompt: &str) -> Option<AutoRoutePolicy> {
        if t.auto_delegation.as_ref().is_some_and(|d| !d.enabled)
            || admitted.auto_delegate_mode == AutoDelegateMode::Off
            || self.store.frozen_security_flags().requires_confirmation(prompt, &[]).ok()?
        {
            return None;
        }
        let classified = admitted.classify_for_auto(Some(&self.store), prompt, &[]);
        let mut policy = AutoRoutePolicy::from_classification(admitted, classified, None);
        policy.sync_ml_isolation(Some(t));
        policy.set_task_context(prompt, &[]);
        let mut task = policy.task.take()?;
        task.task_kind = TaskKind::Implementation;
        policy.apply_delegate_constraints(task.has_ml_context(), &task);
        policy.task = Some(task);
        (!policy.needs_delegate_approval()).then_some(policy)
    }

    pub fn select(
        &mut self,
        id: &str,
        prompt: &str,
        revision: String,
        position: (String, i64),
        snapshot: &SlotSnapshot,
        refill_mode: fw_core::elastic_pools::RefillMode,
    ) -> Option<String> {
        let t = self.toggles;
        let admitted = self.policy.as_ref()?;
        let mut policy = self.classify(admitted, prompt)?;
        let task = policy.task.take()?;
        let now = chrono::Utc::now();
        if admitted.auto_adjust_capabilities {
            policy.feedback =
                crate::model_registry::Feedback::load(self.store.state_dir(), task.task_kind, now);
        }
        policy.task = Some(task);
        let pin = t
            .default_schedule_provider
            .as_deref()
            .filter(|p| *p != "auto");
        let mut rule = crate::auto_task_routing::resolve_task(&t.auto_routing_rules, prompt, &policy);
        let model_pin = t.default_schedule_model.as_deref()
            .filter(|m| !m.is_empty() && *m != "auto");
        if let Some(model) = model_pin {
            rule.model = model.to_owned();
            if rule.pinned_model().is_none() {
                // Cross-tier pins need the destination tier's effort and eligibility checks.
                rule = crate::auto_task_routing::default_rules().into_iter().find_map(|mut r| {
                    r.model = model.to_owned();
                    r.pinned_model().map(|_| r)
                })?;
            }
        }
        let decision = crate::web_host_routes::evaluate_worker(
            &crate::http::Snapshot {
                status: self.status,
                providers: self.providers,
            },
            None,
            now,
            TierSelection {
                tier: Some(rule.tier.model_tier()),
                rule: Some(&rule),
                policy: Some(&policy),
                is_orchestrator: false,
            },
            false,
        );
        if !decision.allowed {
            return None;
        }
        let choices = std::iter::once((decision.provider?, decision.model?, decision.effort))
            .chain(
                decision
                    .eligible_fallbacks
                    .into_iter()
                    .map(|r| (r.provider, r.model, Some(r.effort))),
            );
        let burn_only = refill_mode == fw_core::elastic_pools::RefillMode::BurnUntilOnPace;
        let mut valid: Vec<(&'static str, String, Option<crate::dispatch_eval::EffortLevel>)> =
            Vec::new();
        for (kind, model, effort) in choices {
            let provider = kind.as_str();
            if pin.is_some_and(|p| {
                p != provider
                    && !crate::web_host_routes::provider_name_aliases(provider).contains(&p)
            }) || snapshot.provider_gates.get(provider) != Some(&ProviderGateDecision::Allow)
                || !self.available(provider)
            {
                continue;
            }
            if burn_only && !self.burn_eligible.contains(provider) {
                continue;
            }
            if model_pin.is_some_and(|pin| pin != model) {
                continue;
            }
            if policy.claude_ml_context_isolation
                && policy.ml_isolation()
                && !crate::runner::targets::ml_target(provider, &model)
            {
                continue;
            }
            if !valid.iter().any(|(existing, _, _)| *existing == provider) {
                valid.push((provider, model, effort));
            }
        }
        if valid.is_empty() {
            return None;
        }
        let chosen_idx = if pin.is_none() && model_pin.is_none() {
            let burn_candidates: Vec<(usize, &str, u64)> = valid
                .iter()
                .enumerate()
                .filter(|(_, (provider, _, _))| self.burn_eligible.contains(*provider))
                .map(|(idx, (provider, _, _))| {
                    let weight = self.burn_weights.get(*provider).copied().unwrap_or(1);
                    (idx, *provider, weight)
                })
                .collect();
            if burn_candidates.len() >= 2 {
                let weighted: Vec<(&str, u64)> =
                    burn_candidates.iter().map(|&(_, p, w)| (p, w)).collect();
                pacing::select_balanced_provider(&weighted, &self.burn_assigned)
                    .map(|pos| burn_candidates[pos].0)
                    .unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };
        let (provider, model, effort) = valid.swap_remove(chosen_idx);
        if self.burn_eligible.contains(provider) {
            *self.burn_assigned.entry(provider.to_owned()).or_default() += 1;
        }
        self.selected.insert(
            id.to_owned(),
            Selection {
                model,
                effort,
                revision,
                position,
                refill_mode,
            },
        );
        Some(provider.to_owned())
    }
}
