//! Private scheduler admission. Only the scheduler supplies the role. A pacing
//! exemption never manufactures a healthy meter or an enabled endpoint.
use super::*;
use crate::dispatch_eval;
use crate::auto_task_routing::{AutoRoutingRule, TaskTier};
use crate::dispatch_eval::DispatchDecision;
use crate::host::{MemoryPressure, MemorySnapshot};
use crate::slot_refill_publisher::live::step_down as ladder;
use fw_core::policy_eval::compute::{ComputeContext, LOCAL_RAM_CEILING_PCT};

// Scheduled Claude uses dontAsk even when no permission mode was requested.
// Interactive selection shares endpoint checks but does not inject this flag.
pub(in crate::web_host_routes) fn check_scheduled_mode(
    name: &str,
    policy: Option<&fw_core::managed_policy::ManagedPolicy>,
) -> Result<(), &'static str> {
    if cloud_kind(name) == Some(ProviderKind::Claude)
        && RuntimeMode::Auto.is_above(policy.and_then(|p| p.limits.max_runtime_mode))
    {
        return Err("runtime_mode_ceiling");
    }
    Ok(())
}

pub(in crate::web_host_routes) fn scheduled_allowed(
    name: &str,
    policy: Option<&fw_core::managed_policy::ManagedPolicy>,
) -> bool {
    check_scheduled_mode(name, policy).is_ok() && crate::managed::allows(policy, name)
}

pub(crate) fn overlay_pacing_status(
    status: &Value,
    toggle_state: Option<&ToggleState>,
    toggle_unavailable: bool,
) -> Option<Value> {
    if toggle_state.is_none() && !toggle_unavailable {
        return None;
    }
    let mut pacing_status = status.clone();
    if let Some(state) = toggle_state {
        crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut pacing_status, state);
        crate::runtime::overlay_persisted_pacing_modes(
            &mut pacing_status,
            &Value::Null,
            Some(state),
        );
    } else if let Some(obj) = pacing_status.as_object_mut() {
        obj.insert("pre_reset_burn_settings_unavailable".into(), Value::Bool(true));
    }
    Some(pacing_status)
}

/// Apply the same eligibility mask to initial Auto selection and every retry.
/// Scheduled Auto runs require tools, including on retries.
pub(crate) fn auto_providers(
    snap: &Snapshot<'_>,
    assignment: Option<&[String]>,
    orchestrator: bool,
    toggle_unavailable: bool,
    managed: Option<&fw_core::managed_policy::ManagedPolicy>,
) -> Value {
    let mut providers = snap.providers.clone();
    disable_provider_in_map(&mut providers, "bonsai");
    for kind in SCHEDULE_TOOL_CAPABLE_PROVIDERS {
        let name = kind.as_str();
        if toggle_unavailable
            || !scheduled_allowed(name, managed)
            || !endpoint_available(snap.status, snap.providers, None, name, orchestrator)
            || assignment.is_some_and(|ids| !crate::threads::project_assignment::permits(ids, name))
        {
            disable_provider_in_map(&mut providers, name);
        }
    }
    providers
}

pub(super) fn scheduled_available(
    status: &Value,
    providers: &Value,
    toggle_state: Option<&ToggleState>,
    toggle_unavailable: bool,
    name: &str,
    orchestrator: bool,
) -> bool {
    (!toggle_unavailable || orchestrator)
        && fw_core::managed_policy::read_system_managed_policy().is_ok_and(|policy| {
            scheduled_allowed(name, policy.as_ref())
                && endpoint_available(status, providers, toggle_state, name, orchestrator)
        })
}

pub(crate) fn available(status: &Value, providers: &Value, name: &str, orchestrator: bool) -> bool {
    crate::managed::check(name).is_ok()
        && endpoint_available(status, providers, None, name, orchestrator)
}

