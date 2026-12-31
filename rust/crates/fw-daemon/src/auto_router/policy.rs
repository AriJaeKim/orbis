use super::*;

/// A fallback can substitute the verified checkpoint only when the original history overflows.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) enum LoopbackHistory {
    #[default]
    Initial,
    Unavailable,
    Verified(Vec<crate::native_harness::ChatMessage>),
}

/// Routing tier resolved by `"auto"` dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoRouteTier {
    Local,
    Colab,
    Cloud,
}

impl AutoRouteTier {
    /// Canonical lowercase tier string (`"local"`, `"colab"`, or `"cloud"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Colab => "colab",
            Self::Cloud => "cloud",
        }
    }

    /// Infer the routing tier for a resolved provider identifier.
    #[must_use]
    pub fn from_provider(provider: &str) -> Self {
        if is_local_provider(provider) {
            Self::Local
        } else if provider == COLAB_PROVIDER {
            Self::Colab
        } else {
            Self::Cloud
        }
    }
}

/// Input, tool, and context capability constraints required for initial model selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ModelRequirements {
    pub(crate) requires_vision: bool,
    pub(crate) requires_raw_media: bool,
    pub(crate) requires_tools: bool,
    pub(crate) min_context_tokens: Option<u64>,
}

/// Policy and capability constraints applied during `"auto"` route selection.
#[derive(Debug, Clone, PartialEq)]
pub struct AutoRoutePolicy {
    pub(crate) task: Option<crate::dispatch_eval::DispatchEvalRequest>,
    pub(crate) claude_ml_context_isolation: bool,
    pub(crate) feedback: crate::model_registry::Feedback,
    pub(crate) revision: i64,
    pub(crate) delegate_mode: crate::auto_policy::AutoDelegateMode,
    pub is_high_risk: bool,
    pub requires_action_confirmation: bool,
    pub category: String,
    pub matched_rules: Vec<String>,
    pub allowed_providers: Vec<String>,
    pub max_concurrent_local_requests: usize,
    pub capability_scores: BTreeMap<(String, String), f64>,
    pub(crate) requirements: ModelRequirements,
    /// Recorded Auto attempts resolve the actual loopback model inside the executor.
    pub(crate) restore_windows: BTreeMap<(String, String), u64>,
    pub(crate) unregistered_window: Option<u64>,
    pub(crate) loopback_history: LoopbackHistory,
    pub(crate) drift: BTreeMap<(String, String), LiveSnapshot>,
    pub(crate) calibration: crate::calibration::Rankings,
    pub(crate) task_routing_applied: bool,
    pub(crate) managed: Option<fw_core::managed_policy::ManagedPolicy>,
}

impl Default for AutoRoutePolicy {
    fn default() -> Self {
        Self {
            is_high_risk: false,
            requires_action_confirmation: false,
            category: CATEGORY_GENERAL_CHAT.to_owned(),
            matched_rules: Vec::new(),
            allowed_providers: vec![
                LOCAL_PROVIDER_GENERIC.to_owned(),
                COLAB_PROVIDER.to_owned(),
                "cloud".to_owned(),
            ],
            max_concurrent_local_requests: MAX_CONCURRENT_LOCAL_REQUESTS,
            capability_scores: BTreeMap::new(),
            requirements: ModelRequirements::default(),
            restore_windows: BTreeMap::new(),
            unregistered_window: None,
            loopback_history: LoopbackHistory::Initial,
            drift: BTreeMap::new(),
            calibration: Default::default(),
            task: None,
            claude_ml_context_isolation: true,
            feedback: Default::default(),
            revision: 0,
            delegate_mode: Default::default(),
            task_routing_applied: false,
            managed: None,
        }
    }
}

fn provider_allowed(allowed: &[String], provider: &str) -> bool {
    if is_local_provider(provider) {
        allowed
            .iter()
            .any(|p| p == LOCAL_PROVIDER_GENERIC || p == provider)
    } else if provider == COLAB_PROVIDER {
        allowed.iter().any(|p| p == COLAB_PROVIDER)
    } else {
        allowed.iter().any(|p| {
            p == "cloud"
                || p == provider
                || (provider == "antigravity" && p == "gemini")
                || (provider == "gemini" && p == "antigravity")
        })
    }
}

pub(super) fn intersect_providers(base: &[String], selected: &[String]) -> Vec<String> {
    let mut common = Vec::new();
    for provider in selected.iter().chain(base) {
        if provider_allowed(base, provider)
            && provider_allowed(selected, provider)
            && !common.contains(provider)
        {
            common.push(provider.clone());
        }
    }
    common
}

