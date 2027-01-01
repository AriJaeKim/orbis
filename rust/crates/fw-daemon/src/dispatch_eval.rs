//! Deterministic `<1ms` zero-token task evaluation and model/provider routing.
//!
//! Evaluates a [`DispatchEvalRequest`] against the live daemon snapshot meters,
//! provider registry metadata, and host physical RAM pressure without network
//! calls, subprocesses, or LLM tokens.
//!
//! Safety invariants:
//! - **Fail-closed telemetry:** missing, `ok: false`, stale, expired, demo, or
//!   out-of-range meters are never coerced to `0%`.
//! - Workers stop at 85% on either window, including reviews and burn windows.
//! - **Blind review isolation:** when `task_kind == blind_review`,
//!   `author_provider` is required (held with `missing_author_provider` when
//!   omitted or `null`), and `author_provider` is never recommended or used as
//!   fallback.
//! - **High-risk path auto-escalation:** touching sensitive areas (`updater`,
//!   `hooks`, `auth`, `secrets`, `install`, `neon_merge`, `gate_queue`,
//!   `migrations`, `deploy`) automatically escalates `risk_level` to `high`.
//! - **Task-aligned model catalog:** eliminates "always flagship high" habits
//!   and never recommends forbidden models.
#![forbid(unsafe_code)]

pub(crate) mod burn_goals;
#[cfg(test)]
mod burn_goals_tests;
pub(crate) mod usage;
mod models;
pub(crate) mod effort_matrix;
#[cfg(test)]
mod catalog_tests;
pub(crate) mod ml_isolation;
#[cfg(test)]
mod ml_isolation_tests;
#[cfg(test)]
mod quota_tests;
mod request;
pub(crate) use crate::ports::models::{ASTRA_MODEL, ModelTier, TERRA_MODEL};
pub(crate) use models::{
    canonical_id, capability_id, catalog_allows, model_burn_override, schedule_default, select_tier, tier_models,
    valid_catalog_id,
};
use models::{RankedChoice, Selector};

use crate::{
    host::{MemoryPressure, MemorySnapshot, classify_used_percent, snapshot_from_bytes},
    toggles::ToggleState,
};
use chrono::{DateTime, Utc};
use fw_core::{
    maximize_usage::DEFAULT_MAX_TELEMETRY_AGE_S,
    pacing::{
        DEFAULT_PRE_RESET_BURN_WINDOW_MINS, MAX_PRE_RESET_BURN_WINDOW_MINS,
        MIN_PRE_RESET_BURN_WINDOW_MINS, QUOTA_EXHAUSTED_PCT, pre_reset_burn_window_state,
    },
    routing_receipt::{RouteCandidate, prepare_eligible_menu},
    source_utilization::normalize_utilization_pct,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Maximum JSON request body size accepted by `POST /v1/dispatch/evaluate` (16 KiB).
pub const MAX_DISPATCH_EVAL_BODY_BYTES: usize = 16 * 1024;

/// Worker quota is independent of the requesting session.
pub use fw_core::pacing::burn_plan::WORKER_CAP_PCT;

/// Hard session/weekly utilization cap for global pace and burn advice.
pub use fw_core::pacing::burn_plan::HARD_CAP_PCT;

/// Maximum tolerated future clock skew on meter timestamps, in seconds.
const FUTURE_SKEW_S: f64 = 300.0;
const SESSION_WINDOW_MINS: u64 = 300;
const WEEKLY_WINDOW_MINS: u64 = 10_080;
const SECONDS_PER_MINUTE: f64 = 60.0;
const MILLIS_PER_SECOND: f64 = 1000.0;
const RESET_ROUNDING_TOLERANCE_S: f64 = 1.0;

/// Models that must never be recommended by the deterministic evaluator.
#[cfg(not(test))]
pub const FORBIDDEN_MODELS: &[&str] = &[];
// Keep denylist regression coverage independent of real provider availability.
#[cfg(test)]
pub const FORBIDDEN_MODELS: &[&str] = &["gemini-4-blocked"];

/// Path markers that automatically escalate `risk_level` to `high`.
pub const HIGH_RISK_PATH_MARKERS: [&str; 13] = [
    "updater",
    "updates",
    "update",
    "install",
    "release",
    "rollback",
    "hooks",
    "auth",
    "secrets",
    "neon_merge",
    "gate_queue",
    "migrations",
    "deploy",
];

pub use fw_contract::dispatch::{DispatchTaskKind as TaskKind, RiskLevel, ScopeSize};
pub use fw_core::policy_eval::compute::ProviderKind;

pub use fw_core::family_adapter::Effort as EffortLevel;

/// Request payload for `POST /v1/dispatch/evaluate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DispatchEvalRequest {
    pub task_kind: TaskKind,
    pub risk_level: RiskLevel,
    #[serde(default)]
    pub scope_size: Option<ScopeSize>,
    #[serde(default, alias = "author")]
    pub author_provider: Option<ProviderKind>,
    #[serde(default, alias = "reviewer_provider", skip_serializing_if = "Option::is_none")]
    pub reviewer_family: Option<ProviderKind>,
    #[serde(default)]
    pub touched_paths: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touches_ml: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_context: Option<String>,
}

