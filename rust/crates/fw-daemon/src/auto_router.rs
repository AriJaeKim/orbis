//! Local-first -> Colab -> Cloud `"auto"` provider routing for `fw-daemon`.
//!
//! Pure-std + existing workspace crates (`#![forbid(unsafe_code)]`, zero new deps).
//!
//! Routing order when `provider == "auto"` (and no explicit cloud model is pinned):
//! 1. Healthy local inference servers (`qwen4` `:8096`, `bonsai` `:8089`), respecting
//!    [`MAX_CONCURRENT_LOCAL_REQUESTS`] (`1` per server) so local VRAM never OOMs.
//! 2. Active, healthy Colab loopback server (`colab`) within CU budget.
//! 3. Cloud auto-selection (`gemini` / `claude` / `codex`).

#![forbid(unsafe_code)]

use crate::{
    auto_policy::{
        AutoClassification, AutoDelegateMode, AutoPolicy, CATEGORY_GENERAL_CHAT,
        CATEGORY_HIGH_RISK_SENSITIVE, CATEGORY_TESTING_VERIFICATION, ClassifyPromptResponse,
        PeerRole, RiskLevel as PolicyRiskLevel, validate_peer_id,
    },
    model_drift::routing::{LiveSnapshot, effective_capability_score},
    provider_eval::{BASELINE_OUTCOME_SCORE, ProviderCapabilitiesFile},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

/// Minimum evaluated `overall_score` required for a local or Colab candidate
/// to be eligible for `"auto"` routing when a capability profile exists.
pub const MIN_AUTO_CAPABILITY_SCORE: f64 = 0.35;

/// Bounded loopback health-probe timeout in milliseconds.
pub const LOCAL_PROBE_TIMEOUT_MS: u64 = 400;
/// Cache TTL for loopback health-probe results in seconds.
pub const LOCAL_PROBE_TTL_SECS: u64 = 15;
/// Per-server concurrency cap for local LLM servers so local VRAM never OOMs.
pub const MAX_CONCURRENT_LOCAL_REQUESTS: usize = 1;
/// Global concurrency cap for Colab inference requests so concurrent prompts never
/// pile onto a busy Colab tunnel and hit `prompt_timeout`.
pub const MAX_CONCURRENT_COLAB_REQUESTS: usize = 1;

pub const LOCAL_PROVIDER_QWEN4: &str = "qwen4";
pub const LOCAL_PROVIDER_BONSAI: &str = "bonsai";
pub const LOCAL_PROVIDER_GENERIC: &str = "local";
pub const COLAB_PROVIDER: &str = "colab";

/// Returns `true` if `provider` identifies a local LLM inference server.
#[must_use]
pub fn is_local_provider(provider: &str) -> bool {
    matches!(
        provider,
        LOCAL_PROVIDER_QWEN4 | LOCAL_PROVIDER_BONSAI | LOCAL_PROVIDER_GENERIC
    )
}

/// Extract port from a strict `http://127.0.0.1:<port>` URL.
#[must_use]
pub fn parse_loopback_port(url: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://127.0.0.1:")?;
    let port_str = rest.split('/').next().unwrap_or_default();
    if port_str.is_empty()
        || !port_str.bytes().all(|b| b.is_ascii_digit())
        || rest.contains('@')
        || rest
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    port_str.parse::<u16>().ok().filter(|p| *p > 0)
}

/// Injectable loopback health probe so routing is deterministic and testable without real sockets.
pub trait LoopbackHealthProbe: Send + Sync {
    fn is_healthy(&self, base_url: &str, timeout: Duration) -> bool;
}

/// Production loopback health probe using a bounded TCP connect to `127.0.0.1:<port>`.
#[derive(Debug, Default)]
pub struct TcpLoopbackHealthProbe;

impl LoopbackHealthProbe for TcpLoopbackHealthProbe {
    fn is_healthy(&self, base_url: &str, timeout: Duration) -> bool {
        let Some(port) = parse_loopback_port(base_url) else {
            return false;
        };
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        TcpStream::connect_timeout(&addr, timeout).is_ok()
    }
}

/// TTL-cached wrapper around a [`LoopbackHealthProbe`].
pub struct CachedLoopbackHealthProbe {
    inner: Arc<dyn LoopbackHealthProbe>,
    timeout: Duration,
    ttl: Duration,
    cache: Mutex<HashMap<String, (bool, Instant)>>,
}

impl std::fmt::Debug for CachedLoopbackHealthProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedLoopbackHealthProbe")
            .field("timeout", &self.timeout)
            .field("ttl", &self.ttl)
            .finish()
    }
}