impl AutoRoutePolicy {
    /// Both web and ad hoc Auto Mode use the same policy and snapshot at request time.
    pub(crate) fn from_stores(
        policy_store: Option<&crate::auto_policy::AutoPolicyStore>,
        eval_store: Option<&crate::provider_eval::ProviderEvalStore>,
        prompt: &str,
        touched_paths: &[String],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        let Ok(policy) = policy_store.map(|s| s.load()).transpose() else {
            let mut route = Self::fail_safe_cloud("auto_policy_unavailable");
            route.set_task_context(prompt, touched_paths);
            return route;
        };
        let policy = policy.unwrap_or_default();
        let profiles = eval_store.and_then(|s| s.load_profiles().ok());
        let classified = policy.classify_for_auto(policy_store, prompt, touched_paths);
        let mut route = Self::from_classification(&policy, classified, profiles.as_ref());
        route.set_task_context(prompt, touched_paths);
        if let Some(store) = policy_store
            && let Ok(state) = crate::toggles::ToggleStore::new(store.state_dir()).load()
        {
            route.claude_ml_context_isolation = state.safety_guardrails.claude_ml_context_isolation;
        }
        if policy.auto_adjust_capabilities
            && let Some(store) = eval_store
        {
            route.calibration = crate::calibration::Rankings::load(store.state_dir(), now);
            if let Ok(file) = store.drift().load()
                && file.config.enabled
            {
                for entry in file.models.values() {
                    let key = || (entry.provider.clone(), entry.model.clone());
                    let snapshot = || file.snapshot(entry, now.timestamp_millis());
                    if entry.task_kind == route.category {
                        route.drift.insert(key(), snapshot());
                    } else if route.category == CATEGORY_GENERAL_CHAT
                        && entry.task_kind == crate::model_drift::store::DEFAULT_TASK_KIND
                    {
                        // Uncategorized outcomes are a fallback only for general chat.
                        route.drift.entry(key()).or_insert_with(snapshot);
                    }
                }
            }
        }
        route
    }

    /// Build routing constraints from an [`AutoPolicy`], prompt + touched paths,
    /// and an optional [`ProviderCapabilitiesFile`].
    #[must_use]
    pub fn from_policy_and_prompt(
        policy: &AutoPolicy,
        prompt: &str,
        touched_paths: &[String],
        capabilities: Option<&ProviderCapabilitiesFile>,
    ) -> Self {
        let classified = policy.classify_for_auto(None, prompt, touched_paths);
        let mut route = Self::from_classification(policy, classified, capabilities);
        route.set_task_context(prompt, touched_paths);
        route
    }

    pub(crate) fn sync_ml_isolation(&mut self, state: Option<&crate::toggles::ToggleState>) {
        self.claude_ml_context_isolation =
            state.is_none_or(|s| s.safety_guardrails.claude_ml_context_isolation);
    }

    pub(crate) fn excludes_ml_endpoint(&self, provider: &str) -> bool {
        self.claude_ml_context_isolation
            && crate::runner::targets::ml_model(provider).is_none()
            && self.task.as_ref().is_some_and(|task| task.excludes_claude_endpoint(provider))
    }

    pub(crate) fn excludes_ml_target(&self, provider: &str, model: Option<&str>) -> bool {
        use crate::dispatch_eval::ml_isolation::is_claude_identifier;
        self.claude_ml_context_isolation && self.ml_isolation()
            && (is_claude_identifier(provider) || model.is_some_and(is_claude_identifier))
            && !crate::runner::targets::ml_target(provider, model.unwrap_or_default())
    }

