//! Auto provider selection for prompt requests.

use super::*;

/// Trims a requested project id once, before assignment lookup, backlog, ad-hoc and execution,
/// so a whitespace-padded id cannot miss the project's provider assignment and then be trimmed
/// into the real project at dispatch.
pub(crate) fn normalize_request_project(project: &mut Option<String>) {
    *project = project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
}

pub(crate) fn auto_project(project: &str) -> bool {
    project.eq_ignore_ascii_case("Auto (RAG)") || project.eq_ignore_ascii_case("auto")
}

pub(crate) fn append_workspace_grounding(prompt: &mut String, project: Option<&str>) {
    let workspace = std::env::var_os(CLI_WORKSPACE_DIR_ENV);
    append_workspace_grounding_from(prompt, project, workspace.as_deref());
}

pub(super) fn append_workspace_grounding_from(
    prompt: &mut String,
    project: Option<&str>,
    workspace: Option<&OsStr>,
) {
    if project.is_some_and(|name| !auto_project(name)) {
        return;
    }
    if !prompt.is_empty() {
        prompt.push_str("\n\n");
    }
    prompt.push_str("Workspace context: FW and Fleet Watch refer to this Fleet Watch workspace.");
    if let Some(dir) = resolve_cli_workspace_dir_from(workspace, None)
        && let Some(name) = dir.file_name().and_then(OsStr::to_str)
        && !name.chars().any(char::is_control)
    {
        prompt.push_str(" Active folder: ");
        prompt.push_str(name);
        prompt.push('.');
    }
}

fn route_request(policy: Option<&AutoRoutePolicy>, risk: RiskLevel) -> DispatchEvalRequest {
    let mut task = policy
        .and_then(|p| p.task.clone())
        .unwrap_or_else(|| DispatchEvalRequest::inferred("", &[]));
    task.risk_level = task.risk_level.max(risk);
    task
}

/// Quota-aware `auto` provider selection skipping capped, held, disabled, and stale
/// providers. Fails closed when no provider is eligible (never performs blind fallback).
/// Risk level controls escalation and policy restricts eligible cloud providers.
pub(crate) fn select_auto_provider_for_policy(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    policy: Option<&AutoRoutePolicy>,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    let mut overlay = providers_with_hold_overlay(status, providers);
    if let Some(p) = policy
        && let Some(map) = overlay.as_object_mut()
    {
        for provider in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            let allowed = provider_aliases(provider)
                .iter()
                .any(|alias| p.allows_endpoint(alias));
            if !allowed {
                for &alias in provider_aliases(provider) {
                    let entry = map
                        .entry(alias.to_owned())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(obj) = entry.as_object_mut() {
                        obj.insert("enabled".to_owned(), Value::Bool(false));
                    } else {
                        let mut obj = Map::new();
                        obj.insert("enabled".to_owned(), Value::Bool(false));
                        *entry = Value::Object(obj);
                    }
                }
            }
        }
    }
    let eval_req = route_request(policy, risk_level);
    let decision = evaluate_for_tier(
        &eval_req,
        status,
        &overlay,
        None,
        now,
        TierSelection {
            is_orchestrator: false,
            tier: None,
            rule: None,
            policy,
        },
        |kind| kind != ProviderKind::Qwen4,
    );
    if !decision.allowed {
        return Err("no_eligible_provider");
    }
    let Some(provider) = decision.provider else {
        return Err("no_eligible_provider");
    };
    if let Some(p) = policy
        && !p.allows_endpoint(provider.as_str())
    {
        return Err("no_eligible_provider");
    }
    if let Some(ref model) = decision.model
        && is_forbidden_model(model)
    {
        return Err("forbidden_model");
    }
    Ok((provider.as_str().to_owned(), decision.model))
}