impl CachedLoopbackHealthProbe {
    #[must_use]
    pub fn new(inner: Arc<dyn LoopbackHealthProbe>, timeout: Duration, ttl: Duration) -> Self {
        Self {
            inner,
            timeout,
            ttl,
            cache: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn with_defaults(inner: Arc<dyn LoopbackHealthProbe>) -> Self {
        Self::new(
            inner,
            Duration::from_millis(LOCAL_PROBE_TIMEOUT_MS),
            Duration::from_secs(LOCAL_PROBE_TTL_SECS),
        )
    }

    /// Check endpoint health using `now` for TTL cache evaluation.
    pub fn is_healthy_at(&self, base_url: &str, now: Instant) -> bool {
        {
            let guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(&(healthy, checked_at)) = guard.get(base_url)
                && now.saturating_duration_since(checked_at) < self.ttl
            {
                return healthy;
            }
        }
        let healthy = self.inner.is_healthy(base_url, self.timeout);
        let mut guard = self
            .cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert(base_url.to_owned(), (healthy, now));
        healthy
    }

    /// Check endpoint health using [`Instant::now`].
    pub fn is_healthy(&self, base_url: &str) -> bool {
        self.is_healthy_at(base_url, Instant::now())
    }
}

/// Live occupancy snapshot of single-slot Local LLM and Colab provider work slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderSlotSnapshot {
    pub local_in_flight: usize,
    pub colab_in_flight: usize,
    pub max_concurrent: usize,
    pub max_concurrent_local: usize,
    pub max_concurrent_colab: usize,
}

#[derive(Debug, Default)]
struct ConcurrencyState {
    local_in_flight: HashMap<String, usize>,
    colab_in_flight: usize,
}

/// Per-server local LLM and global Colab in-flight request tracker enforcing
/// [`MAX_CONCURRENT_LOCAL_REQUESTS`] per local endpoint and [`MAX_CONCURRENT_COLAB_REQUESTS`] for Colab.
#[derive(Debug)]
pub struct LocalConcurrencyTracker {
    max_concurrent: usize,
    max_concurrent_colab: usize,
    state: Mutex<ConcurrencyState>,
}

impl Default for LocalConcurrencyTracker {
    fn default() -> Self {
        Self::new(MAX_CONCURRENT_LOCAL_REQUESTS)
    }
}

impl LocalConcurrencyTracker {
    #[must_use]
    pub fn new(max_concurrent: usize) -> Self {
        Self::with_limits(max_concurrent, MAX_CONCURRENT_COLAB_REQUESTS)
    }

    /// Construct a tracker with explicit per-local-server and global-Colab concurrency caps.
    #[must_use]
    pub fn with_limits(max_concurrent_local: usize, max_concurrent_colab: usize) -> Self {
        Self {
            max_concurrent: max_concurrent_local,
            max_concurrent_colab,
            state: Mutex::new(ConcurrencyState::default()),
        }
    }

    /// Configured default maximum concurrent in-flight requests per local server.
    #[must_use]
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    /// Configured maximum concurrent in-flight requests for Colab.
    #[must_use]
    pub fn max_concurrent_colab(&self) -> usize {
        self.max_concurrent_colab
    }

    /// Current in-flight request count for local endpoint `base_url`.
    #[must_use]
    pub fn in_flight_count(&self, base_url: &str) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_in_flight
            .get(base_url)
            .copied()
            .unwrap_or(0)
    }

    /// Total in-flight requests across all local LLM endpoints.
    #[must_use]
    pub fn local_in_flight_total(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .local_in_flight
            .values()
            .copied()
            .sum()
    }

