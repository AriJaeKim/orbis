use super::*;
use crate::{
    auto_policy::{AutoDelegateMode, AutoPolicy, AutoPolicyStore},
    auto_router::AutoRoutePolicy,
    dispatch_eval::{TaskKind, TierSelection},
    runner::SessionService,
};
use fw_core::boot_clock::{BootClock, ClockReading, SystemBootClock};

// Dispatch uses task ID order, while the scan resumes by priority and sequence.
#[derive(Default)]
pub(super) struct HeldCursor {
    max_held: Option<(String, i64)>,
}

impl HeldCursor {
    pub(super) fn record(&mut self, position: &(String, i64)) {
        self.max_held = self.max_held.take().max(Some(position.clone()));
    }

    pub(super) fn continuation(&self, launched: usize, exhausted: bool) -> Option<(String, i64)> {
        if launched == 0 && exhausted {
            self.max_held.clone()
        } else {
            None
        }
    }
}

type Reading = (std::sync::Arc<Value>, Option<f64>);

/// Keep the last discontinuity even when several heartbeats pass between plans.
#[derive(Clone, Copy, Debug)]
pub(super) struct PollClock {
    pub now: ClockReading,
    unsafe_through_ms: Option<i64>,
}

impl From<ClockReading> for PollClock {
    fn from(now: ClockReading) -> Self {
        Self {
            now,
            unsafe_through_ms: None,
        }
    }
}

impl Default for PollClock {
    fn default() -> Self {
        SystemBootClock.reading().into()
    }
}

impl PollClock {
    pub(super) fn observe(&mut self, now: ClockReading) {
        if self.now.boot_ms == 0
            || now.boot_ms < self.now.boot_ms
            || now.step_since(&self.now).is_some()
        {
            // A backward step can make a cached pre-step timestamp look new
            // once wall time catches up. Exclude the overlap on both scales.
            let projected = self
                .now
                .projected_wall_ms(now.boot_ms)
                .unwrap_or(now.wall_ms);
            self.unsafe_through_ms = Some(now.wall_ms.max(projected));
        }
        self.now = now;
    }

    pub(super) fn continuous_since(self, observed_ms: i64, anchor: ClockReading) -> bool {
        self.now.boot_ms != 0
            && self.now.boot_ms >= anchor.boot_ms
            && self.now.step_since(&anchor).is_none()
            && self.unsafe_through_ms.is_none_or(|at| observed_ms > at)
    }
}

#[derive(Debug, Default)]
struct MeterState {
    reading: Option<Reading>,
    clock: PollClock,
}

/// Only the heartbeat publishes here. Direct synchronous callers use their
/// own status. An invalid newer observation always closes admission.
#[derive(Debug, Clone, Default)]
pub(crate) struct MeterUpdates(std::sync::Arc<std::sync::Mutex<MeterState>>);

impl MeterUpdates {
    pub(crate) fn publish(&self, status: &Value, observed: Option<f64>) {
        let reading = (std::sync::Arc::new(status.clone()), observed);
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.clock.observe(SystemBootClock.reading());
        state.reading = Some(reading);
    }

    pub(super) fn planning_clock(&self) -> PollClock {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.clock.observe(SystemBootClock.reading());
        state.clock
    }

    pub(crate) fn current(&self) -> Result<Option<std::sync::Arc<Value>>, &'static str> {
        match self.0.lock().map_err(|_| "provider_held")?.reading.clone() {
            None => Ok(None),
            Some((status, Some(at))) if (0.0..=MAX_INPUT_AGE_S).contains(&(epoch_now() - at)) => {
                Ok(Some(status))
            }
            _ => Err("provider_held"),
        }
    }
}

// Reserve separate work for fresh claim-time classification. The refresh
// shares the planning allowance so it cannot double inference load.
pub(super) const CLASSIFICATIONS_PER_PHASE: usize = 8;

#[path = "slot_refill_classifications.rs"]
mod classifications;
pub(super) use classifications::Classifications;

pub(super) struct Selection {
    pub category: String,
    pub demand: crate::workload_balancer::PlacementDemand,
    pub model: String,
    pub effort: Option<crate::dispatch_eval::EffortLevel>,
    pub revision: String,
    pub position: (String, i64),
    pub refill_mode: fw_core::elastic_pools::RefillMode,
}