/// Select an eligible cloud/auto candidate while honoring hold gates, `AutoRoutePolicy`,
/// optional `exclude_bonsai`, and burn-mode prioritization.
pub(crate) fn select_cloud_candidate(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    policy: Option<&AutoRoutePolicy>,
    toggles: Option<&ToggleState>,
    exclude_bonsai: bool,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    // The inner dispatch evaluation only sees the snapshot. Keep its modes and
    // limits consistent with the live candidate filter, including on fallback.
    let mut effective;
    let status = if let Some(t) = toggles.filter(|t| !t.provider_pacing.is_empty()) {
        effective = status.clone();
        crate::runtime::overlay_persisted_pacing_modes(&mut effective, &Value::Null, Some(t));
        if let Some(obj) = effective.as_object_mut() {
            crate::dispatch_eval::usage::overlay_pacing_caps(obj, t);
        }
        &effective
    } else {
        status
    };
    let mut base_providers = providers_with_effective_holds(status, providers, toggles);
    if exclude_bonsai {
        disable_provider_in_map(&mut base_providers, "bonsai");
    }
    let req = route_request(policy, risk_level);
    let tier = crate::dispatch_eval::select_tier(
        req.task_kind,
        crate::dispatch_eval::resolve_risk(&req).0,
        req.effective_scope(),
    );
    let burn_candidates: Vec<ProviderKind> = [
        ProviderKind::Claude,
        ProviderKind::Codex,
        ProviderKind::Antigravity,
        ProviderKind::Bonsai,
    ]
    .into_iter()
    .filter(|&kind| !(exclude_bonsai && kind == ProviderKind::Bonsai))
    .filter(|&kind| {
        if let Some(state) = toggles
            && let Some((model, _)) = crate::dispatch_eval::model_for(kind, tier)
            && state
                .burn_mode_models
                .keys()
                .any(|id| id.eq_ignore_ascii_case(model))
        {
            return state.is_model_burn_enabled(kind.as_str(), model);
        }
        provider_is_burn_or_catch_up_active(status, &base_providers, toggles, kind, now)
    })
    .collect();
    if !burn_candidates.is_empty() {
        let mut burn_only = base_providers.clone();
        for kind in [
            ProviderKind::Claude,
            ProviderKind::Codex,
            ProviderKind::Antigravity,
            ProviderKind::Bonsai,
        ] {
            if !burn_candidates.contains(&kind) {
                disable_provider_in_map(&mut burn_only, kind.as_str());
            }
        }
        match select_auto_provider_for_policy(status, &burn_only, risk_level, policy, now) {
            Ok(choice) => return Ok(choice),
            Err("forbidden_model") => return Err("forbidden_model"),
            Err(_) => {}
        }
    }
    select_auto_provider_for_policy(status, &base_providers, risk_level, policy, now)
}

pub(crate) struct TaskRoute {
    pub provider: String,
    pub model: String,
    pub effort: EffortLevel,
    pub alternatives: Vec<crate::dispatch_eval::FallbackRoute>,
}

impl TaskRoute {
    /// Probe only before launch. Never retry an ambiguous submission.
    pub(crate) fn first_available(
        mut self,
        attempted: &mut Vec<String>,
        mut ready: impl FnMut(&str, &str) -> bool,
    ) -> Result<Self, &'static str> {
        if ready(&self.provider, &self.model) {
            return Ok(self);
        }
        attempted.push(self.provider);
        for next in std::mem::take(&mut self.alternatives) {
            let name = next.provider.as_str();
            if ready(name, &next.model) {
                self.provider = name.into();
                self.model = next.model;
                self.effort = next.effort;
                return Ok(self);
            }
            attempted.push(name.into());
        }
        Err("delegate_provider_unavailable")
    }
}

/// Select a healthy provider within the resolved task tier. An explicit rule model
/// pins its provider and a failed admission never upgrades the tier.
pub(crate) fn select_task_route(
    snap: &Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    toggles: Option<&ToggleState>,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    select_task_route_from_providers(snap, rule, policy, toggles, false, is_orchestrator, now)
}

/// Workers follow the same step-down ladder as `POST /v1/dispatch/evaluate` when the
/// toggles are known. Orchestrators bypass pacing.
pub(crate) fn select_task_route_from_providers(
    snap: &Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    toggles: Option<&ToggleState>,
    allow_unpin_on_fallback: bool,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    let mut decision = evaluate_worker(
        snap,
        None,
        now,
        TierSelection {
            is_orchestrator,
            tier: Some(rule.tier.model_tier()),
            rule: Some(rule),
            policy,
        },
        allow_unpin_on_fallback,
    );
    if let Some(toggles) = toggles.filter(|_| !is_orchestrator) {
        let default_policy = AutoRoutePolicy::default();
        crate::slot_refill_publisher::live::step_down::apply(
            &mut decision,
            toggles,
            snap,
            rule,
            policy.unwrap_or(&default_policy),
            now,
        );
    }
    match (decision.allowed, decision.provider, decision.model) {
        (true, Some(provider), Some(model)) => Ok(TaskRoute {
            provider: provider.as_str().into(),
            model,
            effort: decision.effort.ok_or("missing_task_effort")?,
            alternatives: decision.eligible_fallbacks,
        }),
        _ => Err("no_eligible_provider_for_task_tier"),
    }
}