    /// Current in-flight request count for Colab.
    #[must_use]
    pub fn colab_in_flight_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .colab_in_flight
    }

    /// Atomic snapshot of active local and Colab slot occupancy.
    #[must_use]
    pub fn snapshot(&self) -> ProviderSlotSnapshot {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let local_in_flight = guard.local_in_flight.values().copied().sum();
        ProviderSlotSnapshot {
            local_in_flight,
            colab_in_flight: guard.colab_in_flight,
            max_concurrent: self.max_concurrent.min(self.max_concurrent_colab),
            max_concurrent_local: self.max_concurrent,
            max_concurrent_colab: self.max_concurrent_colab,
        }
    }

    /// Returns `true` when `base_url` is below `self.max_concurrent`.
    #[must_use]
    pub fn is_available(&self, base_url: &str) -> bool {
        self.is_available_with_limit(base_url, self.max_concurrent)
    }

    /// Returns `true` when `base_url` is below `max_concurrent`.
    #[must_use]
    pub fn is_available_with_limit(&self, base_url: &str, max_concurrent: usize) -> bool {
        self.in_flight_count(base_url) < max_concurrent
    }

    /// Returns `true` when Colab is below `self.max_concurrent_colab`.
    #[must_use]
    pub fn is_colab_available(&self) -> bool {
        self.is_colab_available_with_limit(self.max_concurrent_colab)
    }

    /// Returns `true` when Colab is below `max_concurrent`.
    #[must_use]
    pub fn is_colab_available_with_limit(&self, max_concurrent: usize) -> bool {
        self.colab_in_flight_count() < max_concurrent
    }

    /// Try to acquire an in-flight slot for `base_url` using `self.max_concurrent`.
    /// Returns `None` when saturated.
    pub fn try_acquire(self: &Arc<Self>, base_url: &str) -> Option<LocalConcurrencyPermit> {
        self.try_acquire_with_limit(base_url, self.max_concurrent)
    }

    /// Try to acquire an in-flight slot for `base_url` enforcing a dynamic `max_concurrent` limit.
    /// Returns `None` when saturated (or when `max_concurrent == 0`).
    pub fn try_acquire_with_limit(
        self: &Arc<Self>,
        base_url: &str,
        max_concurrent: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let count = guard.local_in_flight.get(base_url).copied().unwrap_or(0);
        if count >= max_concurrent {
            return None;
        }
        guard.local_in_flight.insert(base_url.to_owned(), count + 1);
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Local(base_url.to_owned()),
        })
    }

    /// Reserve across all local endpoints before persisting an automatic delegate.
    pub(crate) fn reserve_local_delegate(
        self: &Arc<Self>,
        base_url: &str,
        limit: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.local_in_flight.values().sum::<usize>() >= limit
            || guard.local_in_flight.get(base_url).copied().unwrap_or_default() >= self.max_concurrent
        {
            return None;
        }
        *guard.local_in_flight.entry(base_url.to_owned()).or_default() += 1;
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Local(base_url.to_owned()),
        })
    }

    /// Try to acquire the global Colab in-flight work slot using `self.max_concurrent_colab`.
    /// Returns `None` when saturated.
    pub fn try_acquire_colab(self: &Arc<Self>) -> Option<LocalConcurrencyPermit> {
        self.try_acquire_colab_with_limit(self.max_concurrent_colab)
    }

    /// Try to acquire the global Colab in-flight work slot enforcing `max_concurrent`.
    /// Returns `None` when saturated (or when `max_concurrent == 0`).
    pub fn try_acquire_colab_with_limit(
        self: &Arc<Self>,
        max_concurrent: usize,
    ) -> Option<LocalConcurrencyPermit> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.colab_in_flight >= max_concurrent {
            return None;
        }
        guard.colab_in_flight += 1;
        Some(LocalConcurrencyPermit {
            tracker: Arc::clone(self),
            kind: ConcurrencyPermitKind::Colab,
        })
    }
}

#[derive(Debug)]
enum ConcurrencyPermitKind {
    Local(String),
    Colab,
}

/// RAII permit that releases a local or Colab concurrency slot when dropped
/// (on success, error, timeout, or panic unwind).
#[derive(Debug)]
pub struct LocalConcurrencyPermit {
    tracker: Arc<LocalConcurrencyTracker>,
    kind: ConcurrencyPermitKind,
}

impl Drop for LocalConcurrencyPermit {
    fn drop(&mut self) {
        let mut guard = self
            .tracker
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &self.kind {
            ConcurrencyPermitKind::Local(base_url) => {
                if let Some(count) = guard.local_in_flight.get_mut(base_url) {
                    if *count <= 1 {
                        guard.local_in_flight.remove(base_url);
                    } else {
                        *count -= 1;
                    }
                }
            }
            ConcurrencyPermitKind::Colab => {
                guard.colab_in_flight = guard.colab_in_flight.saturating_sub(1);
            }
        }
    }
}

/// Injectable Colab availability & CU-budget checker.
pub trait ColabAvailabilityChecker: Send + Sync {
    fn is_colab_available(&self) -> bool;
    fn endpoint_available(&self, _url:&str) -> bool {
        self.is_colab_available()
    }
}

/// Injectable cloud auto-provider selector (`gemini` / `claude` / `codex`).
pub trait CloudAutoSelector: Send + Sync {
    fn select_cloud(&self) -> Result<(String, Option<String>), &'static str>;
}

/// Endpoint candidate descriptor used by [`resolve_auto_route_with_policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutoRouteEndpoint {
    pub provider: String,
    pub base_url: String,
    pub model: String,
}

/// Resolved target selected by [`resolve_auto_route_with_policy`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoRouteTarget {
    Local {
        provider: String,
        base_url: String,
        model: String,
    },
    Colab {
        base_url: String,
        model: String,
    },
    Cloud {
        provider: String,
        model: Option<String>,
    },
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
    /// Recorded Auto attempts resolve the actual loopback model inside the executor.
    pub(crate) restore_windows: BTreeMap<(String, String), u64>,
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
            restore_windows: BTreeMap::new(),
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

fn intersect_providers(base: &[String], selected: &[String]) -> Vec<String> {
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
        if let Some(state) = state {
            self.claude_ml_context_isolation = state.safety_guardrails.claude_ml_context_isolation;
        }
    }

    pub(crate) fn excludes_ml_endpoint(&self, provider: &str) -> bool {
        self.claude_ml_context_isolation
            && self.task.as_ref().is_some_and(|task| task.excludes_claude_endpoint(provider))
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
            || (self.ml_isolation()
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

/// Observed host resource metrics evaluated by [`evaluate_auto_delegate`].
/// Unknown (`None`) or non-finite telemetry fails closed.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AutoDelegateResources {
    pub ram_pct: Option<f64>,
    pub disk_free_gb: Option<f64>,
    pub open_prs_in_repo: Option<u32>,
}

/// Online peer descriptor evaluated by [`evaluate_auto_delegate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDelegatePeer {
    pub peer_id: String,
    pub online: bool,
    #[serde(default)]
    pub is_self: bool,
}

