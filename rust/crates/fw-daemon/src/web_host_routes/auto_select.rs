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

/// Quota-aware `auto` provider selection skipping capped, held, disabled, and stale
/// providers. Fails closed when no provider is eligible (never performs blind fallback).
pub fn select_auto_provider(
    status: &Value,
    providers: &Value,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    select_auto_provider_with_risk(status, providers, RiskLevel::Medium, now)
}

/// Quota-aware `auto` provider selection parameterized by [`RiskLevel`] so high-risk
/// prompts escalate directly to Flagship cloud models.
pub fn select_auto_provider_with_risk(
    status: &Value,
    providers: &Value,
    risk_level: RiskLevel,
    now: DateTime<Utc>,
) -> Result<(String, Option<String>), &'static str> {
    select_auto_provider_for_policy(status, providers, risk_level, None, now)
}

/// Quota-aware `auto` provider selection that also restricts eligible cloud providers
/// to those permitted by an [`AutoRoutePolicy`] (e.g., single-provider categories).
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
    let eval_req = DispatchEvalRequest {
        task_kind: TaskKind::Implementation,
        risk_level,
        scope_size: Some(ScopeSize::Medium),
        author_provider: None,
        touched_paths: None,
    };
    let decision = evaluate_for_tier(
        &eval_req,
        status,
        &overlay,
        None,
        now,
        TierSelection {
            is_orchestrator: false,
            tier: None,
            policy,
        },
        |_| true,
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
    let mut base_providers = providers_with_effective_holds(status, providers, toggles);
    if exclude_bonsai {
        disable_provider_in_map(&mut base_providers, "bonsai");
    }
    let tier = crate::dispatch_eval::select_tier(TaskKind::Implementation, risk_level, ScopeSize::Medium);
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
            && state.burn_mode_models.keys().any(|id| id.eq_ignore_ascii_case(model))
        {
            return state.is_model_burn_enabled(kind.as_str(), model);
        }
        provider_is_burn_mode(status, &base_providers, toggles, kind)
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
}

/// Select a healthy provider within the resolved task tier. An explicit rule model
/// pins its provider and a failed admission never upgrades the tier.
pub(crate) fn select_task_route(
    snap: &Snapshot<'_>,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    select_task_route_from_providers(snap.status, snap.providers, rule, policy, false, is_orchestrator, now)
}

pub(crate) fn select_task_route_from_providers(
    status: &Value,
    providers: &Value,
    rule: &AutoRoutingRule,
    policy: Option<&AutoRoutePolicy>,
    allow_unpin_on_fallback: bool,
    is_orchestrator: bool,
    now: DateTime<Utc>,
) -> Result<TaskRoute, &'static str> {
    let req = DispatchEvalRequest {
        task_kind: TaskKind::Implementation,
        risk_level: match rule.tier {
            TaskTier::Light => RiskLevel::Low,
            TaskTier::Standard => RiskLevel::Medium,
            TaskTier::Complex => RiskLevel::High,
        },
        scope_size: None,
        author_provider: None,
        touched_paths: None,
    };
    let pinned = if allow_unpin_on_fallback {
        None
    } else {
        rule.pinned_provider()
    };
    let decision = evaluate_for_tier(
        &req,
        status,
        providers,
        None,
        now,
        TierSelection {
            is_orchestrator,
            tier: Some(rule.tier.model_tier()),
            policy,
        },
        |provider| {
            matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
                && schedule_runner::admission::available(status, providers, provider.as_str(), is_orchestrator)
                && pinned.is_none_or(|wanted| wanted == provider)
                && policy.is_none_or(|p| {
                    provider_aliases(provider)
                        .iter()
                        .any(|alias| p.allows_endpoint(alias))
                })
        },
    );
    match (decision.allowed, decision.provider, decision.model) {
        (true, Some(provider), Some(model)) => Ok(TaskRoute {
            provider: provider.as_str().into(),
            model,
            effort: rule.effort,
        }),
        _ => Err("no_eligible_provider_for_task_tier"),
    }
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
    if store.is_none() && !orchestrator { return Ok(None); }
    if policy.matched_rules.iter().any(|rule| rule == "auto_policy_unavailable") {
        return Err("auto_policy_unavailable");
    }
    let rules = match store {
        Some(store) => store.load().map_err(|_| "auto_routing_unavailable")?.auto_routing_rules,
        None => crate::auto_task_routing::default_rules(),
    };
    let rule = resolve_rule(&rules, prompt, touched_paths, policy.is_high_risk);
    select_task_route(snap, &rule, Some(policy), orchestrator, now).map(|route| Some((route, rule)))
}