/// Backup provider/model recommendation when more than one provider is eligible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FallbackRoute {
    pub provider: ProviderKind,
    pub model: String,
    pub effort: EffortLevel,
}

/// Per-provider evaluation trace returned in [`DispatchDecision::considered_providers`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConsideration {
    pub provider: ProviderKind,
    pub eligible: bool,
    pub model: Option<String>,
    pub effort: Option<EffortLevel>,
    pub session_pct: Option<f64>,
    pub weekly_pct: Option<f64>,
    pub reason: String,
}

/// Compare only eligible candidates. The shadow winner never overrides a pin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShadowRouting {
    pub baseline: ProviderKind,
    pub suggested: ProviderKind,
    pub selected: ProviderKind,
    pub sample_count: usize,
    pub demoted: Vec<ProviderKind>,
    pub recovery_probe: Option<FallbackRoute>,
}

/// Structured routing decision returned by `POST /v1/dispatch/evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DispatchDecision {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow: Option<ShadowRouting>,
    pub allowed: bool,
    pub provider: Option<ProviderKind>,
    pub model: Option<String>,
    pub effort: Option<EffortLevel>,
    pub effective_risk: RiskLevel,
    pub escalated_risk: bool,
    pub reason: String,
    pub considered_providers: Vec<ProviderConsideration>,
    pub fallback: Option<FallbackRoute>,
    #[serde(default)]
    pub eligible_fallbacks: Vec<FallbackRoute>,
}

/// Returns `true` when `path` touches any high-risk marker in [`HIGH_RISK_PATH_MARKERS`].
#[must_use]
pub fn is_high_risk_path(path: &str) -> bool {
    // Fold the neon-merge and gate-queue aliases into the canonical markers.
    let normalized = path.trim().replace('-', "_").to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    if HIGH_RISK_PATH_MARKERS.iter().any(|&marker| {
        !matches!(marker, "auth" | "update" | "updates" | "install") && normalized.contains(marker)
    }) {
        return true;
    }
    // Check `auth`, `update`/`updates`, and `install`/`installer` at token boundaries so
    // `auth.rs`, `auth/login.ts`, `auth_guard.rs`, `oauth.rs`, `desktop/src-tauri/src/updates.rs`,
    // `self_update.ps1`, `tools/install.py`, `scripts/install_daemon.ps1`, and `src/installer/mod.rs`
    // escalate while unrelated words like `author.rs`, `updated_at.rs`, or `installments.rs` do not.
    normalized.split(['/', '\\', '.', '_']).any(|tok| {
        HIGH_RISK_PATH_MARKERS.contains(&tok) || matches!(
            tok,
            "oauth"
                | "oauth2"
                | "authn"
                | "authz"
                | "reauth"
                | "unauth"
                | "selfupdate"
                | "autoupdate"
                | "installer"
                | "installers"
                | "uninstall"
                | "uninstaller"
                | "reinstall"
                | "preinstall"
                | "postinstall"
        )
    })
}

