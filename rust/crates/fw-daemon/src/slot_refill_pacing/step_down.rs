//! Effort-first step-down ladder for providers with `step_down_enabled`.
//!
//! Heavier use first moves light work to unmetered providers, then lowers effort, then
//! changes family, and only then changes model. Workers stop at the hard cap. A band is
//! left only [`HYSTERESIS_PCT`] points below the bound that entered it.
//! Bands are saved in the daemon state directory, so a restart keeps a band until its own
//! release point. A missing or unusable file starts every provider at [`Band::Normal`].
use super::WORKER_HARD_CAP_PCT;
use crate::{
    auto_router::AutoRoutePolicy,
    auto_task_routing::{AutoRoutingRule, TaskTier},
    dispatch_eval::{
        DispatchDecision, EffortLevel, FallbackRoute, MeterReading, ModelTier,
        ProviderConsideration, ProviderKind, RiskLevel, TaskKind, canonical_id, capability_id,
        effort_matrix::served_effort, read_cloud_meter,
        usage::provider_pace,
    },
    slot_refill_concurrency::burn_requests_parallel,
    toggles::ToggleState,
    web_host_routes::provider_name_aliases,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[path = "step_down_store.rs"]
mod store;
use store::{with_ladder, with_slot};

pub(crate) const HYSTERESIS_PCT: f64 = 3.0;

/// Percent of either quota window used. A value at the bound is inside the band.
const USED_BOUNDS_PCT: [(Band, f64); 5] = [
    (Band::Offload, 60.0),
    (Band::EffortDrop, 70.0),
    (Band::CrossFamilyFailover, 78.0),
    (Band::ModelDowngrade, 82.0),
    (Band::HardHold, WORKER_HARD_CAP_PCT),
];
/// Points ahead of the weekly glide path. Pace alone never changes model or holds.
const GAP_BOUNDS_PCT: [(Band, f64); 3] = [
    (Band::Offload, 5.0),
    (Band::EffortDrop, 10.0),
    (Band::CrossFamilyFailover, 15.0),
];

const FAILOVER_PREFERRED_MODEL: &str = "gemini-helium";
/// Neon costs more than Helium, so a hot provider never fails over to it.
const FAILOVER_EXCLUDED_MODEL: &str = "gemini-4-neon";

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Band {
    #[default]
    Normal,
    Offload,
    EffortDrop,
    CrossFamilyFailover,
    ModelDowngrade,
    HardHold,
}

/// Highest band whose bound was reached, or that `prev` entered and has not yet released.
fn settle(bounds: &[(Band, f64)], prev: Band, value: f64, entered: fn(f64, f64) -> bool) -> Band {
    bounds
        .iter()
        .filter(|&&(band, bound)| {
            entered(value, bound) || (band <= prev && value > bound - HYSTERESIS_PCT)
        })
        .map(|&(band, _)| band)
        .max()
        .unwrap_or_default()
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Bands {
    used: Band,
    gap: Band,
    /// When the higher of the two bands last changed.
    entered_at_ms: i64,
    /// When either band last changed.
    last_transition_ms: i64,
}

impl Bands {
    fn active(self) -> Band {
        self.used.max(self.gap)
    }
}

/// Current bands by canonical provider name.
#[derive(Debug, Default, Clone)]
struct Ladder(BTreeMap<&'static str, Bands>);

impl Ladder {
    fn observe_used(&mut self, provider: ProviderKind, used_pct: f64) -> Band {
        let bands = self.0.entry(provider.as_str()).or_default();
        bands.used = settle(&USED_BOUNDS_PCT, bands.used, used_pct, |v, bound| {
            v >= bound
        });
        bands.used
    }

    /// `gap_pct` is `None` when pace is unknown or an operator asked to burn.
    fn observe(&mut self, provider: ProviderKind, used_pct: f64, gap_pct: Option<f64>) -> Band {
        self.observe_used(provider, used_pct);
        let bands = self.0.entry(provider.as_str()).or_default();
        bands.gap = gap_pct.map_or(Band::Normal, |gap| {
            settle(&GAP_BOUNDS_PCT, bands.gap, gap, |v, bound| v > bound)
        });
        bands.active()
    }

    fn forget(&mut self, provider: ProviderKind) {
        if let Some(bands) = self.0.get_mut(provider.as_str()) {
            bands.used = Band::Normal;
            bands.gap = Band::Normal;
        }
    }
}

fn enabled(toggles: &ToggleState, provider: ProviderKind) -> bool {
    std::iter::once(provider.as_str())
        .chain(provider_name_aliases(provider.as_str()).iter().copied())
        .any(|key| {
            toggles
                .providers
                .get(key)
                .is_some_and(|p| p.step_down_enabled)
        })
}

/// True while the ladder holds `provider`, including the release margin below the hard cap.
/// Unreadable meters are left to the caller's own gate.
pub(super) fn holds(
    status: &Value,
    toggles: Option<&ToggleState>,
    provider: &str,
    now: DateTime<Utc>,
) -> bool {
    let aliases = provider_name_aliases(provider);
    let Some((kind, toggles)) = ProviderKind::ALL
        .into_iter()
        .find(|k| k.has_weekly_quota() && (k.as_str() == provider || aliases.contains(&k.as_str())))
        .zip(toggles)
    else {
        return false;
    };
    if !enabled(toggles, kind) {
        with_slot(|slot, path| slot.forget_disabled(path, now, [kind]));
        return false;
    }
    with_ladder(now, |ladder| {
        let MeterReading::Known {
            session, weekly, ..
        } = read_cloud_meter(status, kind, now)
        else {
            return false;
        };
        session
            .into_iter()
            .chain(weekly)
            .map(|window| window.pct)
            .reduce(f64::max)
            .is_some_and(|used| ladder.observe_used(kind, used) == Band::HardHold)
    })
}

/// Effort at which a provider can run a model, or `None` when it does not serve it.
type ServedEffort<'a> = &'a dyn Fn(ProviderKind, &str, EffortLevel) -> Option<EffortLevel>;

/// The parts of a routed task that limit how far it may step down.
#[derive(Debug, Clone, Copy)]
struct Work {
    tier: TaskTier,
    /// High-risk work and required reviews.
    critical: bool,
    /// The rule names a model, so neither provider order nor model may change.
    pinned: bool,
    ml: bool,
    /// A trigger raised the effort, so a route that cannot drop to the ladder's level is
    /// refused. Other work keeps the lowest effort its model offers.
    escalated: bool,
}

impl Work {
    fn effort_floor(self) -> EffortLevel {
        match self.tier {
            _ if self.critical => EffortLevel::Xhigh,
            TaskTier::Trivial | TaskTier::Light => EffortLevel::Low,
            TaskTier::Standard => EffortLevel::Medium,
            TaskTier::Complex | TaskTier::Deep => EffortLevel::High,
            TaskTier::Critical => EffortLevel::Xhigh,
        }
    }

    fn may_change_model(self) -> bool {
        !matches!(
            self.tier,
            TaskTier::Complex | TaskTier::Deep | TaskTier::Critical
        ) && !self.critical
            && !self.pinned
    }
}

/// One notch lower, or unchanged when that would cross `floor`. Never raises effort.
fn drop_effort(effort: EffortLevel, floor: EffortLevel) -> EffortLevel {
    use EffortLevel::{High, Low, Max, Medium, Xhigh};
    const ASCENDING: [EffortLevel; 5] = [Low, Medium, High, Xhigh, Max];
    let rank = |level| {
        ASCENDING
            .iter()
            .position(|&e| e == level)
            .unwrap_or_default()
    };
    if rank(effort) > rank(floor) {
        ASCENDING[rank(effort) - 1]
    } else {
        effort
    }
}

fn light_model(provider: ProviderKind) -> Option<&'static str> {
    crate::ports::models::CATALOG.iter()
        .filter(|m| m.provider == provider && m.tiers.contains(&ModelTier::Lightweight))
        .min_by_key(|m| (!m.preferred, m.id))
        .map(|m| m.id)
}

/// Keeps the route when its provider does not serve the lighter model at a usable effort.
fn downgrade_model(route: &mut FallbackRoute, work: Work, served: ServedEffort) {
    if let Some(model) = light_model(route.provider)
        && (!work.ml || crate::runner::targets::ml_target(route.provider.as_str(), model))
        && let Some(effort) = served(route.provider, model, route.effort)
    {
        route.model = model.to_owned();
        route.effort = effort;
    }
}

/// Lower ranks go first. The sort is stable, so equal ranks keep the evaluator's order.
fn failover_rank(route: &FallbackRoute, band: Band) -> u8 {
    match (band >= Band::CrossFamilyFailover, route.model.as_str()) {
        (true, _) => 2,
        (false, FAILOVER_PREFERRED_MODEL) => 0,
        (false, FAILOVER_EXCLUDED_MODEL) => 3,
        (false, _) => 1,
    }
}

fn step_down(
    decision: &mut DispatchDecision,
    work: Work,
    served: ServedEffort,
    band_of: impl Fn(ProviderKind) -> Band,
) {
    let (true, Some(provider), Some(model), Some(effort)) = (
        decision.allowed,
        decision.provider,
        decision.model.clone(),
        decision.effort,
    ) else {
        return;
    };
    let before = FallbackRoute {
        provider,
        model,
        effort,
    };
    let mut routes: Vec<_> = std::iter::once(before.clone())
        .chain(decision.eligible_fallbacks.iter().cloned())
        .collect();
    if routes
        .iter()
        .all(|route| band_of(route.provider) == Band::Normal)
    {
        return;
    }
    let primary_band = band_of(provider);
    routes.retain(|route| band_of(route.provider) != Band::HardHold);
    if !work.pinned {
        if primary_band >= Band::CrossFamilyFailover {
            routes.sort_by_key(|route| failover_rank(route, band_of(route.provider)));
        } else if primary_band >= Band::Offload
            && matches!(work.tier, TaskTier::Trivial | TaskTier::Light)
        {
            routes.sort_by_key(|route| route.provider.has_weekly_quota());
        }
    }
    routes.retain_mut(|route| {
        let band = band_of(route.provider);
        if band >= Band::EffortDrop {
            let lower = drop_effort(route.effort, work.effort_floor());
            // A discovery clamp must not cross the floor or skip a notch.
            if lower != route.effort {
                if served(route.provider, &route.model, lower) == Some(lower) {
                    route.effort = lower;
                } else if work.escalated {
                    return false;
                }
            }
        }
        if band >= Band::ModelDowngrade && work.may_change_model() {
            downgrade_model(route, work, served);
        }
        true
    });
    // A Pro chain can hold several models of one provider that step down to the same one.
    let mut seen = BTreeSet::new();
    routes.retain(|route| seen.insert((route.provider.as_str(), route.model.clone())));
    for row in decision
        .considered_providers
        .iter_mut()
        .filter(|row| row.eligible)
    {
        if band_of(row.provider) == Band::HardHold {
            row.eligible = false;
            row.reason = "step_down_hold".into();
        } else if work.escalated && !routes.iter().any(|route| route.provider == row.provider) {
            row.eligible = false;
            row.reason = "step_down_effort_unavailable".into();
        } else if let Some(route) = routes.iter().find(|route| route.provider == row.provider) {
            row.model = Some(route.model.clone());
            row.effort = Some(route.effort);
        }
    }
    let mut routes = routes.into_iter();
    let primary = routes.next();
    decision.eligible_fallbacks = routes.collect();
    decision.fallback = decision.eligible_fallbacks.first().cloned();
    if primary.as_ref() == Some(&before) {
        return;
    }
    decision.reason = match &primary {
        None if work.escalated && primary_band < Band::HardHold => "step_down_effort_unavailable",
        None => "step_down_hold",
        Some(next) if next.provider != provider && primary_band < Band::CrossFamilyFailover => {
            "step_down_offload"
        }
        Some(next) if next.provider != provider => "step_down_cross_family_failover",
        Some(next) if next.model != before.model => "step_down_model_downgrade",
        Some(_) => "step_down_effort_drop",
    }
    .into();
    // The shadow comparison describes the evaluator's pick, not this one.
    decision.shadow = None;
    decision.allowed = primary.is_some();
    decision.provider = primary.as_ref().map(|route| route.provider);
    decision.effort = primary.as_ref().map(|route| route.effort);
    decision.model = primary.map(|route| route.model);
}

/// Apply the ladder to a worker decision. Providers without `step_down_enabled` stay in
/// [`Band::Normal`], so a decision over those providers is unchanged.
pub(crate) fn apply(
    decision: &mut DispatchDecision,
    toggles: &ToggleState,
    snap: &crate::http::Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: &AutoRoutePolicy,
    now: DateTime<Utc>,
) {
    apply_as(decision, false, toggles, snap, rule, policy, now);
}

fn apply_as(
    decision: &mut DispatchDecision,
    escalated: bool,
    toggles: &ToggleState,
    snap: &crate::http::Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: &AutoRoutePolicy,
    now: DateTime<Utc>,
) {
    let providers = decision.considered_providers.iter().map(|row| row.provider);
    if !providers.clone().any(|kind| enabled(toggles, kind)) {
        with_slot(|slot, path| slot.forget_disabled(path, now, providers));
        return;
    }
    let bands: BTreeMap<&str, Band> = with_ladder(now, |ladder| {
        let mut bands = BTreeMap::new();
        for row in &decision.considered_providers {
            let name = row.provider.as_str();
            if !enabled(toggles, row.provider) {
                ladder.forget(row.provider);
            } else if let Some(used) = row
                .session_pct
                .into_iter()
                .chain(row.weekly_pct)
                .reduce(f64::max)
            {
                let gap = (!burn_requests_parallel(snap.status, Some(toggles), name))
                    .then(|| provider_pace(snap.status, snap.providers, Some(toggles), name, now))
                    .and_then(|pace| pace.weekly_gap_pct);
                bands.insert(name, ladder.observe(row.provider, used, gap));
            }
        }
        bands
    });
    let review = policy
        .task
        .as_ref()
        .is_some_and(|task| matches!(task.task_kind, TaskKind::Review | TaskKind::BlindReview));
    let work = Work {
        tier: rule.tier,
        critical: review || decision.effective_risk == RiskLevel::High,
        pinned: rule.is_pinned(),
        ml: policy.ml_isolation(),
        escalated,
    };
    let served = |provider: ProviderKind, model: &str, wanted| {
        // A replacement must meet the capability floor that admission applies.
        let name = provider.as_str();
        let score_id = capability_id(policy, name, model, canonical_id(model));
        if !policy.is_candidate_capable(name, score_id) {
            return None;
        }
        let effort = served_effort(provider, model, wanted)?;
        crate::dispatch_eval::catalog_allows(snap.providers, provider, model, Some(effort.as_str()))
            .then_some(effort)
    };
    step_down(decision, work, &served, |kind| {
        bands.get(kind.as_str()).copied().unwrap_or_default()
    });
}

/// Ladder answer for one route the caller already chose, at its provider's current reading.
/// `rule` says whether the model is pinned. High `risk` keeps the effort and the model.
/// `escalated` refuses the route when its model does not offer the ladder's lower effort.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent input to the routing decision"
)]
pub(crate) fn apply_to_route(
    route: FallbackRoute,
    escalated: bool,
    risk: RiskLevel,
    toggles: &ToggleState,
    snap: &crate::http::Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: &AutoRoutePolicy,
    now: DateTime<Utc>,
) -> DispatchDecision {
    let (session_pct, weekly_pct) = match read_cloud_meter(snap.status, route.provider, now) {
        MeterReading::Known {
            session, weekly, ..
        } => (session.map(|w| w.pct), weekly.map(|w| w.pct)),
        _ => (None, None),
    };
    let mut decision = DispatchDecision {
        shadow: None,
        allowed: true,
        provider: Some(route.provider),
        model: Some(route.model.clone()),
        effort: Some(route.effort),
        effective_risk: risk,
        escalated_risk: false,
        reason: "selected".into(),
        considered_providers: vec![ProviderConsideration {
            provider: route.provider,
            eligible: true,
            model: Some(route.model),
            effort: Some(route.effort),
            session_pct,
            weekly_pct,
            reason: "eligible".into(),
        }],
        fallback: None,
        eligible_fallbacks: Vec::new(),
    };
    apply_as(&mut decision, escalated, toggles, snap, rule, policy, now);
    decision
}

#[cfg(test)]
#[path = "step_down_tests.rs"]
mod tests;