impl Selection {
    pub(super) fn admitted_modes(
        &self,
        status: &Value,
        config: &Value,
        settings: &ToggleState,
        providers: &Value,
        provider: &str,
    ) -> Result<Value, &'static str> {
        let modes = pacing_modes(status, config, settings);
        if pacing_gate_with_toggles(status, &modes, Some(settings), provider)
            != ProviderGateDecision::Allow
            || (self.refill_mode == fw_core::elastic_pools::RefillMode::BurnUntilOnPace
                && !pacing::provider_burn_until_on_pace_eligible(
                    status,
                    &modes,
                    providers,
                    Some(settings),
                    provider,
                    chrono::Utc::now(),
                ))
        {
            return Err("provider_held");
        }
        Ok(modes)
    }
}

pub(super) struct Routes<'a> {
    store: AutoPolicyStore,
    pub cursor: Option<(String, i64)>,
    policy: std::cell::OnceCell<Option<AutoPolicy>>,
    toggles: &'a ToggleState,
    /// Live status with the saved pacing modes and caps applied.
    status: std::sync::Arc<Value>,
    pub providers: &'a Value,
    pub sample_heavy: fn() -> Option<usize>,
    pub rows_left: usize,
    pub idle: fingerprint::IdlePlan,
    pub classifications: Classifications,
    planning_left: usize,
    pub deferred: bool,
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
    /// Burn workers each account can still take in this pass. A burn-eligible account
    /// without an entry is serial and takes one.
    pub burn_room: BTreeMap<String, usize>,
    /// True when no claimable backlog work exists globally.
    pub empty_backlog: bool,
    /// Set only when project pools are saved.
    pub budget: Option<pools::Budget>,
    pub resting: pools::Resting,
}

