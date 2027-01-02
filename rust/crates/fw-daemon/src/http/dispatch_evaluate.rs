use super::*;
use crate::{
    auto_policy::AutoDelegateMode,
    auto_router::AutoRoutePolicy,
    dispatch_eval::{DispatchDecision, ProviderKind, TaskKind, TierSelection},
};
use fw_core::family_adapter::ModelFamily;

mod t3;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evaluation {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    text_only: bool,
    #[serde(default)]
    stall_count: u32,
    /// Counts the worker against this project's pool. See `slot_refill.project_pools`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task_packet: Option<fw_contract::delegation_contract::TaskPacket>,
    #[serde(flatten)]
    task: DispatchEvalRequest,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Inline,
    Delegate,
    Hold,
    ApprovalRequired,
}

/// Flatten the legacy decision so existing clients keep their telemetry and fallback fields.
#[derive(Serialize)]
struct DispatchPlan {
    schema_version: u8,
    action: Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    oss_reuse_check: Option<Value>,
    worker_role: &'static str,
    model_family: Option<ModelFamily>,
    model_id: Option<String>,
    /// Configured model overrides, including resolved legacy IDs. These are
    /// preferences only. The provider burn plan still controls admissions.
    model_burn_modes: Value,
    burn_goals: std::collections::BTreeMap<String, crate::toggles::BurnTimeGoal>,
    burn_goal_status: std::collections::BTreeMap<String, crate::dispatch_eval::burn_goals::BurnGoalStatus>,
    isolation: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    loopback_endpoint: Option<&'static str>,
    review_panel: Vec<ModelFamily>,
    #[serde(skip_serializing_if = "Option::is_none")]
    placement: Option<crate::workload_balancer::BalanceDecision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_budget: Option<fw_core::elastic_pools::ProjectBudget>,
    reason_codes: Vec<String>,
    policy_revision: i64,
    #[serde(flatten)]
    decision: DispatchDecision,
}

fn family(provider: ProviderKind) -> ModelFamily {
    match provider {
        ProviderKind::Antigravity => ModelFamily::Gemini,
        ProviderKind::Claude => ModelFamily::Anthropic,
        ProviderKind::Codex => ModelFamily::OpenAi,
        ProviderKind::Qwen4 => ModelFamily::LocalQwen,
        ProviderKind::Bonsai => ModelFamily::LocalBonsai,
    }
}

impl DispatchPlan {
    fn new(
        mut decision: DispatchDecision,
        policy: &AutoRoutePolicy,
        task: &DispatchEvalRequest,
        text_only: bool,
    ) -> Self {
        let worker_role = match task.task_kind {
            TaskKind::Review | TaskKind::BlindReview => "reviewer",
            TaskKind::Verification => "verifier",
            TaskKind::Research => "researcher",
            TaskKind::Mechanical => "worker",
            TaskKind::Implementation | TaskKind::Fix => "implementer",
        };
        let mut reason_codes = vec![decision.reason.clone()];
        reason_codes.extend(policy.matched_rules.iter().cloned());
        let action = if !decision.allowed {
            Action::Hold
        } else if policy.needs_delegate_approval() {
            reason_codes.push("auto_delegate_requires_confirmation".into());
            Action::ApprovalRequired
        } else if policy.delegate_mode == AutoDelegateMode::Off {
            reason_codes.push("auto_delegate_disabled".into());
            Action::Inline
        } else {
            Action::Delegate
        };
        decision.allowed = matches!(action, Action::Delegate);
        let writes = task.task_kind.requires_worktree(text_only);
        let review_panel =
            if writes && decision.effort == Some(crate::dispatch_eval::EffortLevel::High) {
                decision
                    .eligible_fallbacks
                    .iter()
                    .filter(|route| Some(route.provider) != task.author_provider)
                    .map(|route| family(route.provider))
                    .collect()
            } else {
                Vec::new()
            };
        Self {
            schema_version: SCHEMA_VERSION,
            model_burn_modes: Value::Null,
            burn_goals: std::collections::BTreeMap::new(),
            burn_goal_status: std::collections::BTreeMap::new(),
            action,
            worker_role,
            oss_reuse_check: None,
            loopback_endpoint: None,
            model_family: decision.provider.map(family),
            model_id: decision.model.clone(),
            isolation: if writes { "worktree" } else { "none" },
            review_panel,
            placement: None,
            project_budget: None,
            reason_codes,
            policy_revision: policy.revision,
            decision,
        }
    }
}