/// Returns the `(effective_risk, escalated_risk)` pair for a request.
#[must_use]
pub fn resolve_risk(req: &DispatchEvalRequest) -> (RiskLevel, bool) {
    let touches_high_risk = req
        .touched_paths
        .as_deref()
        .is_some_and(|paths| paths.iter().any(|p| is_high_risk_path(p)));
    if touches_high_risk && req.risk_level != RiskLevel::High {
        (RiskLevel::High, true)
    } else {
        (req.risk_level, false)
    }
}

mod meters;
pub(crate) use meters::*;

/// Burn slots are reserved for substantive worker models, including when
/// a legacy settings file explicitly enables a lightweight model.
pub(crate) fn burn_model_allowed(id: &str) -> bool {
    !id.trim().is_empty() && !id.split(|c: char| !c.is_ascii_alphanumeric()).any(|part| {
        ["haiku", "luna", "terra", "carbon", "hydrogen"]
            .iter()
            .any(|name| part.eq_ignore_ascii_case(name))
    })
}

pub(crate) fn model_burn_modes(toggles: &ToggleState) -> Value {
    let mut modes = serde_json::json!(toggles.burn_mode_models);
    for key in toggles.burn_mode_models.keys() {
        let legacy = key.trim().to_ascii_lowercase();
        let current = effort_matrix::successor(&legacy);
        if current != legacy {
            // Resolve explicit current choices and conflicting legacy keys in one place.
            modes[current] = toggles.is_model_burn_enabled("", current).into();
        }
    }
    if let Some(entries) = modes.as_object_mut() {
        entries.retain(|model, _| burn_model_allowed(model));
    }
    modes
}

pub(crate) fn overlay_pre_reset_burn_windows(status: &mut Value, toggles: &ToggleState) {
    if let Some(obj) = status.as_object_mut() {
        usage::overlay_pacing_caps(obj, toggles);
        obj.insert("model_burn_modes".into(), model_burn_modes(toggles));
        obj.insert("burn_goals".into(), serde_json::json!(toggles.burn_goals));
        obj.insert(
            "provider_burn_modes".into(),
            Value::Object(ProviderKind::ALL.into_iter().map(|provider| {
                let name = provider.as_str();
                (name.into(), toggles.is_model_burn_enabled(name, "").into())
            }).collect()),
        );
        obj.insert(
            "provider_pre_reset_burn_windows".into(),
            Value::Object(
                toggles
                    .provider_pacing
                    .iter()
                    .filter_map(|(key, p)| Some((key.clone(), p.pre_reset_burn_window_mins?.into())))
                    .collect(),
            ),
        );
    }
}