pub(crate) fn allows_text_delegate(rule: &AutoRoutingRule, policy: &AutoRoutePolicy) -> bool {
    (!policy.claude_ml_context_isolation || !policy.ml_isolation())
        && rule.pinned_provider().is_none()
        && rule.tier.model_tier() != crate::dispatch_eval::ModelTier::Flagship
        && policy.task.as_ref().is_some_and(|task| {
            (!policy.claude_ml_context_isolation || !task.has_ml_context())
                && task.task_kind != crate::dispatch_eval::TaskKind::BlindReview
        })
}

/// Preview and execution share admission, task data, ordering and explicit pins.
/// Loopback selection also needs the live executor and is handled by preferred_loopback.
pub(crate) fn evaluate_worker(
    snap: &Snapshot<'_>,
    memory: Option<crate::host::MemorySnapshot>,
    now: DateTime<Utc>,
    selection: TierSelection<'_>,
    allow_unpin: bool,
) -> crate::dispatch_eval::DispatchDecision {
    let policy = selection.policy;
    let orchestrator = selection.is_orchestrator;
    let req = route_request(policy, RiskLevel::Low);
    let pinned = selection.rule.and_then(AutoRoutingRule::pinned_provider);
    evaluate_for_tier(
        &req,
        snap.status,
        snap.providers,
        memory,
        now,
        selection,
        |kind| {
            SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&kind)
                && (allow_unpin || pinned.is_none_or(|wanted| wanted == kind))
                && policy.is_none_or(|p| p.allows_endpoint(kind.as_str()))
                && schedule_runner::admission::available(
                    snap.status,
                    snap.providers,
                    kind.as_str(),
                    orchestrator,
                )
        },
    )
}

pub(crate) fn configured_task_route_with_rule(
    config: Option<&WebHostConfig>,
    policy: &AutoRoutePolicy,
    prompt: &str,
    touched_paths: &[String],
    snap: &Snapshot<'_>,
    now: DateTime<Utc>,
) -> Result<Option<(TaskRoute, AutoRoutingRule)>, &'static str> {
    let orchestrator = config.is_some_and(|c| c.scheduled_turn && c.schedule_orchestrator);
    let store = config.and_then(|config| config.task_routing_toggles.as_ref());
    if store.is_none() && !orchestrator {
        return Ok(None);
    }
    if policy
        .matched_rules
        .iter()
        .any(|rule| rule == "auto_policy_unavailable")
    {
        return Err("auto_policy_unavailable");
    }
    let toggles = store
        .map(|store| store.load().map_err(|_| "auto_routing_unavailable"))
        .transpose()?;
    let default_rules;
    let rules = match &toggles {
        Some(state) => &state.auto_routing_rules,
        None => {
            default_rules = crate::auto_task_routing::default_rules();
            &default_rules
        }
    };
    let rule = if policy.task.is_some() {
        crate::auto_task_routing::resolve_task(rules, prompt, policy)
    } else {
        resolve_rule(rules, prompt, touched_paths, policy.is_high_risk)
    };
    select_task_route(
        snap,
        &rule,
        Some(policy),
        toggles.as_ref(),
        orchestrator,
        now,
    )
    .map(|route| Some((route, rule)))
}

#[test]
fn auto_select_probes_eligible_routes_in_rank_order_before_launch() {
    let route = TaskRoute {
        provider: "claude".into(),
        model: "first".into(),
        effort: EffortLevel::Medium,
        alternatives: [ProviderKind::Codex, ProviderKind::Antigravity]
            .into_iter()
            .map(|provider| crate::dispatch_eval::FallbackRoute {
                provider,
                model: provider.as_str().into(),
                effort: EffortLevel::High,
            })
            .collect(),
    };
    let mut failed = Vec::new();
    let selected = route
        .first_available(&mut failed, |name, _| name == "antigravity")
        .unwrap();
    assert_eq!(failed, ["claude", "codex"]);
    assert_eq!(selected.provider, "antigravity");
    assert_eq!(selected.effort, EffortLevel::High);
    assert!(selected.first_available(&mut failed, |_, _| false).is_err());
}