impl From<&crate::live_routes::FleetPeer> for AutoDelegatePeer {
    fn from(peer: &crate::live_routes::FleetPeer) -> Self {
        let peer_id = if !peer.host.trim().is_empty() {
            peer.host.clone()
        } else {
            peer.hostname.clone()
        };
        Self {
            peer_id,
            online: peer.online,
            is_self: peer.is_self,
        }
    }
}

/// Pure, deterministic decision returned by [`evaluate_auto_delegate`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoDelegateDecision {
    pub allow_delegate: bool,
    pub mode: AutoDelegateMode,
    pub reason: String,
    pub target_local_host: bool,
    pub eligible_peers: Vec<String>,
    pub requires_action_confirmation: bool,
}

pub(crate) fn is_verification_category(category: &str) -> bool {
    let lower = category.trim().to_ascii_lowercase();
    lower == CATEGORY_TESTING_VERIFICATION || lower == "testing"
}

/// Pure, deterministic evaluator for Auto-Delegate mode, resource guards,
/// high-risk confirmation gating, and `FullFleet` peer-role filtering.
#[must_use]
pub fn evaluate_auto_delegate(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
) -> AutoDelegateDecision {
    evaluate_delegate_resources(policy, resources, classification, online_peers, false)
}

pub(crate) fn evaluate_delegate_resources(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
    read_only: bool,
) -> AutoDelegateDecision {
    evaluate_placement_resources(policy, resources, classification, online_peers, read_only, false)
}