pub(super) fn canonical_burn_provider(provider: &str) -> &str {
    match provider.trim() {
        "agy" | "gemini" => "antigravity",
        "anthropic" => "claude",
        "openai" => "codex",
        other => other,
    }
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
            checks: crate::worktrees::RefillChecks::unverified(),
            ..Self::with_store(
                AutoPolicyStore::new(dir),
                toggles,
                &Value::Null,
                status,
                &status["providers"],
                sessions,
            )
        }
    }

    pub fn with_store(
        store: AutoPolicyStore,
        toggles: &'a ToggleState,
        config: &Value,
        status: &Value,
        providers: &'a Value,
        sessions: Option<&'a SessionService>,
    ) -> Self {
        let mut status = status.clone();
        crate::dispatch_eval::usage::overlay_saved_pacing(&mut status, config, toggles);
        let status = std::sync::Arc::new(status);
        Self {
            store,
            cursor: None,
            policy: Default::default(),
            toggles,
            status,
            providers,
            sample_heavy: jobs::sample,
            rows_left: MAX_SCAN_ROWS,
            idle: Default::default(),
            classifications: Default::default(),
            planning_left: CLASSIFICATIONS_PER_PHASE,
            deferred: false,
            sessions,
            checks: Default::default(),
            selected: BTreeMap::new(),
            burn_queued: false,
            burn_eligible: Default::default(),
            burn_weights: BTreeMap::new(),
            burn_assigned: BTreeMap::new(),
            burn_room: BTreeMap::new(),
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
                && svc.read_store().is_ok_and(|store| {
                    SessionService::check_stream_limits(&store, self.toggles, provider, None)
                        .is_ok()
                })
        })
    }

    /// Seed `burn_assigned` from live active workers per canonical provider so repeated
    /// 1-slot refill ticks balance proportionally across eligible providers.
    pub fn seed_burn_assigned(&mut self) {
        self.burn_assigned.clear();
        let Some(svc) = self.sessions else {
            return;
        };
        let Ok(store) = svc.read_store() else {
            return;
        };
        let _ = store.all_delegates(
            || true,
            |run| {
                if !run.state.is_terminal() {
                    let key = canonical_burn_provider(&run.provider);
                    *self.burn_assigned.entry(key.to_owned()).or_default() += 1;
                }
                true
            },
        );
    }

    /// Record a candidate that survived capacity and checkout checks.
    pub fn record_kept_candidate(&mut self, provider: &str) {
        let key = canonical_burn_provider(provider);
        if self.burn_eligible.contains(key) || self.burn_eligible.contains(provider) {
            *self.burn_assigned.entry(key.to_owned()).or_default() += 1;
            let left = self.burn_room.entry(key.to_owned()).or_insert(1);
            *left = left.saturating_sub(1);
        }
    }

    /// Whether `provider` may take one more `BurnUntilOnPace` worker.
    fn burn_open(&self, provider: &str) -> bool {
        self.burn_eligible.contains(provider)
            && self.burn_room.get(canonical_burn_provider(provider)) != Some(&0)
    }

    pub fn admission(&self, toggles: &ToggleState, prompt: &str) -> Option<AutoRoutePolicy> {
        // Reload mutable grants while retaining the startup-frozen security flags.
        let admitted = self.store.load().ok()?;
        self.allowed(toggles, &admitted, prompt)?;
        let classified = admitted.classify_for_auto(Some(&self.store), prompt, &[]);
        Self::route_policy(
            toggles,
            prompt,
            AutoRoutePolicy::from_classification(&admitted, classified, None),
        )
    }

    fn allowed(&self, t: &ToggleState, admitted: &AutoPolicy, prompt: &str) -> Option<()> {
        if t.auto_delegation.as_ref().is_some_and(|d| !d.enabled)
            || admitted.auto_delegate_mode == AutoDelegateMode::Off
            || self
                .store
                .frozen_security_flags()
                .requires_confirmation(prompt, &[])
                .ok()?
        {
            return None;
        }
        Some(())
    }

    fn route_policy(
        t: &ToggleState,
        prompt: &str,
        mut policy: AutoRoutePolicy,
    ) -> Option<AutoRoutePolicy> {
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
        // An empty scan needs no routing policy. Load at most once for
        // planning, retaining the independent claim-time reload.
        let admitted = self
            .policy
            .get_or_init(|| self.store.load().ok())
            .as_ref()?;
        self.allowed(t, admitted, prompt)?;
        let Some(classified) = self.classifications.classify(
            &mut self.planning_left,
            (id, &revision, prompt),
            admitted,
            &self.store,
        ) else {
            self.deferred = true;
            return None;
        };
        let mut policy = Self::route_policy(t, prompt, classified)?;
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
        let mut rule =
            crate::auto_task_routing::resolve_task(&t.auto_routing_rules, prompt, &policy);
        let model_pin = t
            .default_schedule_model
            .as_deref()
            .filter(|m| !m.is_empty() && *m != "auto");
        if let Some(model) = model_pin {
            rule.model = model.to_owned();
            if rule.pinned_provider(self.providers).is_none() {
                // Cross-tier pins need the destination tier's effort and eligibility checks.
                rule = crate::auto_task_routing::default_rules()
                    .into_iter()
                    .find_map(|mut r| {
                        r.model = model.to_owned();
                        r.pinned_provider(self.providers).map(|_| r)
                    })?;
            }
        }
        let snap = crate::http::Snapshot {
            status: &self.status,
            providers: self.providers,
        };
        let mut decision = crate::web_host_routes::evaluate_worker(
            &snap,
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
        super::step_down::apply(&mut decision, t, &snap, &rule, &policy, now);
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
        let mut valid: Vec<(
            crate::dispatch_eval::ProviderKind,
            &'static str,
            String,
            Option<crate::dispatch_eval::EffortLevel>,
        )> = Vec::new();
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
            if burn_only && !self.burn_open(provider) {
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
            if !valid
                .iter()
                .any(|(_, existing, _, _)| *existing == provider)
            {
                valid.push((kind, provider, model, effort));
            }
        }
        if valid.is_empty() {
            return None;
        }
        // Only balance `BurnUntilOnPace` work, and only within the best gateway-health group
        // so `Always` keeps router order and demoted providers never leapfrog healthy ones.
        let chosen_idx = if burn_only && pin.is_none() && model_pin.is_none() {
            use crate::model_drift::routing::GatewayHealth;
            let health_rank = |kind: crate::dispatch_eval::ProviderKind| match policy
                .feedback
                .health
                .get(&kind)
                .copied()
                .unwrap_or(GatewayHealth::Normal)
            {
                GatewayHealth::Normal => 0u8,
                GatewayHealth::ProbeDue => 1u8,
                GatewayHealth::Demoted => 2u8,
            };
            let best_health = valid
                .iter()
                .map(|(kind, _, _, _)| health_rank(*kind))
                .min()
                .unwrap_or(0);
            let burn_candidates: Vec<(usize, &str, u64)> = valid
                .iter()
                .enumerate()
                .filter(|(_, (kind, _, _, _))| health_rank(*kind) == best_health)
                .map(|(idx, (_, provider, _, _))| {
                    let weight = self.burn_weights.get(*provider).copied().unwrap_or(1);
                    (idx, *provider, weight)
                })
                .collect();
            if burn_candidates.len() >= 2 {
                let weighted: Vec<(&str, u64)> =
                    burn_candidates.iter().map(|&(_, p, w)| (p, w)).collect();
                pacing::select_balanced_provider(&weighted, &self.burn_assigned)
                    .map(|pos| burn_candidates[pos].0)
                    .unwrap_or(burn_candidates[0].0)
            } else {
                burn_candidates.first().map_or(0, |&(idx, _, _)| idx)
            }
        } else {
            0
        };
        let (_, provider, model, effort) = valid.swap_remove(chosen_idx);
        let demand = crate::workload_balancer::PlacementDemand::classify(
            crate::workload_balancer::DemandInput {
                read_only: true,
                uses_worktree: false,
                task_kind: TaskKind::Review,
                category: &policy.category,
                prompt,
                prompt_context: None,
                task_packet: None,
            },
        );
        self.selected.insert(
            id.to_owned(),
            Selection {
                category: policy.category,
                demand,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_refill_held_cursor_uses_scan_order_only_without_launches() {
        let mut held = HeldCursor::default();
        // BL-10000 sorts before BL-9999 by task ID, after it by sequence.
        held.record(&("P0".into(), 10000));
        held.record(&("P0".into(), 9999));
        assert_eq!(held.continuation(1, true), None);
        assert_eq!(held.continuation(0, false), None);
        assert_eq!(held.continuation(0, true), Some(("P0".into(), 10000)));
    }

    #[test]
    fn planning_cache_is_bounded_and_revalidates_content_revision_and_policy() {
        let root = crate::storage::tests::TempDir::new("refill-classifications");
        let store = AutoPolicyStore::new(root.path());
        let mut policy = AutoPolicy::default();
        let mut cache = Classifications::default();
        let mut left = CLASSIFICATIONS_PER_PHASE;
        for i in 0..CLASSIFICATIONS_PER_PHASE {
            assert!(
                cache
                    .classify(&mut left, (&i.to_string(), "r1", "docs"), &policy, &store)
                    .is_some()
            );
        }
        assert_eq!(left, 0);
        assert!(
            cache
                .classify(&mut left, ("new", "r1", "docs"), &policy, &store)
                .is_none()
        );
        let mut next = CLASSIFICATIONS_PER_PHASE;
        let mut check = |rev, prompt, policy: &AutoPolicy| {
            cache
                .classify(&mut next, ("0", rev, prompt), policy, &store)
                .unwrap();
            CLASSIFICATIONS_PER_PHASE - next
        };
        assert_eq!(check("r1", "docs", &policy), 0);
        assert_eq!(check("r1", "new notes", &policy), 1);
        assert_eq!(check("r2", "new notes", &policy), 2);
        policy.high_risk_rules[0].patterns.push("new notes".into());
        assert_eq!(check("r2", "new notes", &policy), 3);
    }

    #[test]
    fn sqlite_classification_survives_a_cold_planner_and_rejects_changed_inputs() {
        let root = crate::storage::tests::TempDir::new("refill-cold-cache");
        crate::backlog::Ledger::open(root.path()).unwrap();
        let store = AutoPolicyStore::new(root.path());
        let mut policy = AutoPolicy::default();
        let item = ("id", "revision", "docs");
        let mut cache = Classifications::default();
        let expected = cache.classify(&mut 1, item, &policy, &store).unwrap();
        cache.clear_memory();
        assert_eq!(
            cache.classify(&mut 0, item, &policy, &store).unwrap(),
            expected
        );
        cache.clear_memory();
        assert!(
            cache
                .classify(&mut 0, ("id", "revision", "modified"), &policy, &store)
                .is_none()
        );
        assert!(
            cache
                .classify(&mut 0, ("id", "next", "docs"), &policy, &store)
                .is_none()
        );
        policy.high_risk_rules[0].patterns.push("docs".into());
        assert!(cache.classify(&mut 0, item, &policy, &store).is_none());
    }

    #[test]
    fn host_decision_model_setting_does_not_reach_refill_tests() {
        if std::env::var_os("FW_TEST_REFILL_HOST_MODEL").is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env("FW_TEST_REFILL_HOST_MODEL", "1")
                .env("FW_DECISION_MODEL_DIR", "host-model-that-must-not-load")
                .env_remove("FW_TEST_GLICLASS_CONFIGURED")
                .env_remove("FW_EVAL_GLICLASS_ONNX")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout} {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        let root = crate::storage::tests::TempDir::new("refill-host-model");
        crate::backlog::Ledger::open(root.path()).unwrap();
        let store = AutoPolicyStore::new(root.path());
        let policy = AutoPolicy::default();
        let item = ("id", "revision", "docs");
        let expected = Classifications::default()
            .classify(&mut 1, item, &policy, &store)
            .unwrap();
        // A configured model would give each instance its own cache namespace.
        let cached = Classifications::default().classify(&mut 0, item, &policy, &store);
        assert_eq!(cached, Some(expected));
        #[cfg(feature = "onnx-decision")]
        assert_eq!(
            store
                .model
                .get()
                .expect("classification consults the model")
                .availability(),
            Err("model_not_configured")
        );
    }

    #[test]
    fn slot_refill_retries_unavailable_prediction_on_next_tick() {
        let root = crate::storage::tests::TempDir::new("refill-retry");
        let store = AutoPolicyStore::new(root.path());
        let policy = AutoPolicy::default();
        let mut cache = Classifications::default();
        let mut fallback = policy.classify_for_auto(None, "docs", &[]);
        fallback.fallback_reason = Some("prediction_unavailable");
        cache.remember(("id", "rev", "docs"), &policy, fallback);
        let mut left = 1;
        assert!(
            cache
                .classify(&mut left, ("id", "rev", "docs"), &policy, &store)
                .is_some()
        );
        assert_eq!(
            left, 0,
            "a transient fallback must spend a fresh classification"
        );
    }

    #[test]
    fn refill_routing_honors_saved_catch_up_and_keeps_the_latch() {
        let root = crate::storage::tests::TempDir::new("refill-catch-up");
        let now = chrono::Utc::now();
        let mut t = ToggleState::default();
        t.provider_pacing.entry("claude".into()).or_default().mode = Some("catch_up".into());
        let raw = |used| {
            let mut s = crate::dispatch_eval::usage::catch_up_burn_tests::snapshot(now, used);
            s.as_object_mut().unwrap().remove("provider_pacing_modes");
            s
        };
        let snapshot: SlotSnapshot = serde_json::from_value(json!({
            "active_slots_per_pool":{"local":0}, "active_slots_per_host":{"local":0},
            "active_heavy_local":0, "current_ram_pct":40, "active_conflict_keys":[],
            "provider_gates":{"claude":"allow", "codex":"allow"}, "burn_mode_providers":[]
        }))
        .unwrap();
        let refill = |t: &ToggleState, used| {
            let status = raw(used);
            Routes::new(root.path(), t, &status, None).select(
                "docs-1",
                "Improve documentation",
                String::new(),
                Default::default(),
                &snapshot,
                fw_core::elastic_pools::RefillMode::Always,
            )
        };
        let auto = |used| {
            crate::web_host_routes::select_cloud_candidate(
                &raw(used),
                &json!({}),
                crate::dispatch_eval::RiskLevel::Medium,
                None,
                Some(&t),
                true,
                now,
            )
            .unwrap()
            .provider
            .as_str()
        };
        assert_eq!(refill(&t, 47.0).as_deref(), Some("claude"));
        assert_eq!(auto(50.0), "codex");
        assert_eq!(refill(&t, 49.0).as_deref(), Some("codex"));
        assert_eq!(
            auto(49.0),
            "codex",
            "refill must not reset the settled latch"
        );
        assert_eq!(refill(&t, 47.0).as_deref(), Some("claude"));
        let mut capped = t.clone();
        capped
            .provider_pacing
            .get_mut("claude")
            .unwrap()
            .hard_cap_pct = Some(45.0);
        assert_eq!(refill(&capped, 47.0).as_deref(), Some("codex"));
    }
}