    pub(crate) fn explicit_ml_exclusion(
        &self,
        provider: &str,
        model: Option<&str>,
    ) -> Option<&'static str> {
        if self.excludes_ml_target(provider, model) {
            Some("claude_ml_context_excluded")
        } else if self.claude_ml_context_isolation
            && self.ml_isolation()
            && !crate::runner::targets::ml_target(provider, model.unwrap_or_default())
        {
            Some("ml_provider_excluded")
        } else {
            None
        }
    }

    pub(crate) fn set_task_context(&mut self, prompt: &str, touched_paths: &[String]) {
        let mut task = crate::dispatch_eval::DispatchEvalRequest::inferred(&self.category, touched_paths);
        task.inspect_prompt(prompt);
        self.task = Some(task);
    }

    pub(crate) fn from_classification(
        policy: &AutoPolicy,
        classified: AutoClassification,
        capabilities: Option<&ProviderCapabilitiesFile>,
    ) -> Self {
        let classification = classified.response;
        let is_high_risk = classification.risk_level == PolicyRiskLevel::High;
        let providers = |id: &str| {
            policy
                .categories
                .iter()
                .find(|c| c.id == id)
                .map(|c| &c.allowed_providers)
        };
        let allowed_providers = match providers(&classification.suggested_category) {
            Some(selected) if !is_high_risk => {
                if let Some(original) = classified.original_category.as_deref()
                    && original != classification.suggested_category
                {
                    // Intersect endpoints, including tier wildcards and provider aliases.
                    providers(original)
                        .map(|base| intersect_providers(base, selected))
                        .unwrap_or_default()
                } else {
                    selected.clone()
                }
            }
            _ => vec!["cloud".to_owned()],
        };
        let capability_scores = capabilities
            .map(|file| {
                file.profiles
                    .values()
                    .map(|p| ((p.provider.clone(), p.model.clone()), p.overall_score))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            is_high_risk,
            requires_action_confirmation: classification.requires_action_confirmation,
            category: classification.suggested_category,
            matched_rules: classification.matched_rules,
            allowed_providers,
            max_concurrent_local_requests: policy.resource_guards.max_concurrent_local_requests
                as usize,
            capability_scores,
            revision: policy.updated_at_ms,
            delegate_mode: policy.auto_delegate_mode,
            ..Self::default()
        }
    }

    /// Fail-safe cloud-only policy used when `AutoPolicyStore` is corrupt or unavailable.
    #[must_use]
    pub fn fail_safe_cloud(reason_rule: &str) -> Self {
        Self {
            is_high_risk: true,
            requires_action_confirmation: true,
            category: CATEGORY_HIGH_RISK_SENSITIVE.to_owned(),
            matched_rules: vec![reason_rule.to_owned()],
            allowed_providers: vec!["cloud".to_owned()],
            ..Self::default()
        }
    }

    /// Returns `true` when `tier` is permitted by this policy (high-risk permits Cloud only).
    #[must_use]
    pub fn allows_tier(&self, tier: AutoRouteTier) -> bool {
        if self.is_high_risk {
            return tier == AutoRouteTier::Cloud;
        }
        match tier {
            AutoRouteTier::Local => self
                .allowed_providers
                .iter()
                .any(|p| p == LOCAL_PROVIDER_GENERIC || is_local_provider(p)),
            AutoRouteTier::Colab => self.allowed_providers.iter().any(|p| p == COLAB_PROVIDER),
            AutoRouteTier::Cloud => self.allowed_providers.iter().any(|p| {
                p == "cloud" || matches!(p.as_str(), "claude" | "codex" | "gemini" | "antigravity")
            }),
        }
    }

    /// Returns `true` when a specific loopback/cloud provider ID is permitted by this policy.
    #[must_use]
    pub fn allows_endpoint(&self, provider: &str) -> bool {
        if !crate::managed::allows(self.managed.as_ref(), provider)
            || self.excludes_ml_endpoint(provider)
            || (self.claude_ml_context_isolation
                && self.ml_isolation()
                && crate::runner::targets::ml_model(provider).is_none())
        {
            return false;
        }
        if self.is_high_risk {
            return !is_local_provider(provider) && provider != COLAB_PROVIDER;
        }
        provider_allowed(&self.allowed_providers, provider)
    }

    pub(crate) fn ml_isolation(&self) -> bool {
        self.matched_rules.iter().any(|rule| rule == "ml_isolation")
            || self.task.as_ref().is_some_and(crate::dispatch_eval::DispatchEvalRequest::has_ml_context)
    }

    pub(crate) fn apply_delegate_constraints(
        &mut self, ml: bool, task: &crate::dispatch_eval::DispatchEvalRequest,
    ) {
        if ml {
            self.matched_rules.push("ml_isolation".into());
        }
        self.is_high_risk |= crate::dispatch_eval::resolve_risk(task).0 == crate::dispatch_eval::RiskLevel::High;
    }

    pub(crate) fn needs_delegate_approval(&self) -> bool {
        self.requires_action_confirmation || self.is_high_risk
    }

    /// Lookup evaluated `overall_score` for `(provider, model)` if recorded.
    #[must_use]
    pub fn capability_score(&self, provider: &str, model: &str) -> Option<f64> {
        self.capability_scores
            .get(&(provider.to_owned(), model.to_owned()))
            .copied()
    }

    /// Returns `true` if the candidate has no recorded capability profile (fail-soft)
    /// or its evaluated `overall_score` meets [`MIN_AUTO_CAPABILITY_SCORE`].
    #[must_use]
    pub fn is_candidate_capable(&self, provider: &str, model: &str) -> bool {
        self.capability_score(provider, model)
            .is_none_or(|score| score.is_finite() && score >= MIN_AUTO_CAPABILITY_SCORE)
    }

    pub(crate) fn drift_score(&self, provider: &str, model: &str, prior: f64) -> f64 {
        if self.drift.is_empty() {
            return prior;
        }
        let live = self.drift.get(&(provider.to_owned(), model.to_owned()));
        effective_capability_score(prior, live)
    }

    /// Filter candidates by `allows_endpoint` + [`MIN_AUTO_CAPABILITY_SCORE`] and
    /// stable-sort higher-scoring candidates ahead of lower-scoring ones within a tier.
    pub fn order_tier_candidates<'a, T>(
        &self,
        candidates: impl IntoIterator<Item = &'a T>,
        provider_of: impl Fn(&T) -> &str,
        model_of: impl Fn(&T) -> &str,
        model_override: Option<&str>,
    ) -> Vec<&'a T> {
        let mut scored: Vec<(&'a T, f64)> = candidates
            .into_iter()
            .filter_map(|item| {
                let provider = provider_of(item);
                let model = model_override.unwrap_or_else(|| model_of(item));
                if !self.allows_endpoint(provider) || !self.is_candidate_capable(provider, model) {
                    return None;
                }
                let score = self
                    .capability_score(provider, model)
                    .filter(|s| s.is_finite())
                    .unwrap_or(BASELINE_OUTCOME_SCORE);
                // Drift can reorder peers, never change the capability floor or a pin.
                let score = if model_override.is_none() {
                    self.drift_score(provider, model, score)
                } else {
                    score
                };
                Some((item, score))
            })
            .collect();
        scored.sort_by(|(_, a), (_, b)| b.total_cmp(a));
        for peers in scored.chunk_by_mut(|a, b| a.1 == b.1) {
            self.calibration.break_tie(peers, |(item, _)| {
                (
                    provider_of(item).to_owned(),
                    model_override.unwrap_or_else(|| model_of(item)).to_owned(),
                )
            });
        }
        scored.into_iter().map(|(item, _)| item).collect()
    }
}