pub(crate) fn endpoint_flags_available(status: &Value, providers: &Value, name: &str) -> bool {
    provider_name_aliases(name)
        .iter()
        .copied()
        .chain([name])
        .all(|key| {
            let endpoint = &providers[key];
            let meter = &status["meters"][key];
            [endpoint, meter].into_iter().all(|entry| {
                [
                    "enabled",
                    "available",
                    "installed",
                    "authenticated",
                    "login_valid",
                    "auth_ok",
                ]
                .iter()
                .all(|field| entry[*field] != false)
            })
        })
}

fn endpoint_available(
    status: &Value,
    providers: &Value,
    toggle_state: Option<&ToggleState>,
    name: &str,
    orchestrator: bool,
) -> bool {
    (orchestrator || !endpoint_is_held(status, providers, toggle_state, name))
        && endpoint_flags_available(status, providers, name)
}

pub(in crate::web_host_routes) fn cloud_kind(name: &str) -> Option<ProviderKind> {
    SCHEDULE_TOOL_CAPABLE_PROVIDERS
        .into_iter()
        .find(|&kind| provider_aliases(kind).contains(&name))
}

// Also used by interactive project assignment. An unclassified thread may
// have no quota meter, but known exhaustion still prevents selection.
pub(crate) fn project_available(
    snap: &Snapshot<'_>,
    name: &str,
    orchestrator: bool,
    now: DateTime<Utc>,
) -> bool {
    available(snap.status, snap.providers, name, orchestrator)
        && (orchestrator
            || !cloud_kind(name)
                .is_some_and(|kind| dispatch_eval::known_quota_exhausted(snap.status, kind, now)))
}

pub(super) fn safe_memory(
    status: &Value,
    providers: &Value,
    live: Option<MemorySnapshot>,
) -> Result<Option<MemorySnapshot>, &'static str> {
    if !status.is_object()
        || !providers.is_object()
        || dispatch_eval::is_demo_object(status)
        || status["stale"] == true
        || status["ok"] == false
        || !status["error"].is_null()
    {
        return Err("schedule_snapshot_unavailable");
    }
    let memory = dispatch_eval::resolve_host_memory(status, live);
    if memory.is_some_and(|m| m.pressure == MemoryPressure::Critical) {
        return Err("host_ram_critical");
    }
    Ok(memory)
}

pub(in crate::web_host_routes) fn request(context: ComputeContext, reviewer: ProviderKind) -> DispatchEvalRequest {
    DispatchEvalRequest {
        task_kind: if context.blind_review {
            TaskKind::BlindReview
        } else {
            TaskKind::Implementation
        },
        risk_level: RiskLevel::Medium,
        scope_size: Some(ScopeSize::Medium),
        reviewer_family: context.blind_review.then_some(reviewer),
        author_provider: context.author_provider,
        touched_paths: None,
        touches_ml: None,
        prompt_context: None,
    }
}

pub(in crate::web_host_routes) fn schedule_policy(
    request: &ResolvedPromptRequest,
    state: Option<&ToggleState>,
) -> AutoRoutePolicy {
    let mut policy = AutoRoutePolicy::default();
    policy.sync_ml_isolation(state);
    request.inspect_outbound(&mut policy);
    policy
}

/// The rule matching [`request`]'s tier. `pin` names a model the ladder must keep.
fn ladder_rule(pin: Option<&str>) -> Option<AutoRoutingRule> {
    let mut rule = crate::auto_task_routing::default_rules()
        .into_iter()
        .find(|rule| rule.tier == TaskTier::Standard)?;
    if let Some(model) = pin {
        rule.model = model.to_owned();
    }
    Some(rule)
}

fn log_step_down(decision: &DispatchDecision) {
    if decision.reason.starts_with("step_down_") {
        eprintln!(
            "[schedule_admission] {}: provider={} model={} effort={}",
            decision.reason,
            decision.provider.map_or("none", ProviderKind::as_str),
            decision.model.as_deref().unwrap_or("none"),
            decision.effort.map_or("none", EffortLevel::as_str),
        );
    }
}