pub(super) fn explicit_loopback(
    svc: &SessionService,
    snap: &Snapshot<'_>,
    provider: &str,
    requested: Option<&str>,
    scheduled: Option<crate::web_host_routes::HarnessPromptExecutor>,
) -> Result<(crate::web_host_routes::HarnessPromptExecutor, String), Response> {
    let (kind, unavailable) = match provider {
        "qwen4" => (Some(ProviderKind::Qwen4), "qwen4_unavailable"),
        "bonsai" => (Some(ProviderKind::Bonsai), "bonsai_unavailable"),
        _ => (None, "colab_unavailable"),
    };
    let requested = requested.filter(|id| !id.eq_ignore_ascii_case("auto"));
    let allowed = |model: &str| kind.is_none_or(|kind| {
        crate::dispatch_eval::catalog_allows(snap.providers, kind, model, None)
    });
    if scheduled.is_some() && requested.is_none() {
        return Err(error(400, "invalid_request"));
    }
    // Bind the checked endpoint so execution cannot select a different default.
    let (exec, model) = scheduled.as_ref().or(svc.loopback_executor.as_deref())
        .and_then(|exec| exec.delegate_endpoint(provider, requested, allowed))
        .ok_or_else(|| error(503, unavailable))?;
    Ok((exec, model))
}

/// A meter alone is insufficient. Both paths must be able to pin a healthy endpoint.
#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a separate routing input or optional store"
)]
pub(super) fn preferred_loopback(
    svc: &SessionService,
    snap: &Snapshot,
    policy: &AutoRoutePolicy,
    rule: &crate::auto_task_routing::AutoRoutingRule,
    ram: Option<f64>,
    now: DateTime<Utc>,
    orchestrator: bool,
    permitted: impl Fn(&str) -> bool,
) -> Option<(
    &'static str,
    crate::web_host_routes::HarnessPromptExecutor,
    String,
)> {
    if !crate::web_host_routes::allows_text_delegate(rule, policy)
        || crate::dispatch_eval::is_demo_object(snap.status)
        || crate::dispatch_eval::resolve_host_memory(snap.status, None)
            .is_some_and(|m| m.pressure == crate::host::MemoryPressure::Critical)
    {
        return None;
    }
    let pin = rule.pinned_provider(snap.providers);
    let executor = svc.loopback_executor.as_ref()?;
    let offload = rule.offload_target().and_then(|id| executor.text_offload_target(id));
    executor
        .preferred_text_delegate(policy, |name, model| {
            if let Some(target) = offload
                && (orchestrator || policy.is_high_risk
                    || !(target.eq_ignore_ascii_case(name) || target.eq_ignore_ascii_case(model))
                    || crate::model_catalog_routes::is_denied_model(model)
                    || !policy.is_candidate_capable(name, model))
            {
                return false;
            }
            if rule.is_pinned()
                && (pin.is_none_or(|p| p.as_str() != name) || !rule.model.eq_ignore_ascii_case(model))
            {
                return false;
            }
            if matches!(name, "qwen4" | "bonsai") {
                let local = if name == "bonsai" { ProviderKind::Bonsai } else { ProviderKind::Qwen4 };
                let ceiling = f64::from(fw_core::policy_eval::compute::LOCAL_RAM_CEILING_PCT);
                if crate::dispatch_eval::provider_is_disabled(snap.providers, local)
                    || !crate::dispatch_eval::catalog_allows(snap.providers, local, model, None)
                    || ram.is_none_or(|pct| pct >= ceiling)
                    || ((snap.status["meters"][name].is_object() || snap.status[name].is_object())
                        && crate::dispatch_eval::check_local_online(
                            local,
                            snap.status,
                            snap.providers,
                            now,
                        )
                        .is_err())
                {
                    return false;
                }
            }
            permitted(name)
                && crate::managed::allows(policy.managed.as_ref(), name)
                && crate::web_host_routes::schedule_runner::admission::available(
                    snap.status,
                    snap.providers,
                    name,
                    orchestrator,
                )
        })
}