/// Resolve `"auto"` routing in strict priority order:
/// 1. Healthy, non-saturated local endpoint (`qwen4` / `bonsai` / `local`)
/// 2. Active, healthy Colab endpoint within CU budget
/// 3. Cloud auto-selection (`gemini` / `claude` / `codex`)
///
/// Resolve `"auto"` routing honoring [`AutoRoutePolicy`] (`is_high_risk`, category
/// `allowed_providers`, dynamic `max_concurrent_local_requests`, and
/// [`MIN_AUTO_CAPABILITY_SCORE`] capability filtering/ranking).
pub fn resolve_auto_route_with_policy(
    endpoints: &[AutoRouteEndpoint],
    probe: &CachedLoopbackHealthProbe,
    concurrency: &LocalConcurrencyTracker,
    colab_checker: &dyn ColabAvailabilityChecker,
    cloud_selector: &dyn CloudAutoSelector,
    policy: &AutoRoutePolicy,
    now: Instant,
) -> Result<AutoRouteTarget, &'static str> {
    if policy.allows_tier(AutoRouteTier::Local) {
        let local_candidates = policy.order_tier_candidates(
            endpoints.iter().filter(|e| is_local_provider(&e.provider)),
            |e| e.provider.as_str(),
            |e| e.model.as_str(),
            None,
        );
        for ep in local_candidates {
            if concurrency.is_available_with_limit(&ep.base_url, policy.max_concurrent_local_requests)
                && probe.is_healthy_at(&ep.base_url, now)
            {
                return Ok(AutoRouteTarget::Local {
                    provider: ep.provider.clone(),
                    base_url: ep.base_url.clone(),
                    model: ep.model.clone(),
                });
            }
        }
    }

    if policy.allows_tier(AutoRouteTier::Colab)
        && colab_checker.is_colab_available()
        && concurrency.is_colab_available()
    {
        let colab_candidates = policy.order_tier_candidates(
            endpoints.iter().filter(|e| e.provider == COLAB_PROVIDER),
            |e| e.provider.as_str(),
            |e| e.model.as_str(),
            None,
        );
        for ep in colab_candidates {
            if probe.is_healthy_at(&ep.base_url, now) {
                return Ok(AutoRouteTarget::Colab {
                    base_url: ep.base_url.clone(),
                    model: ep.model.clone(),
                });
            }
        }
    }

    if policy.allows_tier(AutoRouteTier::Cloud) {
        let (provider, model) = cloud_selector.select_cloud()?;
        return Ok(AutoRouteTarget::Cloud { provider, model });
    }

    Err("no_eligible_provider")
}