/// Apply the step-down ladder to an Auto decision, as `/v1/dispatch/evaluate` does. The
/// ladder's reason replaces the decision's. Orchestrators are exempt.
pub(in crate::web_host_routes) fn step_down_auto(
    decision: &mut DispatchDecision,
    snap: &Snapshot<'_>,
    toggle_state: Option<&ToggleState>,
    policy: &AutoRoutePolicy,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) {
    if let Some(toggles) = toggle_state.filter(|_| !is_orchestrator)
        && let Some(rule) = ladder_rule(None)
    {
        ladder::apply(decision, toggles, snap, &rule, policy, now);
        log_step_down(decision);
    }
}

/// Apply the ladder to a route whose provider is fixed. `None` means the ladder holds that
/// provider, or that an `escalated` route's model does not offer the lower effort it needs.
/// `model_pinned` keeps the model, and `critical` work keeps model and effort.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent input to the admission decision"
)]
pub(in crate::web_host_routes) fn step_down_route(
    route: dispatch_eval::FallbackRoute,
    model_pinned: bool,
    critical: bool,
    escalated: bool,
    snap: &Snapshot<'_>,
    toggle_state: Option<&ToggleState>,
    policy: &AutoRoutePolicy,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Option<dispatch_eval::FallbackRoute> {
    let rule = ladder_rule(model_pinned.then_some(route.model.as_str()));
    let (Some(toggles), Some(rule)) = (toggle_state.filter(|_| !is_orchestrator), rule) else {
        return Some(route);
    };
    let risk = if critical { RiskLevel::High } else { RiskLevel::Medium };
    let decision = ladder::apply_to_route(route, escalated, risk, toggles, snap, &rule, policy, now);
    log_step_down(&decision);
    Some(dispatch_eval::FallbackRoute {
        provider: decision.provider?,
        model: decision.model?,
        effort: decision.effort?,
    })
}

/// Whether `providers` explicitly marks a configured model row as retired/sundowned.
pub(super) fn configured_model_retired(providers: &Value, name: &str, id: &str, base: &str) -> bool {
    provider_name_aliases(name)
        .iter()
        .copied()
        .chain([name])
        .filter_map(|key| providers.get(key)?.get("models")?.as_array())
        .flatten()
        .any(|row| {
            let matches_id = row
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|m| m.eq_ignore_ascii_case(id) || m.eq_ignore_ascii_case(base));
            matches_id
                && (row.get("sundowned").and_then(Value::as_bool) == Some(true)
                    || row.get("retired").and_then(Value::as_bool) == Some(true))
        })
}

/// Whether the live discovery cache marks `id`/`base` sundowned with a replaceable successor.
fn discovery_model_retired(kind: ProviderKind, id: &str, base: &str) -> bool {
    use crate::model_catalog_routes::ModelCatalogProbe;
    if cfg!(test) {
        return false;
    }
    let Some(probe) = crate::model_catalog_routes::LocalProbe::from_env() else {
        return false;
    };
    let Some(catalog) =
        probe.discover(crate::model_registry::catalog_provider(kind.as_str()), false)
    else {
        return false;
    };
    let lookup = |key: &str| catalog.models.iter().find(|m| m.id.eq_ignore_ascii_case(key));
    let Some(model) = lookup(id).or_else(|| lookup(base)) else {
        return false;
    };
    let replaceable = model.superseded_by.as_deref().is_none_or(|next| {
        crate::ports::models::CATALOG
            .iter()
            .any(|m| m.id.eq_ignore_ascii_case(next))
    });
    model.sundowned && replaceable
}