impl DispatchPlan {
    fn hold(&mut self, reason: &str) {
        self.action = Action::Hold;
        self.decision.allowed = false;
        self.decision.reason = reason.into();
        self.reason_codes.insert(0, reason.into());
    }

    fn hold_for(&mut self, denial: &Response) {
        let value: Value = serde_json::from_slice(&denial.body).unwrap_or_default();
        self.hold(value["error"]["code"].as_str().unwrap_or("admission_unavailable"));
    }
}

pub(super) fn respond_dispatch_evaluate(
    head: &Head<'_>,
    snap: &Snapshot,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
    store: Option<&AutoPolicyStore>,
    services: &crate::slot_refill_publisher::live::pools::Services<'_>,
) -> Response {
    let &crate::slot_refill_publisher::live::pools::Services {
        toggles, sessions, live, balancer, telemetry, ..
    } = services;
    if head.method != "POST" {
        return error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::DispatchEvaluate)),
        );
    }
    let reserve = |provider: &str| {
        let svc = sessions.ok_or_else(|| error(503, "sessions_unavailable"))?;
        delegate_guards::reserve(toggles, svc, live, telemetry, snap.status, provider, false, now)
    };
    let evaluate = |input: Evaluation| -> Result<DispatchPlan, Response> {
        let mut task = input.task;
        task.inspect_prompt(&input.prompt);
        if !task.valid_paths() || input.prompt.contains('\0') {
            return Err(error(400, "invalid_request"));
        }
        if let Some(packet) = &input.task_packet {
            fw_contract::delegation_contract::validate_task_packet(packet)
                .map_err(|e| error(400, e.code()))?;
            task.inspect_packet(packet);
            if !task.valid_paths() {
                return Err(error(400, "invalid_request"));
            }
        }
        if input.text_only && !crate::runner::targets::text_task_allowed(
            Some(task.task_kind), input.task_packet.as_ref(),
        ) {
            return Err(error(400, "invalid_text_only"));
        }
        if input.project_id.as_deref().is_some_and(|id| {
            id.trim().is_empty() || id.len() > fw_core::elastic_pools::MAX_PROJECT_ID_BYTES
                || id.chars().any(char::is_control)
        }) {
            return Err(error(400, "invalid_project_id"));
        }
        let admitted = match store.map(AutoPolicyStore::load).transpose() {
            Ok(policy) => policy.unwrap_or_default(),
            Err(_) => return Err(error(503, "auto_policy_unavailable")),
        };
        let risk_text = task.risk_text(&input.prompt, input.task_packet.as_ref());
        let classified = admitted.classify_for_dispatch(store, &input.prompt, &risk_text, task.paths());
        let classification = classified.response.clone();
        let mut policy = AutoRoutePolicy::from_classification(&admitted, classified, None);
        if let Some(store) = store {
            match store
                .frozen_security_flags()
                .requires_confirmation(&risk_text, task.paths())
            {
                Ok(confirm) => policy.requires_action_confirmation |= confirm,
                Err((status, code)) => return Err(error(status, code)),
            }
        }
        let Ok(managed) = fw_core::managed_policy::read_system_managed_policy() else {
            return Err(error(503, crate::managed::UNAVAILABLE));
        };
        policy.managed = managed;
        if admitted.auto_adjust_capabilities
            && let Some(store) = store
        {
            policy.feedback =
                crate::model_registry::Feedback::load(store.state_dir(), task.task_kind, now);
        }
        let ml = task.has_ml_context();
        policy.apply_delegate_constraints(ml, &task);
        policy.task = Some(task.clone());
        let mut status = Arc::clone(snap.status);
        let settings = toggles.map(ToggleStore::load).transpose()
            .map_err(|_| error(503, "auto_routing_unavailable"))?.unwrap_or_default();
        if toggles.is_some() {
            // Copies the document only here, where saved pacing modes are written into it.
            crate::dispatch_eval::usage::overlay_saved_pacing(Arc::make_mut(&mut status), &Value::Null, &settings);
        }
        let snap = &Snapshot { status: &status, providers: snap.providers };
        let reuse = crate::oss_reuse::directive(&settings, task.task_kind.requires_worktree(input.text_only));
        policy.claude_ml_context_isolation = settings.safety_guardrails.claude_ml_context_isolation;
        let guard = delegate_guards::host_guard(&settings, live, telemetry);
        let rules = &settings.auto_routing_rules;
        let prefer = settings.prefer_local_colab_mesh_delegates;
        let rule = crate::auto_task_routing::resolve_task(rules, &input.prompt, &policy);
        let mut decision = crate::web_host_routes::evaluate_worker(
            snap,
            host_memory,
            now,
            TierSelection {
                tier: Some(rule.tier.model_tier()),
                rule: Some(&rule),
                policy: Some(&policy),
                is_orchestrator: false,
            },
            false,
        );
        crate::slot_refill_publisher::live::step_down::apply(
            &mut decision, &settings, snap, &rule, &policy, now,
        );
        let admission = store
            .ok_or_else(|| error(503, "auto_policy_unavailable"))
            .and_then(|_| sessions.ok_or_else(|| error(503, "sessions_unavailable")))
            .and_then(|svc| {
                // A guarded computer starts nothing, so its own RAM limit does not stop a peer.
                delegate_guards::admit_placement(
                    &admitted, &classification, svc, live, now, false, guard.is_some(),
                )
                    .map(|(_, ram)| (svc, ram))
            });
        let mut endpoint = None;
        if prefer
            && input.text_only
            && let Ok((svc, ram)) = admission.as_ref()
            && let Some((name, _, model)) =
                preferred_loopback(svc, snap, &policy, &rule, Some(*ram), now, false, |_| true)
        {
            decision.fallback = None;
            decision.eligible_fallbacks.clear();
            endpoint = Some(name);
            // The cloud candidate comparison doesn't describe a loopback selection.
            decision.shadow = None;
            decision.provider = Some(if name == "bonsai" { ProviderKind::Bonsai } else { ProviderKind::Qwen4 });
            decision.model = Some(model.clone());
            decision.allowed = true;
            decision.effort = None;
            decision.reason = format!("selected_{name}");
            if let Some(row) = decision
                .considered_providers
                .iter_mut()
                .find(|r| Some(r.provider) == decision.provider)
            {
                row.eligible = true;
                row.reason = "eligible".into();
                row.model = Some(model);
                row.effort = None;
            }
        }
        let mut plan = DispatchPlan::new(decision, &policy, &task, input.text_only);
        plan.model_burn_modes = snap.status["model_burn_modes"].clone();
        let active_burn_goals = if toggles.is_some() {
            settings.burn_goals.clone()
        } else {
            crate::dispatch_eval::burn_goals::goals_from_status(snap.status)
        };
        plan.burn_goal_status = crate::dispatch_eval::burn_goals::evaluate_burn_goals(
            &active_burn_goals,
            snap.status,
            snap.providers,
            now,
        );
        plan.burn_goals = active_burn_goals;
        plan.oss_reuse_check = reuse;
        plan.loopback_endpoint = endpoint;
        if matches!(plan.action, Action::Delegate) && let Err(denial) = admission {
            plan.hold_for(&denial);
        }
        let replan = input.stall_count >= fw_core::policy_eval::compute::REPLAN_STALL_COUNT;
        if replan || (input.text_only && endpoint.is_none()) {
            if replan {
                plan.hold("replan_required");
                plan.loopback_endpoint = None;
            } else if matches!(plan.action, Action::Delegate) {
                plan.hold("invalid_text_only");
            }
            plan.decision.shadow = None;
            plan.decision.provider = None;
            plan.decision.model = None;
            plan.decision.effort = None;
            plan.model_family = None;
            plan.model_id = None;
            plan.decision.fallback = None;
            plan.decision.eligible_fallbacks.clear();
        }
        let project = input.project_id.as_deref().and_then(|id| services.check_dispatch(snap, id));
        if let Some(project) = &project {
            plan.project_budget = project.budget.clone();
            if matches!(plan.action, Action::Delegate) && let Some(reason) = project.hold {
                plan.hold(reason);
            }
        }
        let project_local = project.as_ref().is_none_or(|p| p.runs_locally());
        let local_allowed = project_local && guard.is_none();
        if head.path == "/v1/dispatch/evaluate" && matches!(plan.action, Action::Delegate)
            && endpoint.is_none() && plan.isolation == "none"
            && !input.task_packet.as_ref().is_some_and(|p| p.requires_worktree())
            && admitted.auto_delegate_mode == AutoDelegateMode::FullFleet
            && let Some(b) = balancer.filter(|b| b.linked())
            && let (Some(provider), Some(model)) = (plan.decision.provider, plan.model_id.as_deref())
        {
            use crate::workload_balancer::{DemandInput, PlacementDemand, PlacementScope, linked};
            let provider = peers::provider_key(provider.as_str());
            let requirements = delegate_requirements(&[], provider)?;
            let scope = if local_allowed { PlacementScope::Fleet } else { PlacementScope::Peers };
            let demand = PlacementDemand::classify(DemandInput {
                read_only: plan.isolation == "none",
                uses_worktree: plan.isolation != "none",
                task_kind: task.task_kind,
                category: &classification.suggested_category,
                prompt: &input.prompt,
                prompt_context: task.prompt_context.as_deref(),
                task_packet: input.task_packet.as_ref(),
            });
            let linked_live = live.map(crate::live_routes::LiveServices::without_fleet_peers);
            plan.placement = Some(b.filtered_snapshot(linked_live.as_ref(), sessions, telemetry, (scope, demand),
                &requirements, |name, report| linked::permitted(&admitted, &classification.suggested_category, name)
                    && project.as_ref().is_none_or(|p| p.allows_peer(name))
                    && report.supports(provider, model))?.decision);
        }
        // Without a peer placement the caller would start the worker on this computer.
        if !local_allowed && matches!(plan.action, Action::Delegate)
            && !matches!(plan.placement, Some(crate::workload_balancer::BalanceDecision::Selected { .. }))
        {
            plan.hold(guard.filter(|_| project_local).unwrap_or("project_host_unavailable"));
        }
        Ok(plan)
    };
    if head.path == "/v1/dispatch/t3" {
        let Some(store) = store else {
            return error(503, "auto_policy_unavailable");
        };
        return t3::respond(head.body, store.state_dir(), evaluate, reserve)
            .unwrap_or_else(|err| err);
    }
    match parse_json_body_with_limit(head.body, MAX_DISPATCH_EVAL_BODY_BYTES).and_then(evaluate) {
        Ok(mut plan) => {
            if matches!(plan.action, Action::Delegate) {
                let provider = plan.loopback_endpoint
                    .unwrap_or_else(|| plan.decision.provider.unwrap().as_str());
                if let Some(svc) = sessions && let Err(reason) = svc.check_delegate_transport(provider) {
                    plan.hold_for(&map_service_error(reason));
                } else if let Err(denial) = reserve(provider) {
                    plan.hold_for(&denial);
                }
            }
            let mut response = json!(plan);
            let plan_for_provider = plan.loopback_endpoint
                .or_else(|| plan.decision.provider.map(|kind| kind.as_str()))
                .filter(|_| matches!(plan.action, Action::Delegate))
                .and_then(|name| snap.status["burn_plan"].get(name));
            response["burn_plan"] = plan_for_provider.cloned().unwrap_or_else(||
                json!(fw_core::pacing::burn_plan::BurnPlan::hold("dispatch_unavailable")));

            if let Some(endpoint) = plan.loopback_endpoint {
                // Colab shares a Qwen family but has its own launch id and budget.
                response["provider"] = json!(endpoint);
                response["permission_mode"] = json!("read_only");
                response["text_only"] = json!(true);
            }
            json_response(200, &response)
        }
        Err(response) => response,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offload_text_delegate_obeys_target_and_provider_gates() {
        let root = crate::storage::tests::temp_root("dispatch-offload");
        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let mut svc = SessionService::new(store, std::sync::Arc::new(crate::runner::StubAgentRunner::new()));
        svc.loopback_executor = Some(crate::web_host_routes::tests::text_executor(true, true, true));
        let policy = AutoRoutePolicy {
            task: Some(DispatchEvalRequest::inferred("", &[])),
            ..Default::default()
        };
        let select = |target: &str, providers: &Value| {
            let row = serde_json::from_value(json!({
                "name":"Docs","id":"docs","enabled":true,"priority":10,
                "task_match":"docs","primary":"claude-opus-5-6","fallbacks":[],
                "offload":target
            })).unwrap();
            let rule = crate::auto_task_routing::resolve_rule(&[row], "docs", &[], false);
            preferred_loopback(
                &svc, &Snapshot { status: &json!({}).into(), providers }, &policy, &rule,
                Some(40.), Utc::now(), false, |_| true,
            ).map(|(name, _, _)| name)
        };
        let bonsai = crate::native_harness::DEFAULT_BONSAI_MODEL;
        assert_eq!(select(bonsai, &json!({})), Some("bonsai"));
        assert_eq!(select(bonsai, &json!({"bonsai":{"enabled":false}})), None);
        assert_eq!(select("bonsai", &json!({})), Some("bonsai"));
        assert_eq!(select("bonsai", &json!({"bonsai":{"enabled":false}})), None);
        for alias in ["local", "Colibri", "qwen4_local"] {
            assert_eq!(select(alias, &json!({})), Some("qwen4"));
            assert_eq!(select(alias, &json!({"qwen4":{"enabled":false}})), None);
        }
        for alias in ["qwen4_colab", "colab_t4"] {
            assert_eq!(select(alias, &json!({})), Some("colab"));
        }
    }

    #[test]
    fn dispatch_evaluate_http_enforces_stall_limit_and_ml_isolation() {
        use crate::storage::tests::temp_root;
        use chrono::TimeZone;
        let dir = temp_root("dispatch-ml");
        let store = ToggleStore::new(&dir);
        let now = Utc.with_ymd_and_hms(2026, 12, 6, 18, 0, 0).unwrap();
        let token = "0123456789abcdef0123456789abcdef";
        let bearer = BearerToken::new(token).unwrap();
        let snap = Snapshot {
            status: &json!({"meters":{"claude":{"ok":true,"stale":false,
                "as_of":"2026-12-06T17:58:00Z","five_hour":{"pct":5.0},"seven_day":{"pct":10.0}}}}).into(),
            providers: &json!({}),
        };
        let evaluate = |extra: &str| {
            let data = format!(r#"{{"task_kind":"fix","risk_level":"high",{extra}}}"#);
            let req = format!(
                "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{data}",
                data.len()
            );
            let resp = route_with_toggles(req.as_bytes(), &snap, Some(&store), Some(&bearer), now);
            assert_eq!(resp.status, 200);
            serde_json::from_slice::<Value>(&resp.body).unwrap()
        };
        let result = evaluate(r#""stall_count":0"#);
        let plan = serde_json::from_value::<fw_core::pacing::burn_plan::BurnPlan>(
            result["burn_plan"].clone(),
        ).unwrap();
        assert_eq!(json!(plan), result["burn_plan"]);
        assert_eq!(plan.new_admissions, 0);
        let patch = serde_json::from_value(json!({"burn_mode_models":{"claude-opus-5-5":true}})).unwrap();
        store.apply_patch(&patch, now.timestamp_millis()).unwrap();
        let report = evaluate(r#""stall_count":0"#);
        assert_eq!(report["model_burn_modes"]["claude-opus-5-6"], true);
        let codex_reason = || {
            evaluate(r#""stall_count":0"#)["considered_providers"].as_array().unwrap()
                .iter().find(|p| p["provider"] == "codex").unwrap()["reason"].clone()
        };
        assert_ne!(codex_reason(), "provider_pacing_hold");
        let patch = serde_json::from_value(json!({"provider_pacing":{"openai":{"mode":"hold"}}})).unwrap();
        store.apply_patch(&patch, now.timestamp_millis()).unwrap();
        assert_eq!(codex_reason(), "provider_pacing_hold");
        let stalled = evaluate(r#""stall_count":2"#);
        assert_eq!(stalled["reason"], "replan_required");
        assert_eq!(stalled["allowed"], false);
        assert_ne!(evaluate(r#""stall_count":1"#)["reason"], "replan_required");
        let evaluate = |extra: &str| {
            evaluate(extra)["considered_providers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|p| p["provider"] == "claude")
                .unwrap()["reason"]
                .clone()
        };
        for extra in [
            r#""touches_ml":true"#,
            r#""prompt_context":"LLM""#,
            r#""prompt":"fix RAG","touches_ml":false,"prompt_context":"unrelated""#,
        ] {
            assert_eq!(evaluate(extra), "eligible");
        }
        store
            .apply_patch(
                &serde_json::from_value(json!({
                    "safety_guardrails":{"claude_ml_context_isolation":false}
                }))
                .unwrap(),
                now.timestamp_millis(),
            )
            .unwrap();
        // Current Claude models are also eligible without the ML allowlist.
        assert_eq!(evaluate(r#""touches_ml":true"#), "eligible");
    }

    #[test]
    fn dispatch_evaluate_fleet_placement_uses_shared_demand_classifier() {
        use crate::auto_policy::{AutoPolicy, AutoPolicyUpdate, PeerRole};
        let dir = crate::storage::tests::temp_root("dispatch-fleet-demand");
        let toggles = ToggleStore::new(&dir);
        let auto_store = AutoPolicyStore::new(&dir);
        let base = AutoPolicy::default();
        auto_store
            .replace(
                AutoPolicyUpdate {
                    schema_version: Some(base.schema_version),
                    high_risk_rules: base.high_risk_rules,
                    categories: base.categories,
                    resource_guards: base.resource_guards,
                    eval_on_add_provider: base.eval_on_add_provider,
                    auto_adjust_capabilities: false,
                    auto_delegate_mode: AutoDelegateMode::FullFleet,
                    peer_roles: std::collections::BTreeMap::from([(
                        "linked.example.org".into(),
                        PeerRole::FullWorker,
                    )]),
                    auto_route_to_backlog: base.auto_route_to_backlog,
                    updated_at_ms: None,
                },
                1,
            )
            .unwrap();

        // `simulated_link` reports `active_heavy_jobs: 1` on `linked.example.org` with `provider:codex`
        // (`gpt-6.3-astra`). Capping `max_heavy_jobs: 1` saturates heavy slots (`1/1`) while leaving
        // local without `provider:codex` so fleet placement evaluates the linked peer directly.
        let balancer = crate::workload_balancer::WorkloadBalancer::new(dir.clone());
        balancer.simulated_link();
        balancer
            .patch_policy(crate::workload_balancer::BalancePolicyPatch {
                max_heavy_jobs: Some(1),
                ..Default::default()
            })
            .unwrap();
        let svc = SessionService::new(
            crate::threads::ThreadStore::open(&dir).unwrap(),
            std::sync::Arc::new(crate::runner::StubAgentRunner::new()),
        );
        let live = delegate_guards::healthy();
        let telemetry =
            crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(20.0, 20.0);
        let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
        let status = crate::dispatch_eval::usage::catch_up_burn_tests::raw_snapshot(now, 20.0);
        let providers = json!({
            "claude": { "enabled": false },
            "antigravity": { "enabled": false }
        });
        let snap = Snapshot { status: &status.into(), providers: &providers };
        let services = crate::slot_refill_publisher::live::pools::Services {
            toggles: Some(&toggles),
            sessions: Some(&svc),
            live: Some(&live),
            balancer: Some(&balancer),
            telemetry: Some(&telemetry),
            web: None,
        };

        let eval_placement = |kind: &str, prompt: &str| {
            let body = json!({
                "task_kind": kind,
                "risk_level": "low",
                "prompt": prompt
            })
            .to_string();
            let raw = format!(
                "POST /v1/dispatch/evaluate HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let resp = respond_dispatch_evaluate(&head, &snap, now, None, Some(&auto_store), &services);
            assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
            serde_json::from_slice::<Value>(&resp.body).unwrap()["placement"].clone()
        };

        let pure_ro = eval_placement("verification", "Verify OpenAPI schema descriptions");
        assert_eq!(pure_ro["status"], "selected", "{pure_ro}");
        assert_eq!(pure_ro["node_id"], "linked.example.org", "{pure_ro}");

        for (kind, prompt) in [
            ("verification", "Run cargo test across the daemon crate"),
            ("verification", "Run cargo clippy across the daemon crate"),
            ("mechanical", "Verify OpenAPI schema descriptions"),
        ] {
            let saturated = eval_placement(kind, prompt);
            assert_eq!(saturated["status"], "saturated", "{kind} / {prompt}: {saturated}");
        }
    }
}