pub(crate) fn pre_reset_burn_status(
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Value {
    let mut rows = serde_json::Map::new();
    for provider in [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
    ] {
        let reading = if is_demo_object(status) {
            MeterReading::Unusable("demo_telemetry")
        } else {
            read_cloud_meter(status, provider, now)
        };
        let capped_or_held =
            crate::web_host_routes::endpoint_is_held(status, providers, None, provider.as_str())
                || provider_is_disabled(providers, provider)
                || match &reading {
                    MeterReading::Known {
                        session, weekly, ..
                    } => {
                        let (session_cap, weekly_cap) = provider_caps(providers, provider);
                        session
                            .zip(session_cap)
                            .is_some_and(|(window, cap)| window.pct >= cap)
                            || weekly
                                .zip(weekly_cap)
                                .is_some_and(|(window, cap)| window.pct >= cap)
                    }
                    MeterReading::Unusable(_) => false,
                };
        rows.insert(
            provider.as_str().into(),
            serde_json::json!({
                "pre_reset_burn_window_mins": pre_reset_burn_window_mins(status, provider),
                "pre_reset_burn_active": if capped_or_held {
                    Some(false)
                } else {
                    pre_reset_burn_active(status, provider, &reading, now)
                },
            }),
        );
    }
    serde_json::json!({
        "providers": rows,
        "min_window_mins": MIN_PRE_RESET_BURN_WINDOW_MINS,
        "max_window_mins": MAX_PRE_RESET_BURN_WINDOW_MINS,
    })
}

pub(crate) fn check_local_online(
    provider: ProviderKind,
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Result<(), &'static str> {
    let offline = if provider == ProviderKind::Qwen4 { "qwen4_offline" } else { "bonsai_offline" };
    let check_obj = |obj: &Value| -> Option<Result<(), &'static str>> {
        if !obj.is_object() {
            return None;
        }
        if is_demo_object(obj) {
            return Some(Err("demo_telemetry"));
        }
        if obj["stale"] == Value::Bool(true) || is_timestamp_stale(&obj["as_of"], now) {
            return Some(Err("stale_telemetry"));
        }
        if obj["ok"] == Value::Bool(false)
            || obj["online"] == Value::Bool(false)
            || obj["running"] == Value::Bool(false)
            || obj["reachable"] == Value::Bool(false)
            || obj["healthy"] == Value::Bool(false)
        {
            return Some(Err(offline));
        }
        if obj["ok"] == Value::Bool(true)
            || obj["online"] == Value::Bool(true)
            || obj["running"] == Value::Bool(true)
            || obj["healthy"] == Value::Bool(true)
            || matches!(
                obj.get("state").and_then(Value::as_str),
                Some("active" | "warm_idle" | "online" | "ready")
            )
        {
            return Some(Ok(()));
        }
        Some(Err(offline))
    };

    if let Some(res) = status
        .get("meters")
        .and_then(|m| m.get(provider.as_str()))
        .and_then(check_obj)
    {
        return res;
    }
    if let Some(res) = status.get(provider.as_str()).and_then(check_obj) {
        return res;
    }
    if let Some(res) = provider_entry(providers, provider).and_then(check_obj) {
        return res;
    }
    Err(offline)
}

/// Exact schedule pins and ranked candidates share the same meter gates.
pub(crate) fn check_cloud_quota(
    providers: &Value,
    provider: ProviderKind,
    reading: &MeterReading,
    worker_status: Option<&Value>,
) -> Result<(), &'static str> {
    let (session, weekly, limit_reached) = match reading {
        MeterReading::Unusable(why) => return Err(why),
        MeterReading::Known { session, weekly, limit_reached } => {
            (session, weekly.ok_or("unknown_telemetry")?, *limit_reached)
        }
    };
    // Orchestrators bypass saved pacing limits, but never the registry or global cap.
    let saved = worker_status.map_or((WORKER_CAP_PCT, WORKER_CAP_PCT), |status| {
        usage::saved_worker_caps(status, None, provider)
    });
    let (hard_session, hard_week) = worker_caps(providers, provider, saved);
    if limit_reached || session.is_some_and(|w| w.pct >= hard_session) || weekly.pct >= hard_week {
        return Err("hard_cap");
    }
    Ok(())
}

/// Evaluates a dispatch request deterministically at `now` with an optional
/// live [`MemorySnapshot`] (takes precedence over host memory embedded in `status`).
#[must_use]
pub fn evaluate_at(
    req: &DispatchEvalRequest,
    status: &Value,
    providers: &Value,
    host_memory: Option<MemorySnapshot>,
    now: DateTime<Utc>,
) -> DispatchDecision {
    evaluate_for_tier(
        req,
        status,
        providers,
        host_memory,
        now,
        TierSelection::default(),
        |_| true,
    )
}