/// A scheduled target is already chosen. A different model's eligibility says
/// nothing about this pin, even when it uses the same quota meter.
#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent input to the admission decision"
)]
pub(super) fn check_cloud_pin(
    snap: &Snapshot<'_>,
    kind: ProviderKind,
    model: Option<&str>,
    effort: Option<&str>,
    policy: &AutoRoutePolicy,
    context: ComputeContext,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Result<(), &'static str> {
    if context.blind_review {
        let author = context.author_provider.ok_or("missing_author_provider")?;
        if author == kind {
            return Err("blind_review_same_provider");
        }
    }
    let name = kind.as_str();
    if dispatch_eval::provider_is_disabled(snap.providers, kind)
        || !crate::managed::allows(policy.managed.as_ref(), name)
    {
        return Err("provider_disabled");
    }
    if let Some(id) = model.filter(|id| !matches!(*id, "" | "auto")) {
        let target = if kind == ProviderKind::Antigravity {
            crate::web_host_routes::agy_cli_target(id, effort).0
        } else {
            id
        };
        let base = dispatch_eval::effort_matrix::canonical_alias(kind, target);
        if configured_model_retired(snap.providers, name, id, base)
            || discovery_model_retired(kind, id, base)
        {
            return Err("scheduled_model_retired");
        }
        let lower = base.to_ascii_lowercase();
        let successor = dispatch_eval::effort_matrix::successor(&lower);
        if successor != lower {
            eprintln!(
                "[schedule_admission] warning: scheduled model '{id}' on {name} is retired (successor '{successor}')"
            );
        }
        let score_id = dispatch_eval::capability_id(policy, name, id, dispatch_eval::canonical_id(base));
        if !dispatch_eval::effort_matrix::offers_level(snap.providers, kind, id, effort)
            || !policy.is_candidate_capable(name, score_id)
        {
            return Err("scheduled_model_unavailable");
        }
    }
    let reading = dispatch_eval::read_cloud_meter(snap.status, kind, now);
    let worker_status = (!is_orchestrator).then_some(&**snap.status);
    dispatch_eval::check_cloud_quota(snap.providers, kind, &reading, worker_status)
}

#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent input to the admission decision"
)]
pub(crate) fn admit_pin(
    snap: &Snapshot<'_>,
    name: &str,
    model: Option<&str>,
    effort: Option<&str>,
    policy: &AutoRoutePolicy,
    toggle_state: Option<&ToggleState>,
    toggle_unavailable: bool,
    context: ComputeContext,
    is_orchestrator: bool,
    live: Option<MemorySnapshot>,
    now: DateTime<Utc>,
) -> Result<Option<String>, String> {
    let pacing_status = overlay_pacing_status(snap.status, toggle_state, toggle_unavailable)
        .map(std::sync::Arc::new);
    let status = pacing_status.as_ref().unwrap_or(snap.status);
    let memory = safe_memory(status, snap.providers, live)?;
    if model.is_some_and(is_forbidden_model) || (name == "bonsai" && is_qwen_model(model)) {
        return Err("forbidden_model".into());
    }
    if policy.excludes_ml_target(name, model) {
        return Err("claude_ml_context_excluded".into());
    }
    if policy.claude_ml_context_isolation && policy.ml_isolation()
        && (crate::runner::targets::ml_model(name).is_none()
            || model.is_some_and(|m| !matches!(m, "" | "auto")
                && !crate::runner::targets::ml_target(name, m)))
    {
        return Err("ml_provider_excluded".into());
    }
    if !scheduled_available(
        status,
        snap.providers,
        toggle_state,
        toggle_unavailable,
        name,
        is_orchestrator,
    ) {
        return Err("scheduled_thread_provider_unavailable".into());
    }
    let kind = cloud_kind(name);
    let mut model = model.filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("auto")).map(str::to_owned);
    if let Some(kind) = kind {
        let snap = &Snapshot { status, providers: snap.providers };
        let model_pinned = model.is_some();
        if model.is_none() {
            model = dispatch_eval::schedule_default(kind, snap.providers, status, policy, effort, false)?;
        }
        let check = |model: Option<&str>| {
            check_cloud_pin(snap, kind, model, effort, policy, context, is_orchestrator, now)
        };
        // Runs before the quota check, so a reading over the cap also enters the held band.
        let stepped = step_down_route(
            dispatch_eval::FallbackRoute {
                provider: kind,
                // Empty is the CLI's own default, which the ladder may still replace.
                model: model.clone().unwrap_or_default(),
                effort: effort.and_then(EffortLevel::parse).unwrap_or(EffortLevel::Medium),
            },
            model_pinned,
            context.high_risk || context.blind_review || policy.is_high_risk,
            false,
            snap,
            toggle_state,
            policy,
            is_orchestrator,
            now,
        );
        check(model.as_deref())?;
        // The ladder holds until usage falls clear of the hard cap. Callers already move a
        // `hard_cap` pin to Auto.
        let stepped = stepped.ok_or("hard_cap")?;
        // This returns only a model, so the caller's effort must also suit the lighter one.
        if model.as_deref().unwrap_or_default() != stepped.model
            && check(Some(&stepped.model)).is_ok()
        {
            model = Some(stepped.model);
        }
    } else {
        // An unclassified endpoint cannot establish independent authorship.
        if context.blind_review {
            return Err("blind_review_provider_unverified".into());
        }
        let id = crate::threads::project_assignment::canonical(name)?;
        if let Some(kind) = ProviderKind::ALL.into_iter().find(|k| k.as_str() == id) {
            if let Some(pin) = model.as_deref() {
                if configured_model_retired(snap.providers, name, pin, pin) {
                    return Err("scheduled_model_retired".into());
                }
                if !dispatch_eval::catalog_allows(snap.providers, kind, pin, effort) {
                    return Err("scheduled_model_unavailable".into());
                }
            } else {
                model = dispatch_eval::schedule_default(kind, snap.providers, status, policy, effort, false)?;
            }
        }
        if !matches!(id.as_str(), "qwen4" | "bonsai" | "colab")
            && snap.providers[name]["available"] != true
        {
            return Err("scheduled_thread_provider_unavailable".into());
        }
        if matches!(id.as_str(), "qwen4" | "bonsai")
            && memory.is_none_or(|m| m.used_percent >= f64::from(LOCAL_RAM_CEILING_PCT))
        {
            return Err("local_memory_unavailable".into());
        }
    }
    Ok(model)
}