pub(crate) fn evaluate_placement_resources(
    policy: &AutoPolicy,
    resources: &AutoDelegateResources,
    classification: &ClassifyPromptResponse,
    online_peers: &[AutoDelegatePeer],
    read_only: bool,
    peers_only: bool,
) -> AutoDelegateDecision {
    let is_high_risk = classification.risk_level == PolicyRiskLevel::High
        || classification.requires_action_confirmation;

    if policy.auto_delegate_mode == AutoDelegateMode::Off {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: AutoDelegateMode::Off,
            reason: "auto_delegate_off".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: is_high_risk,
        };
    }

    if is_high_risk {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "high_risk_requires_confirmation".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: true,
        };
    }

    if policy.resource_guards.validate().is_err() {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "invalid_resource_guards".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(ram_pct) = resources.ram_pct.filter(|v| v.is_finite() && *v >= 0.0) else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "ram_telemetry_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if ram_pct >= policy.resource_guards.max_ram_pct && !peers_only {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "ram_limit_exceeded".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(disk_free_gb) = resources.disk_free_gb.filter(|v| v.is_finite() && *v >= 0.0) else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "disk_telemetry_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if disk_free_gb < policy.resource_guards.min_disk_free_gb {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "disk_space_low".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    let Some(open_prs) = resources.open_prs_in_repo else {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "open_prs_unavailable".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    };
    if !read_only && open_prs >= policy.resource_guards.max_open_prs_per_repo {
        return AutoDelegateDecision {
            allow_delegate: false,
            mode: policy.auto_delegate_mode,
            reason: "open_prs_limit_reached".to_owned(),
            target_local_host: false,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        };
    }

    match policy.auto_delegate_mode {
        AutoDelegateMode::Off => unreachable!("handled above"),
        AutoDelegateMode::Smart => AutoDelegateDecision {
            allow_delegate: true,
            mode: AutoDelegateMode::Smart,
            reason: "smart_local_host_ok".to_owned(),
            target_local_host: true,
            eligible_peers: Vec::new(),
            requires_action_confirmation: false,
        },
        AutoDelegateMode::FullFleet => {
            let is_verification = is_verification_category(&classification.suggested_category);
            let mut eligible_peers = Vec::new();
            for peer in online_peers {
                if !peer.online || peer.is_self || !validate_peer_id(&peer.peer_id) {
                    continue;
                }
                let role = policy
                    .peer_roles
                    .get(&peer.peer_id)
                    .copied()
                    .unwrap_or_default();
                let eligible = match role {
                    PeerRole::TestGateOnly => is_verification,
                    PeerRole::FullWorker => true,
                };
                if eligible && !eligible_peers.contains(&peer.peer_id) {
                    eligible_peers.push(peer.peer_id.clone());
                }
            }
            let reason = if eligible_peers.is_empty() {
                "full_fleet_local_only"
            } else {
                "full_fleet_peers_selected"
            };
            AutoDelegateDecision {
                allow_delegate: true,
                mode: AutoDelegateMode::FullFleet,
                reason: reason.to_owned(),
                target_local_host: !peers_only,
                eligible_peers,
                requires_action_confirmation: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn auto_category_predictions_cannot_expand_provider_access() {
        let base = ["codex".into(), "local".into()];
        let selected = ["cloud".into(), "qwen4".into(), "colab".into()];
        assert_eq!(intersect_providers(&base, &selected), ["qwen4", "codex"]);
        assert_eq!(intersect_providers(&selected, &base), ["codex", "qwen4"]);
        assert!(intersect_providers(&base, &["claude".into()]).is_empty());
        assert!(!intersect_providers(&["gemini".into()], &["antigravity".into()]).is_empty());
    }

    struct MockProbe {
        healthy_urls: Vec<String>,
        calls: AtomicUsize,
    }

    impl MockProbe {
        fn new(healthy_urls: Vec<&str>) -> Self {
            Self {
                healthy_urls: healthy_urls.into_iter().map(str::to_owned).collect(),
                calls: AtomicUsize::new(0),
            }
        }
    }

    impl LoopbackHealthProbe for MockProbe {
        fn is_healthy(&self, base_url: &str, _timeout: Duration) -> bool {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.healthy_urls.iter().any(|u| u == base_url)
        }
    }

    struct MockColab(bool);
    impl ColabAvailabilityChecker for MockColab {
        fn is_colab_available(&self) -> bool {
            self.0
        }
    }

    struct MockCloud(Result<(String, Option<String>), &'static str>);
    impl CloudAutoSelector for MockCloud {
        fn select_cloud(&self) -> Result<(String, Option<String>), &'static str> {
            self.0.clone()
        }
    }

    fn sample_endpoints() -> Vec<AutoRouteEndpoint> {
        vec![
            AutoRouteEndpoint {
                provider: "qwen4".into(),
                base_url: "http://127.0.0.1:8096".into(),
                model: "qwen4-35b".into(),
            },
            AutoRouteEndpoint {
                provider: "bonsai".into(),
                base_url: "http://127.0.0.1:8089".into(),
                model: "bonsai-27b".into(),
            },
            AutoRouteEndpoint {
                provider: "colab".into(),
                base_url: "http://127.0.0.1:8099".into(),
                model: "qwen4-colab".into(),
            },
        ]
    }

    #[test]
    fn auto_delegate_reservations_are_atomic_across_endpoints() {
        let tracker = Arc::new(LocalConcurrencyTracker::new(2));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let workers = ["a", "b"].map(|endpoint| {
            let tracker = tracker.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                tracker.reserve_local_delegate(endpoint, 1)
            })
        });
        let permits = workers.map(|worker| worker.join().unwrap());
        assert_eq!(permits.iter().flatten().count(), 1);
        assert_eq!(tracker.local_in_flight_total(), 1);
        drop(permits);
        assert!(tracker.reserve_local_delegate("c", 1).is_some());
    }

    #[test]
    fn auto_prefers_healthy_local_when_idle() {
        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
            "http://127.0.0.1:8096",
            "http://127.0.0.1:8089",
            "http://127.0.0.1:8099",
        ])));
        let concurrency = Arc::new(LocalConcurrencyTracker::default());
        let target = resolve_auto_route_with_policy(
            &sample_endpoints(),
            &probe,
            &concurrency,
            &MockColab(true),
            &MockCloud(Ok(("gemini".into(), None))),
            &AutoRoutePolicy::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            target,
            AutoRouteTarget::Local {
                provider: "qwen4".into(),
                base_url: "http://127.0.0.1:8096".into(),
                model: "qwen4-35b".into(),
            }
        );
    }

    #[test]
    fn auto_overflows_to_colab_when_local_saturated_or_offline() {
        let endpoints = sample_endpoints();
        let concurrency = Arc::new(LocalConcurrencyTracker::default());
        let _p1 = concurrency.try_acquire("http://127.0.0.1:8096").unwrap();
        let _p2 = concurrency.try_acquire("http://127.0.0.1:8089").unwrap();
        assert!(concurrency.try_acquire("http://127.0.0.1:8096").is_none());

        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
            "http://127.0.0.1:8096",
            "http://127.0.0.1:8089",
            "http://127.0.0.1:8099",
        ])));
        let target = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &concurrency,
            &MockColab(true),
            &MockCloud(Ok(("gemini".into(), None))),
            &AutoRoutePolicy::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            target,
            AutoRouteTarget::Colab {
                base_url: "http://127.0.0.1:8099".into(),
                model: "qwen4-colab".into(),
            }
        );

        // Also overflows to Colab when local endpoints are offline.
        let offline_probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(
            vec!["http://127.0.0.1:8099"],
        )));
        let idle = Arc::new(LocalConcurrencyTracker::default());
        let target2 = resolve_auto_route_with_policy(
            &endpoints,
            &offline_probe,
            &idle,
            &MockColab(true),
            &MockCloud(Ok(("gemini".into(), None))),
            &AutoRoutePolicy::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            target2,
            AutoRouteTarget::Colab {
                base_url: "http://127.0.0.1:8099".into(),
                model: "qwen4-colab".into(),
            }
        );
    }

    #[test]
    fn auto_falls_back_to_cloud_when_local_and_colab_unavailable() {
        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![])));
        let concurrency = Arc::new(LocalConcurrencyTracker::default());
        let target = resolve_auto_route_with_policy(
            &sample_endpoints(),
            &probe,
            &concurrency,
            &MockColab(false),
            &MockCloud(Ok(("gemini".into(), Some("gemini-4-neon".into())))),
            &AutoRoutePolicy::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            target,
            AutoRouteTarget::Cloud {
                provider: "gemini".into(),
                model: Some("gemini-4-neon".into()),
            }
        );
    }

    #[test]
    fn probe_cache_respects_ttl() {
        let mock = Arc::new(MockProbe::new(vec!["http://127.0.0.1:8096"]));
        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::clone(&mock) as Arc<dyn LoopbackHealthProbe>);
        let t0 = Instant::now();
        assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0));
        assert!(probe.is_healthy_at("http://127.0.0.1:8096", t0 + Duration::from_secs(5)));
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);

        assert!(probe.is_healthy_at(
            "http://127.0.0.1:8096",
            t0 + Duration::from_secs(LOCAL_PROBE_TTL_SECS)
        ));
        assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn resolve_auto_route_with_policy_enforces_risk_tiers_concurrency_and_capability() {
        let endpoints = sample_endpoints();
        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
            "http://127.0.0.1:8096",
            "http://127.0.0.1:8089",
            "http://127.0.0.1:8099",
        ])));
        let cloud = MockCloud(Ok(("claude".into(), Some("claude-opus-5-5".into()))));

        // 1. High-risk prompt escalates directly to Cloud even when local & Colab are healthy.
        let high_risk = AutoRoutePolicy::from_policy_and_prompt(
            &AutoPolicy::default(),
            "Rotate production api_key in .env",
            &[],
            None,
        );
        assert!(high_risk.is_high_risk);
        assert!(high_risk.requires_action_confirmation);
        let t_high = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &LocalConcurrencyTracker::default(),
            &MockColab(true),
            &cloud,
            &high_risk,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            t_high,
            AutoRouteTarget::Cloud {
                provider: "claude".into(),
                model: Some("claude-opus-5-5".into()),
            }
        );

        // 2. Category allowed_tiers skips disallowed local tier (research_analysis -> ["colab", "cloud"]).
        let research = AutoRoutePolicy::from_policy_and_prompt(
            &AutoPolicy::default(),
            "Analyze and compare distributed tracing architectures",
            &[],
            None,
        );
        assert!(!research.is_high_risk);
        assert!(!research.allows_tier(AutoRouteTier::Local));
        assert!(research.allows_tier(AutoRouteTier::Colab));
        let t_research = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &LocalConcurrencyTracker::default(),
            &MockColab(true),
            &cloud,
            &research,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            t_research,
            AutoRouteTarget::Colab {
                base_url: "http://127.0.0.1:8099".into(),
                model: "qwen4-colab".into(),
            }
        );

        // 3. Configurable max_concurrent_local_requests = 2 allows 2 local permits and overflows 3rd.
        let tracker = Arc::new(LocalConcurrencyTracker::default());
        let p1 = tracker
            .try_acquire_with_limit("http://127.0.0.1:8096", 2)
            .expect("1st permit");
        let p2 = tracker
            .try_acquire_with_limit("http://127.0.0.1:8096", 2)
            .expect("2nd permit");
        assert!(
            tracker
                .try_acquire_with_limit("http://127.0.0.1:8096", 2)
                .is_none(),
            "3rd permit must be rejected at limit 2"
        );
        drop(p2);

        let mut policy_cfg = AutoPolicy::default();
        policy_cfg.resource_guards.max_concurrent_local_requests = 2;
        let conc_policy = AutoRoutePolicy::from_policy_and_prompt(
            &policy_cfg,
            "Implement helper function",
            &[],
            None,
        );
        // With 1 permit held and limit=2, qwen4 is still available.
        let t_under_cap = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &tracker,
            &MockColab(true),
            &cloud,
            &conc_policy,
            Instant::now(),
        )
        .unwrap();
        assert!(matches!(t_under_cap, AutoRouteTarget::Local { ref provider, .. } if provider == "qwen4"));

        // Hold 2nd permit -> qwen4 is saturated at 2, falls through to bonsai.
        let _p2b = tracker
            .try_acquire_with_limit("http://127.0.0.1:8096", 2)
            .expect("re-acquire 2nd permit");
        let t_at_cap = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &tracker,
            &MockColab(true),
            &cloud,
            &conc_policy,
            Instant::now(),
        )
        .unwrap();
        assert!(matches!(t_at_cap, AutoRouteTarget::Local { ref provider, .. } if provider == "bonsai"));
        drop(p1);

        // 4. Capability-aware filtering skips < MIN_AUTO_CAPABILITY_SCORE and prefers higher score.
        let mut cap_policy = AutoRoutePolicy::from_policy_and_prompt(
            &AutoPolicy::default(),
            "Implement parser module",
            &[],
            None,
        );
        cap_policy
            .capability_scores
            .insert(("qwen4".into(), "qwen4-35b".into()), 0.25);
        cap_policy
            .capability_scores
            .insert(("bonsai".into(), "bonsai-27b".into()), 0.82);
        let t_cap = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &LocalConcurrencyTracker::default(),
            &MockColab(true),
            &cloud,
            &cap_policy,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            t_cap,
            AutoRouteTarget::Local {
                provider: "bonsai".into(),
                base_url: "http://127.0.0.1:8089".into(),
                model: "bonsai-27b".into(),
            }
        );

        // Higher-scoring candidate within a tier wins even if listed second.
        cap_policy
            .capability_scores
            .insert(("qwen4".into(), "qwen4-35b".into()), 0.45);
        let t_pref = resolve_auto_route_with_policy(
            &endpoints,
            &probe,
            &LocalConcurrencyTracker::default(),
            &MockColab(true),
            &cloud,
            &cap_policy,
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            t_pref,
            AutoRouteTarget::Local {
                provider: "bonsai".into(),
                base_url: "http://127.0.0.1:8089".into(),
                model: "bonsai-27b".into(),
            }
        );
    }

    #[test]
    fn evaluate_auto_delegate_covers_off_smart_guards_and_full_fleet_roles() {
        let mut policy = AutoPolicy::default();
        let healthy = AutoDelegateResources {
            ram_pct: Some(55.0),
            disk_free_gb: Some(120.0),
            open_prs_in_repo: Some(2),
        };
        let normal_code = policy.classify_prompt("Implement helper struct", &[]);
        let normal_test = policy.classify_prompt("Run cargo test verification", &[]);
        let high_risk = policy.classify_prompt("Rotate signing_key in .env", &[]);
        let peers = vec![
            AutoDelegatePeer {
                peer_id: "self-node".into(),
                online: true,
                is_self: true,
            },
            AutoDelegatePeer {
                peer_id: "gate-runner".into(),
                online: true,
                is_self: false,
            },
            AutoDelegatePeer {
                peer_id: "worker-box".into(),
                online: true,
                is_self: false,
            },
            AutoDelegatePeer {
                peer_id: "offline-worker".into(),
                online: false,
                is_self: false,
            },
        ];

        // 1. Off mode
        policy.auto_delegate_mode = AutoDelegateMode::Off;
        let off = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
        assert!(!off.allow_delegate);
        assert_eq!(off.reason, "auto_delegate_off");

        // 2. Smart mode pass + all resource guard fail-closed cases
        policy.auto_delegate_mode = AutoDelegateMode::Smart;
        let smart_ok = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
        assert!(smart_ok.allow_delegate);
        assert!(smart_ok.target_local_host);
        assert!(smart_ok.eligible_peers.is_empty());

        let ram_high = AutoDelegateResources {
            ram_pct: Some(90.0),
            ..healthy
        };
        let d_ram = evaluate_auto_delegate(&policy, &ram_high, &normal_code, &peers);
        assert!(!d_ram.allow_delegate);
        assert_eq!(d_ram.reason, "ram_limit_exceeded");

        let disk_low = AutoDelegateResources {
            disk_free_gb: Some(10.0),
            ..healthy
        };
        let d_disk = evaluate_auto_delegate(&policy, &disk_low, &normal_code, &peers);
        assert!(!d_disk.allow_delegate);
        assert_eq!(d_disk.reason, "disk_space_low");

        let pr_cap = AutoDelegateResources {
            open_prs_in_repo: Some(30),
            ..healthy
        };
        let d_pr = evaluate_auto_delegate(&policy, &pr_cap, &normal_code, &peers);
        assert!(!d_pr.allow_delegate);
        assert_eq!(d_pr.reason, "open_prs_limit_reached");
        assert!(evaluate_delegate_resources(&policy, &pr_cap, &normal_code, &peers, true).allow_delegate);
        assert!(!evaluate_delegate_resources(&policy, &ram_high, &normal_code, &peers, true).allow_delegate);

        for unknown_ram in [None, Some(f64::NAN), Some(f64::INFINITY)] {
            let res = AutoDelegateResources {
                ram_pct: unknown_ram,
                ..healthy
            };
            let d = evaluate_auto_delegate(&policy, &res, &normal_code, &peers);
            assert!(!d.allow_delegate);
            assert_eq!(d.reason, "ram_telemetry_unavailable");
        }
        for unknown_disk in [None, Some(f64::NAN), Some(-1.0)] {
            let res = AutoDelegateResources {
                disk_free_gb: unknown_disk,
                ..healthy
            };
            let d = evaluate_auto_delegate(&policy, &res, &normal_code, &peers);
            assert!(!d.allow_delegate);
            assert_eq!(d.reason, "disk_telemetry_unavailable");
        }
        let unknown_prs = AutoDelegateResources {
            open_prs_in_repo: None,
            ..healthy
        };
        let d_uprs = evaluate_auto_delegate(&policy, &unknown_prs, &normal_code, &peers);
        assert!(!d_uprs.allow_delegate);
        assert_eq!(d_uprs.reason, "open_prs_unavailable");

        // 3. FullFleet mode peer filtering (TestGateOnly default vs FullWorker)
        policy.auto_delegate_mode = AutoDelegateMode::FullFleet;
        policy
            .peer_roles
            .insert("gate-runner".into(), PeerRole::TestGateOnly);
        policy
            .peer_roles
            .insert("worker-box".into(), PeerRole::FullWorker);
        policy
            .peer_roles
            .insert("offline-worker".into(), PeerRole::FullWorker);

        let fleet_code = evaluate_auto_delegate(&policy, &healthy, &normal_code, &peers);
        assert!(fleet_code.allow_delegate);
        assert!(fleet_code.target_local_host);
        assert_eq!(fleet_code.eligible_peers, vec!["worker-box".to_owned()]);

        let fleet_test = evaluate_auto_delegate(&policy, &healthy, &normal_test, &peers);
        assert!(fleet_test.allow_delegate);
        assert_eq!(
            fleet_test.eligible_peers,
            vec!["gate-runner".to_owned(), "worker-box".to_owned()]
        );

        // Non-verification custom categories containing substrings like "gate" or "test"
        // must NOT route to TestGateOnly peers.
        for non_verif_cat in ["delegate_review", "investigate", "latest_news"] {
            let custom_non_verif = ClassifyPromptResponse {
                suggested_category: non_verif_cat.into(),
                ..normal_code.clone()
            };
            let fleet_custom =
                evaluate_auto_delegate(&policy, &healthy, &custom_non_verif, &peers);
            assert!(fleet_custom.allow_delegate);
            assert_eq!(fleet_custom.eligible_peers, vec!["worker-box".to_owned()]);
        }

        // 4. High-risk workloads never delegate without confirmation
        let fleet_high = evaluate_auto_delegate(&policy, &healthy, &high_risk, &peers);
        assert!(!fleet_high.allow_delegate);
        assert!(!fleet_high.target_local_host);
        assert!(fleet_high.eligible_peers.is_empty());
        assert!(fleet_high.requires_action_confirmation);
        assert_eq!(fleet_high.reason, "high_risk_requires_confirmation");
    }

    #[test]
    fn colab_single_slot_enforcement_auto_skip_and_raii_panic_release() {
        assert_eq!(MAX_CONCURRENT_LOCAL_REQUESTS, 1);
        assert_eq!(MAX_CONCURRENT_COLAB_REQUESTS, 1);

        let tracker = Arc::new(LocalConcurrencyTracker::default());
        assert_eq!(
            tracker.snapshot(),
            ProviderSlotSnapshot {
                local_in_flight: 0,
                colab_in_flight: 0,
                max_concurrent: 1,
                max_concurrent_local: 1,
                max_concurrent_colab: 1,
            }
        );

        let colab_permit = tracker.try_acquire_colab().expect("first colab slot");
        assert!(tracker.try_acquire_colab().is_none(), "2nd colab slot must fail fast");
        assert!(!tracker.is_colab_available());
        assert_eq!(tracker.colab_in_flight_count(), 1);
        assert_eq!(tracker.snapshot().colab_in_flight, 1);

        // When local is saturated AND Colab slot is occupied, Auto skips Colab and routes to Cloud.
        let p_qwen = tracker.try_acquire("http://127.0.0.1:8096").unwrap();
        let p_bonsai = tracker.try_acquire("http://127.0.0.1:8089").unwrap();
        assert_eq!(tracker.snapshot().local_in_flight, 2);

        let probe = CachedLoopbackHealthProbe::with_defaults(Arc::new(MockProbe::new(vec![
            "http://127.0.0.1:8096",
            "http://127.0.0.1:8089",
            "http://127.0.0.1:8099",
        ])));
        let target = resolve_auto_route_with_policy(
            &sample_endpoints(),
            &probe,
            &tracker,
            &MockColab(true),
            &MockCloud(Ok(("gemini".into(), Some("gemini-2.5-pro".into())))),
            &AutoRoutePolicy::default(),
            Instant::now(),
        )
        .unwrap();
        assert_eq!(
            target,
            AutoRouteTarget::Cloud {
                provider: "gemini".into(),
                model: Some("gemini-2.5-pro".into()),
            }
        );

        drop((p_qwen, p_bonsai, colab_permit));
        assert_eq!(tracker.snapshot().local_in_flight, 0);
        assert_eq!(tracker.snapshot().colab_in_flight, 0);
        assert!(tracker.is_colab_available());

        // Verify RAII release even on panic unwind.
        let tracker_for_panic = Arc::clone(&tracker);
        let unwind = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _local = tracker_for_panic
                .try_acquire("http://127.0.0.1:8096")
                .unwrap();
            let _colab = tracker_for_panic.try_acquire_colab().unwrap();
            assert_eq!(tracker_for_panic.snapshot().local_in_flight, 1);
            assert_eq!(tracker_for_panic.snapshot().colab_in_flight, 1);
            panic!("simulated worker panic");
        }));
        assert!(unwind.is_err());
        assert_eq!(tracker.snapshot().local_in_flight, 0);
        assert_eq!(tracker.snapshot().colab_in_flight, 0);
        assert!(tracker.try_acquire("http://127.0.0.1:8096").is_some());
        assert!(tracker.try_acquire_colab().is_some());
    }
}