#[derive(Default)]
pub(crate) struct TierSelection<'a> {
    pub is_orchestrator: bool,
    pub tier: Option<ModelTier>,
    pub rule: Option<&'a crate::auto_task_routing::AutoRoutingRule>,
    pub policy: Option<&'a crate::auto_router::AutoRoutePolicy>,
}

pub(crate) fn evaluate_for_tier(
    req: &DispatchEvalRequest,
    status: &Value,
    providers: &Value,
    host_memory: Option<MemorySnapshot>,
    now: DateTime<Utc>,
    selection: TierSelection<'_>,
    allows_provider: impl Fn(ProviderKind) -> bool,
) -> DispatchDecision {
    let (mut effective_risk, mut escalated_risk) = resolve_risk(req);
    if selection.policy.is_some_and(|p| p.is_high_risk) && effective_risk != RiskLevel::High {
        effective_risk = RiskLevel::High;
        escalated_risk = true;
    }
    let tier = selection
        .tier
        .unwrap_or_else(|| select_tier(req.task_kind, effective_risk, req.effective_scope()));
    let ram = resolve_host_memory(status, host_memory);
    let ram_critical = ram.is_some_and(|m| m.pressure == MemoryPressure::Critical);
    let snapshot_demo = is_demo_object(status);
    let missing_author_provider =
        req.task_kind == TaskKind::BlindReview && req.author_provider.is_none();

    let ml = req.has_ml_context() || selection.policy.is_some_and(|p| p.ml_isolation());
    let ml = ml && selection.policy.is_none_or(|p| p.claude_ml_context_isolation);
    let plan = effort_matrix::Plan::new(req, tier, &selection, ml, status, providers, now);
    let mut considerations = Vec::with_capacity(ProviderKind::ALL.len());
    let mut route_candidates = Vec::with_capacity(ProviderKind::ALL.len());
    let mut ranked = Vec::new();

    for provider in ProviderKind::ALL {
        // Track host-menu eligibility gates for fw_core::routing_receipt reuse.
        let mut installed = true;
        let mut enabled = true;
        let mut login_valid = true;
        let mut within_budget = true;
        let mut within_quota = true;
        let mut session_pct = None;
        let mut weekly_pct = None;
        let mut reject_reason: Option<&'static str> = None;
        let reading = provider.has_weekly_quota().then(|| read_cloud_meter(status, provider, now));
        let choice = plan.first(provider);

        if snapshot_demo {
            login_valid = false;
            reject_reason = Some("demo_telemetry");
        } else if ram_critical {
            within_budget = false;
            reject_reason = Some("host_ram_critical");
        } else if missing_author_provider {
            within_quota = false;
            reject_reason = Some("missing_author_provider");
        } else if req.task_kind == TaskKind::BlindReview && req.author_provider == Some(provider) {
            within_quota = false;
            reject_reason = Some("blind_review_same_provider");
        } else if req.task_kind == TaskKind::BlindReview
            && (req.reviewer_family != Some(provider) || !provider.has_weekly_quota())
        {
            enabled = false;
            reject_reason = Some(if req.reviewer_family.is_none() {
                "missing_reviewer_family"
            } else {
                "reviewer_family_mismatch"
            });
        } else if choice.is_none() {
            within_budget = false;
            reject_reason = Some("tier_mismatch");
        } else if !selection.is_orchestrator
            && crate::web_host_routes::endpoint_is_held(status, providers, None, provider.as_str())
        {
            within_quota = false;
            reject_reason = Some("provider_pacing_hold");
        } else if !allows_provider(provider) || provider_is_disabled(providers, provider)
            || selection.policy.is_some_and(|p| !crate::managed::allows(p.managed.as_ref(), provider.as_str()))
        {
            enabled = false;
            reject_reason = Some("provider_disabled");
        } else if provider == ProviderKind::Qwen4 && ram.is_none_or(|m| m.used_percent >= f64::from(fw_core::policy_eval::compute::LOCAL_RAM_CEILING_PCT)) {
            within_budget = false;
            reject_reason = Some("local_ram_unavailable");
        } else if let Some(reading) = reading {
            if let MeterReading::Known { session, weekly, .. } = &reading {
                session_pct = session.map(|w| w.pct);
                weekly_pct = weekly.map(|w| w.pct);
            }
            let worker_status = (!selection.is_orchestrator).then_some(status);
            if let Err(why) = check_cloud_quota(providers, provider, &reading, worker_status) {
                if why == "hard_cap" {
                    within_quota = false;
                } else {
                    login_valid = false;
                }
                reject_reason = Some(why);
            }
        } else if let Err(why) = check_local_online(provider, status, providers, now) {
            installed = false;
            login_valid = false;
            reject_reason = Some(why);
        }
        let model_name = choice.as_ref().map(|c| c.model.to_owned());
        let effort = choice.as_ref().map(|c| c.effort);
        let candidate_id = format!(
            "{}:{}",
            provider.as_str(),
            model_name.as_deref().unwrap_or("none")
        );
        route_candidates.push(RouteCandidate {
            id: candidate_id.clone(),
            provider: provider.as_str().to_owned(),
            model: model_name.clone().unwrap_or_default(),
            installed,
            enabled,
            login_valid,
            within_budget,
            within_quota,
        });

        let eligible = reject_reason.is_none();
        considerations.push(ProviderConsideration {
            provider,
            eligible,
            model: model_name,
            effort,
            session_pct,
            weekly_pct,
            reason: reject_reason.unwrap_or("eligible").to_owned(),
        });

        if eligible && let Some(choice) = choice {
            ranked.push((candidate_id, choice));
        }
    }

    // Re-filter against fw-core's host-owned eligible menu contract.
    let menu = prepare_eligible_menu(&route_candidates);
    let menu_ids: std::collections::BTreeSet<&str> = menu.iter().map(|c| c.id.as_str()).collect();
    ranked.retain(|(id, _)| menu_ids.contains(id.as_str()));

    ranked.sort_by_key(|(_, c)| c.key());
    if let Some(policy) = selection.policy {
        for peers in ranked.chunk_by_mut(|a, b| a.1.rank == b.1.rank) {
            policy.calibration.break_tie(peers, |(_, c)| {
                (c.provider.as_str().to_owned(), c.model.to_owned())
            });
            // Preserve burn and quota priority, then calibration on equal drift.
            if peers.len() > 1 && !policy.drift.is_empty() {
                let score = |c: &RankedChoice| policy.drift_score(c.provider.as_str(), c.model, 1.0);
                peers.sort_by(|(_, a), (_, b)| score(b).total_cmp(&score(a)));
            }
        }
    }

    let mut shadow = None;
    if let Some(policy) = selection.policy
        && let Some((_, baseline)) = ranked.first()
        && !selection.rule.is_some_and(|rule| rule.is_pinned())
    {
        use crate::model_drift::routing::GatewayHealth;
        let feedback = &policy.feedback;
        let baseline = baseline.provider;
        let health = |p| feedback.health.get(&p).copied().unwrap_or(GatewayHealth::Normal);
        let demoted: Vec<_> = ranked.iter().map(|(_, c)| c.provider)
            .filter(|&p| health(p) != GatewayHealth::Normal).collect();
        let sample_count = ranked.iter().filter_map(|(_, c)| {
            feedback.quality.get(&(c.provider, c.model.into())).map(|&(_, n)| n)
        }).sum();
        if sample_count > 0 || !demoted.is_empty() {
            let recovery_probe = ranked.iter().find(|(_, c)| health(c.provider) == GatewayHealth::ProbeDue)
                .map(|(_, c)| FallbackRoute {provider:c.provider, model:c.model.into(), effort:c.effort});
            let quality = |c: &RankedChoice| {
                const NEUTRAL_BPS: u32 = 5_000;
                std::cmp::Reverse(feedback.score(c.provider, c.model).unwrap_or(NEUTRAL_BPS))
            };
            // Quality breaks utilization ties. A gateway outage demotes the provider across tiers.
            ranked.sort_by_key(|(_, c)| (health(c.provider) != GatewayHealth::Normal, c.rank, quality(c)));
            let selected = ranked[0].1.provider;
            let suggested = ranked.iter().min_by_key(|(_, c)| (health(c.provider) != GatewayHealth::Normal, quality(c)))
                .expect("nonempty eligible set").1.provider;
            shadow = Some(ShadowRouting {baseline, selected, suggested, sample_count, demoted, recovery_probe});
        }
    }
    plan.order(&mut ranked);
    if let Some((_, primary)) = ranked.first() {
        // Ordered routing rules can supersede the feedback tie-breaker.
        if let Some(trace) = &mut shadow {
            trace.selected = primary.provider;
        }
        let eligible_fallbacks: Vec<_> = ranked.iter().skip(1).map(|(_, fb)| FallbackRoute {
            provider: fb.provider,
            model: fb.model.to_owned(),
            effort: fb.effort,
        }).collect();
        let reason = if primary.provider == ProviderKind::Bonsai {
            "selected_local_bonsai"
        } else if escalated_risk {
            "selected_flagship_escalated_risk"
        } else if primary.provider == ProviderKind::Qwen4 {
            "selected_local_qwen4"
        } else {
            match tier {
                ModelTier::Flagship if effective_risk == RiskLevel::High => "selected_flagship_high_risk",
                ModelTier::Flagship => "selected_complex",
                ModelTier::MidWeight => "selected_midweight",
                ModelTier::Lightweight => "selected_lightweight",
            }
        };
        DispatchDecision {
            shadow,
            allowed: true,
            provider: Some(primary.provider),
            model: Some(primary.model.to_owned()),
            effort: Some(primary.effort),
            effective_risk,
            escalated_risk,
            reason: reason.to_owned(),
            considered_providers: considerations,
            fallback: eligible_fallbacks.first().cloned(),
            eligible_fallbacks,
        }
    } else {
        let reason = summarize_hold_reason(
            snapshot_demo,
            ram_critical,
            missing_author_provider,
            &considerations,
        );
        DispatchDecision {
            shadow: None,
            allowed: false,
            provider: None,
            model: None,
            effort: None,
            effective_risk,
            escalated_risk,
            reason: reason.to_owned(),
            considered_providers: considerations,
            fallback: None,
            eligible_fallbacks: Vec::new(),
        }
    }
}