#[allow(
    clippy::too_many_arguments,
    reason = "each argument is an independent input to the admission decision"
)]
pub(in crate::web_host_routes) fn auto_cli(
    status: &std::sync::Arc<Value>,
    providers: &Value,
    toggle_state: Option<&ToggleState>,
    toggle_unavailable: bool,
    memory: Option<MemorySnapshot>,
    is_orchestrator: bool,
    now: DateTime<Utc>,
    policy: &AutoRoutePolicy,
) -> Option<dispatch_eval::FallbackRoute> {
    if toggle_unavailable && !is_orchestrator {
        return None;
    }
    let pacing_status = overlay_pacing_status(status, toggle_state, toggle_unavailable)
        .map(std::sync::Arc::new);
    let status = pacing_status.as_ref().unwrap_or(status);
    let memory = safe_memory(status, providers, memory).ok()?;
    let mut decision = evaluate_for_tier(
        &request(ComputeContext::default(), ProviderKind::Codex),
        status,
        providers,
        memory,
        now,
        TierSelection {
            is_orchestrator,
            policy: Some(policy),
            ..Default::default()
        },
        |kind| {
            SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind)
                && scheduled_available(
                    status,
                    providers,
                    toggle_state,
                    toggle_unavailable,
                    kind.as_str(),
                    is_orchestrator,
                )
        },
    );
    step_down_auto(
        &mut decision,
        &Snapshot { status, providers },
        toggle_state,
        policy,
        is_orchestrator,
        now,
    );
    if !decision.allowed || decision.model.as_deref().is_some_and(is_forbidden_model) {
        return None;
    }
    let provider = decision.provider?;
    let model = decision.model?;
    let effort = decision.effort?;
    if !dispatch_eval::effort_matrix::offers_level(providers, provider, &model, Some(effort.as_str()))
    {
        return None;
    }
    Some(dispatch_eval::FallbackRoute {
        provider,
        model,
        effort,
    })
}

#[cfg(test)]
#[path = "schedule_admission_preflight_tests.rs"]
mod preflight_tests;