fn summarize_hold_reason(
    snapshot_demo: bool,
    ram_critical: bool,
    missing_author_provider: bool,
    considerations: &[ProviderConsideration],
) -> &'static str {
    if snapshot_demo {
        return "demo_telemetry";
    }
    if ram_critical {
        return "host_ram_critical";
    }
    if missing_author_provider {
        return "missing_author_provider";
    }
    let relevant: Vec<&str> = considerations
        .iter()
        .filter(|c| {
            !matches!(
                c.reason.as_str(),
                "tier_mismatch" | "local_ram_unavailable" | "qwen4_offline" | "bonsai_offline" | "blind_review_same_provider" | "reviewer_family_mismatch"
            )
        })
        .map(|c| c.reason.as_str())
        .collect();
    if relevant.contains(&"missing_reviewer_family") {
        return "missing_reviewer_family";
    }
    if !relevant.is_empty() && relevant.iter().all(|r| *r == "hard_cap") {
        return "hard_cap";
    }
    if !relevant.is_empty()
        && relevant.iter().all(|r| {
            matches!(
                *r,
                "unknown_telemetry" | "stale_telemetry" | "demo_telemetry"
            )
        })
    {
        return "unknown_telemetry";
    }
    "no_eligible_provider"
}

#[cfg(test)]
mod tests;
