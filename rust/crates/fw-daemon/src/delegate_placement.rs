use delegate_guards::delegate_requirements;

fn prompt_implies_heavy_build_or_test(category: &str, prompt: &str) -> bool {
    crate::oss_reuse::is_build(category, prompt)
        || prompt.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-').any(|w| {
            matches!(w.to_ascii_lowercase().as_str(), "build" | "compile" | "test" | "tests" | "testing" | "pytest" | "jest" | "vitest")
        })
}

fn place_delegate(
    body: &[u8],
    svc: &SessionService,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    balance: BalanceContext<'_>,
    now: DateTime<Utc>,
) -> Result<DelegatePlacement, Response> {
    use crate::execution_journal::{Admission, Ticket};
    let mut input: CreateDelegateBody = parse_json_body(body)?;
    delegate_schema::validate(&input)?;
    let mut ticket = None;
    let is_keyed = input.client_request_id.is_some();
    // Legacy mesh callers may omit both ids. Scope an implicit peer claim to the
    // original request, before adding project grounding or choosing a node.
    let implicit = !is_keyed && input.id.is_none()
        && (input.target_node.as_deref() == Some("auto")
            || (input.provider == "auto" && balance.balancer.is_some()));
    if is_keyed || input.id.is_some() || implicit {
        let key_owned = match input.client_request_id.clone().or_else(|| input.id.clone()) {
            Some(k) => k,
            None => crate::execution_journal::digest(&input)
                .map_err(|_| error(503, "execution_journal_unavailable"))?,
        };
        let key = key_owned.as_str();
        let root = match input.id.clone() {
            Some(id) => id,
            None => crate::threads::generate_id("del").map_err(|e| map_service_error(e.into()))?,
        };
        crate::threads::validate_id(&root).map_err(|_| error(400, "invalid_delegate_id"))?;
        crate::threads::validate_id(&input.parent_thread_id).map_err(|_| error(400, "invalid_parent_thread_id"))?;
        let dir = svc.thread_store().lock().map_err(|_| error(503, "store_unavailable"))?
            .state_dir().to_owned();
        let mut scope = format!("delegate/{}", input.parent_thread_id);
        if implicit {
            scope.push_str("/implicit");
        } else if !is_keyed {
            scope.push_str("/id");
        }
        let unavailable = |_| error(503, "execution_journal_unavailable");
        match Ticket::begin_submitted(&dir, &scope, key, &input, &root, None).map_err(unavailable)? {
            Admission::Conflict => {
                let code = if is_keyed { "client_request_id_conflict" } else { "delegate_id_already_exists" };
                return Err(error(409, code));
            }
            Admission::Busy => return Err(error(503, "execution_journal_full")),
            Admission::Replay(receipt) => {
                input.routing = receipt.routing.clone();
                if let Some((name, port)) = &receipt.peer {
                    if balance.authenticated
                        && receipt.phase == crate::execution_journal::Phase::Confirmed
                        && let Some(status) = receipt.status.filter(|status| !(200..300).contains(status))
                    {
                        return Ok(DelegatePlacement::Local(crate::tailnet_dispatch::rejection(
                            status, name, &receipt.root,
                        )));
                    }
                    if balance.authenticated && let Some(balancer) = balance.balancer
                        && let Ok(peers) = balancer.snapshot(balance.live, Some(svc), balance.telemetry,
                            crate::workload_balancer::PlacementScope::Peers, &[])
                        && let Some(endpoint) = peers.endpoints.get(name).filter(|e| e.config.port == *port) {
                        return Ok(DelegatePlacement::Remote {
                            endpoint: endpoint.clone(), id: receipt.root.clone(), input: Box::new(input),
                            pending: Box::new(PendingPeer::new(None, Some(Ticket::lookup(&dir, &receipt)))),
                        });
                    }
                    return Ok(DelegatePlacement::Local(json_response(202, &json!({
                        "schema_version":SCHEMA_VERSION,"run_id":receipt.root,"phase":receipt.phase,
                        "target_node":name,"replayed":true,"routing":receipt.routing
                    }))));
                }
                let response = match svc.get_delegate(&receipt.root) {
                    Ok(run) if run.parent_thread_id == input.parent_thread_id =>
                        json_response(200, &json!({"schema_version": SCHEMA_VERSION, "delegate": crate::host_label::here(run), "replayed": true, "routing": receipt.routing})),
                    Ok(_) => return Err(error(409, "delegate_id_already_exists")),
                    Err(ServiceError::NotFound(_)) => json_response(202, &json!({
                        "schema_version":SCHEMA_VERSION,"run_id":receipt.root,"phase":receipt.phase,"replayed":true,
                        "routing":receipt.routing
                    })),
                    Err(e) => return Err(map_service_error(e)),
                };
                return Ok(DelegatePlacement::Local(response));
            }
            Admission::New(t) => {
                match svc.get_delegate(&root) {
                    Err(ServiceError::NotFound(_)) => {}
                    result => {
                        t.release().map_err(unavailable)?;
                        return Err(result.err().map(map_service_error).unwrap_or_else(|| error(409,"delegate_id_already_exists")));
                    }
                }
                input.id = Some(root.clone());
                ticket = Some((t, root));
            }
        }
    }
    let original = (input.target_node.as_deref() == Some("auto")).then(|| Box::new(input.clone()));
    let mut local_route = None;
    let mut result = place_admitted_delegate(input, svc, snap, toggles, auto_policy, balance, now, &mut local_route);
    if let Some((t, root)) = ticket {
        let write = match &mut result {
            Ok(DelegatePlacement::Local(_)) if !is_keyed => t.release(),
            Ok(DelegatePlacement::Local(response)) => t.confirm_routed(response.status, local_route),
            Ok(DelegatePlacement::Remote { pending, .. }) => {
                pending.claim = Some(t);
                if pending.allow_local {
                    pending.local = original;
                }
                Ok(())
            }
            Err(_) if matches!(svc.get_delegate(&root), Err(ServiceError::NotFound(_))) => t.release(),
            Err(_) => t.unknown(),
        };
        write.map_err(|_| error(503, "execution_journal_unavailable"))?;
    }
    result
}

#[allow(
    clippy::too_many_arguments,
    reason = "each argument is a separate optional store or request field"
)]
fn place_admitted_delegate(
    mut input: CreateDelegateBody,
    svc: &SessionService,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    balance: BalanceContext<'_>,
    now: DateTime<Utc>,
    local_route: &mut Option<fw_contract::work::DelegateRouting>,
) -> Result<DelegatePlacement, Response> {
    if let Ok(provider) = crate::runner::AgentProvider::parse(&input.provider) {
        input.provider = provider.as_str().into();
    }
    let mut task = DispatchEvalRequest {
        task_kind: input.task_kind.unwrap_or(crate::dispatch_eval::TaskKind::Implementation),
        risk_level: input.risk_level.unwrap_or(crate::dispatch_eval::RiskLevel::Medium),
        scope_size: input.scope_size,
        author_provider: input.author_provider,
        reviewer_family: input.reviewer_family,
        touched_paths: input.touched_paths.clone(),
        touches_ml: input.touches_ml,
        prompt_context: input.prompt_context.clone(),
    };
    if !task.valid_paths() {
        return Err(error(400, "invalid_touched_paths"));
    }
    if task.task_kind == crate::dispatch_eval::TaskKind::BlindReview && input.provider != "auto" {
        let author = task.author_provider.ok_or_else(|| error(400, "missing_author_provider"))?;
        let provider = input.provider.trim().to_ascii_lowercase();
        if crate::web_host_routes::provider_name_aliases(author.as_str()).contains(&provider.as_str())
        {
            return Err(error(409, "blind_review_same_provider"));
        }
    }
    if task.task_kind == crate::dispatch_eval::TaskKind::BlindReview {
        let author = task.author_provider.ok_or_else(|| error(400, "missing_author_provider"))?;
        let family = input.reviewer_family.ok_or_else(|| error(400, "missing_reviewer_family"))?;
        if author == family {
            return Err(error(409, "blind_review_same_provider"));
        }
        if !family.has_weekly_quota() || (input.provider != "auto"
            && peers::provider_key(family.as_str()) != input.provider) {
            return Err(error(409, "reviewer_family_mismatch"));
        }
    }
    use crate::runner::{PermissionMode, targets::{built_in_text, ml_target, text_task_allowed}};
    let custom = svc.custom_text_target(&input.provider).map_err(map_service_error)?;
    let explicit_text = built_in_text(&input.provider).is_some() || custom.is_some();
    // Check the original request before lineage/parent ceilings can mask an unsafe mode.
    let packet_allowed = matches!(input.permission_mode, None | Some(PermissionMode::ReadOnly))
        && text_task_allowed(input.task_kind, input.task_packet.as_ref())
        && (explicit_text || input.provider == "auto")
        && input.worktree.is_none() && input.repo_path.is_none() && input.base_branch.is_none()
        && matches!(input.isolation.as_deref(), None | Some("none"))
        && input.required_capabilities.is_empty()
        && input.capability_grant.is_none_or(|g| g == fw_contract::delegation_contract::CapabilityGrant::NONE);
    if (explicit_text || input.text_only == Some(true)) && (!packet_allowed || input.text_only == Some(false)) {
        return Err(error(400, "invalid_text_only"));
    }
    if explicit_text && task.task_kind == crate::dispatch_eval::TaskKind::BlindReview {
        return Err(error(409, "blind_review_requires_cloud"));
    }
    let batch = crate::wake_inbox::DelegateBatch::from_fields(
        input.batch_group_id.take(),
        input.batch_size.take(),
    )
    .map_err(|code| error(400, code))?;
    let lineage = delegate_lineage::resolve(svc, &input, balance.caller_run_id)?;
    // The validated packet, not the caller's transport fields, decides isolation
    // and whether the worker may write.
    if let Some(packet) = &input.task_packet {
        task.inspect_packet(packet);
        if !task.valid_paths() {
            return Err(error(400, "invalid_touched_paths"));
        }
    }
    // Check caller intent before the lineage ceiling can turn a write request into read-only.
    let handoff = input.remote_project_id.is_some();
    let implicit_link = input.provider == "auto" && input.target_node.is_none();
    let requested_link = input.output_schema.is_none() && (handoff || implicit_link || input.target_node.as_deref() == Some("auto"))
        && peers::portable_request(&input);
    lineage.enforce_on(&mut input)?;
    let mut lineage = lineage.into_lineage();
    lineage.prompt_fingerprint = delegate_schema::fingerprint(balance.prompt_fingerprint, &input);
    if input.worktree.is_none()
        && input.task_kind.is_some_and(|kind| kind.requires_worktree(input.text_only.unwrap_or(false)))
    {
        match input.isolation.as_deref() {
            Some("none") => return Err(error(400, "worktree_required")),
            None => input.isolation = Some("worktree".into()),
            _ => {}
        }
    }
    let isolation = match crate::runner::validate_isolation(
        input.isolation.as_deref(),
        input.base_branch.as_deref(),
        input.repo_path.as_deref(),
        input.worktree.is_some(),
    ) {
        Ok(isolation) => isolation,
        Err(_) => return Err(error(400, "invalid_isolation")),
    };
    use crate::workload_balancer::{BalanceDecision, PlacementScope, valid_capabilities};
    match input.target_node.as_deref() {
        None if input.required_capabilities.is_empty() => {}
        Some(node) if valid_capabilities(&input.required_capabilities)
            && (matches!(node, "auto" | "local") || (handoff && crate::workload_balancer::linked::valid_host(node))) => {
            if !balance.authenticated {
                return Err(error(401, "unauthorized"));
            }
            if balance.balancer.is_none() {
                return Err(error(503, "balance_unavailable"));
            }
        }
        _ => return Err(error(400, "invalid_delegate_placement")),
    }
    if input.prompt.trim().is_empty() || input.prompt.contains('\0') {
        return Err(error(400, "invalid_prompt"));
    }
    // Do not append project files or scoped memories to a text-only packet.
    let packet_prompt = input.prompt.clone();
    let implicit_portable = !implicit_link || (requested_link && peer_export::filter(&mut input.clone()).is_ok());
    let mut local_rules = balance.prepared_project.is_some();
    let include_history = balance.prepared_project.is_none() && !explicit_text && input.text_only != Some(true);
    if include_history {
        local_rules = svc.packet_with_history(
            &input.parent_thread_id, isolation.as_ref(), input.worktree.as_deref(),
            &mut input.prompt, None, balance.recorded.history, crate::context_packet::Audience::Delegate.bytes(),
        ).map_err(map_service_error)?;
    }
    if input.prompt.len() > crate::runner::MAX_PROMPT_BYTES {
        return Err(error(400, "invalid_prompt"));
    }
    task.inspect_recorded_prompt(&input.prompt, if include_history { balance.recorded.history } else { &[] });
    let ml = task.has_ml_context();
    let toggle_state = delegate_guards::placement_settings(
        toggles, svc, ml || input.provider == "auto",
    )?;
    let pacing_status = std::sync::Arc::new(crate::dispatch_eval::usage::routing_status(snap.status, &toggle_state));
    let snap = &Snapshot { status: &pacing_status, providers: snap.providers };
    let ml_isolation = toggle_state.safety_guardrails.claude_ml_context_isolation;
    if ml_isolation && task.excludes_claude_target(&input.provider, input.model.as_deref()) { return Err(error(409, "claude_ml_context_excluded")); }
    let mut build = input.task_kind.is_some_and(|kind| kind.requires_worktree(false));
    let mut pinned = None;
    let text_only = packet_allowed && isolation.is_none() && input.worktree.is_none()
        && matches!(input.permission_mode, None | Some(PermissionMode::ReadOnly));
    if (explicit_text || input.text_only == Some(true)) && !text_only {
        return Err(error(400, "invalid_text_only"));
    }
    let mut mode = input.permission_mode.unwrap_or(PermissionMode::Supervised);
    let mut peers_only = false;
    let guarded;
    let mut ram_pct = None;
    let mut live = balance.live;
    let mut link_policy = None;
    let mut local_limit = None;
    let mut link_kind = task.task_kind;
    let risk_level = task.risk_level;
    let mut demand_kind = task.task_kind;
    let mut inferred_heavy = false;
    let routing = if input.provider == "auto" || balance.inherited_auto {
        if input.provider == "auto" && !matches!(input.model.as_deref(), None | Some("auto")) {
            return Err(error(400, "auto_delegate_requires_auto_model"));
        }
        let policy = auto_policy.ok_or_else(|| error(503, "auto_policy_unavailable"))?;
        let flags = policy.frozen_security_flags();
        mode = mode.min(flags.max_runtime_mode());
        if flags.enforce_grants() {
            // Resolve the parent through its persisted grant before admitting its
            // identity to the breaker. The runner rechecks before dispatch.
            mode = svc
                .authorized_delegate_mode(&input.parent_thread_id, Some(mode), None)
                .map_err(map_service_error)?;
        }
        let risk_text = task.risk_text(&input.prompt, input.task_packet.as_ref());
        let context = crate::auto_policy::DelegatePolicyInput {
            task: &task, risk_text: &risk_text, review: balance.review,
        };
        let (mut route_policy, admitted, classification) = policy
            .authorize_auto_delegate(&input.parent_thread_id, &input.prompt, Some(context), || {
                let parent = svc
                    .get_thread(&input.parent_thread_id)
                    .map_err(|err| match err {
                        ServiceError::NotFound(_) => (404, "not_found"),
                        _ => (503, "auto_policy_unavailable"),
                    })?;
                if parent.archived { Err((409, "thread_archived")) } else { Ok(()) }
            })
            .map_err(|(status, code)| error(status, code))?;
        if input.task_kind.is_none() {
            build = crate::oss_reuse::is_build(&route_policy.category, &packet_prompt);
            inferred_heavy = prompt_implies_heavy_build_or_test(&route_policy.category, &packet_prompt);
            task.task_kind = DispatchEvalRequest::inferred(&route_policy.category, task.paths()).task_kind;
        }
        if admitted.auto_adjust_capabilities {
            route_policy.feedback = crate::model_registry::Feedback::load(policy.state_dir(), task.task_kind, now);
        }
        link_kind = task.task_kind;
        demand_kind = task.task_kind;
        route_policy.task = Some(task);
        route_policy.managed = fw_core::managed_policy::read_system_managed_policy()
            .map_err(|_| error(503, crate::managed::UNAVAILABLE))?;
        let (services, ram) = delegate_guards::admit_placement(&admitted, &classification, svc, live, now,
            mode == PermissionMode::ReadOnly,
            mode == PermissionMode::ReadOnly && balance.portable.is_some())?;
        peers_only = balance.refill_peer.is_some() || (balance.portable.is_some() && ram >= admitted.resource_guards.max_ram_pct);
        link_policy = Some((admitted, classification.suggested_category));
        guarded = services;
        ram_pct = Some(ram);
        live = Some(&guarded);
        local_limit = Some(route_policy.max_concurrent_local_requests);
        Some(route_policy)
    } else {
        if input.task_kind.is_none() {
            let cat = crate::auto_policy::AutoPolicy::default()
                .classify_prompt(&packet_prompt, task.paths())
                .suggested_category;
            inferred_heavy = prompt_implies_heavy_build_or_test(&cat, &packet_prompt);
            demand_kind = DispatchEvalRequest::inferred(&cat, task.paths()).task_kind;
        }
        None
    };
    let parent = svc.get_thread(&input.parent_thread_id).map_err(map_service_error)?;
    if balance.prepared_project.is_some_and(|project| project != parent.project_id.as_deref()) {
        return Err(error(409, "schedule_project_changed"));
    }
    let assigned = svc.thread_store().lock().map_err(|_| error(503, "threads_unavailable"))?
        .project_assignment(parent.project_id.as_deref()).map_err(|code| error(503, code))?
        .unwrap_or_default();
    let permitted = |name: &str| crate::threads::project_assignment::permits(&assigned, name);
    let mut restricted;
    let snap = if assigned.is_empty() {
        snap
    } else {
        restricted = snap.providers.clone();
        for name in ["claude", "codex", "gemini", "antigravity", "bonsai"] {
            if !permitted(name) {
                crate::web_host_routes::disable_provider_in_map(&mut restricted, name);
            }
        }
        &Snapshot { status: snap.status, providers: &restricted }
    };
    let can_link = requested_link && implicit_portable && !local_rules
        && (handoff || parent.project_id.is_none())
        && !link_kind.requires_worktree(false)
        && isolation.is_none() && input.worktree.is_none() && input.repo_path.is_none()
        && batch.is_none() && input.parent_run_id.is_none() && balance.caller_run_id.is_none()
        && input.text_only != Some(true) && input.base_branch.is_none();
    if handoff { delegate_schema::refuse_peer(&input)?; }
    if handoff && (!can_link || input.target_node.as_deref().is_none_or(|node| !crate::workload_balancer::linked::valid_host(node))
        || input.task_kind.is_none() || input.provider == "auto" || explicit_text
        || parent.archived || input.id.is_none()) {
        return Err(error(403, "peer_handoff_not_permitted"));
    }
    let sharing = balance.portable.map(|_| crate::toggles::FleetSharingConfig::from_store(toggles));
    let link_allowed = |name: &str| can_link && sharing.as_ref().is_none_or(|s|
        s.effective(&[name], crate::toggles::FleetCapability::Services)
            && balance.portable.is_some_and(|cap| s.effective(&[name], cap))) && link_policy.as_ref().is_none_or(|(p,c)|
        crate::workload_balancer::linked::permitted(p, c, name));
    // Portable requests require linked sessions with a result channel.
    let linked_live = live.map(crate::live_routes::LiveServices::without_fleet_peers);
    let peer_live = if balance.portable.is_some() { linked_live.as_ref() } else { live };
    let supports = |name: &str, report: &crate::workload_balancer::linked::Report| {
        balance.refill_peer.is_none_or(|target| target == name)
            && link_allowed(name) && (balance.portable.is_none() || report.results)
    };
    let mut attempted = Vec::new();
    let mut preferred_peer = None;
    let mut ranked_placement = None;
    let mut prefer = false;
    let mut loopback = built_in_text(&input.provider);
    let packet_heavy = input.task_packet.as_ref().is_some_and(|p| {
        !p.scope.write_paths.is_empty()
            || !matches!(p.task_kind, fw_contract::delegation_contract::TaskKind::Review | fw_contract::delegation_contract::TaskKind::Research)
    });
    let review_kind = matches!(
        demand_kind,
        crate::dispatch_eval::TaskKind::Review | crate::dispatch_eval::TaskKind::BlindReview
            | crate::dispatch_eval::TaskKind::Verification | crate::dispatch_eval::TaskKind::Research
    );
    let placement_demand = if mode == PermissionMode::ReadOnly && isolation.is_none()
        && input.worktree.is_none() && !build && !inferred_heavy && !packet_heavy && review_kind
    {
        crate::workload_balancer::PlacementDemand::ZeroHeavyReview
    } else {
        crate::workload_balancer::PlacementDemand::HeavyBuild
    };
    let (provider, model, effort) = if let Some(record) = &custom {
        let model = input.model.as_ref().filter(|m| m.as_str() != "auto")
            .or(record.default_model.as_ref()).ok_or_else(|| error(400, "missing_model"))?;
        crate::provider_ingest::validate_model_id(model).map_err(|_| error(400, "invalid_model"))?;
        (record.id.clone(), model.clone(), None)
    } else if let Some(provider) = loopback {
        local_limit = balance.schedule_loopback.as_ref().map(|_| crate::auto_router::MAX_CONCURRENT_LOCAL_REQUESTS);
        let (exec, model) =
            dispatch_evaluate::explicit_loopback(svc, snap, provider, input.model.as_deref(), balance.schedule_loopback)?;
        pinned = Some((exec, model.clone()));
        (provider.to_owned(), model, None)
    } else if let Some(mut route_policy) = routing.filter(|_| input.provider == "auto") {
        route_policy.claude_ml_context_isolation = ml_isolation;
        prefer = toggle_state.prefer_local_colab_mesh_delegates;
        let rule = crate::auto_task_routing::resolve_task(
            &toggle_state.auto_routing_rules, &input.prompt, &route_policy,
        );
        // Cloud admission supplies the provider capability for peer placement. A
        // missing cloud route must not prevent an eligible text-only delegate.
        let probe_peers = input.text_only != Some(true) && balance.authenticated && batch.is_none()
            && input.worktree.is_none() && input.repo_path.is_none()
            && (input.target_node.as_deref() == Some("auto") || (prefer && implicit_link));
        // Compare transport choices against the same local sample and hold.
        let local_sample = std::cell::OnceCell::new();
        let implicit_allowed = |name: &str| balance.balancer.is_none_or(|balancer| {
            local_sample.get_or_init(|| balancer.implicit_local_for(svc, balance.telemetry, ram_pct, placement_demand))
                .as_ref().is_ok_and(|allowed| allowed(name))
        });
        let cloud = crate::web_host_routes::select_task_route(snap, &rule, Some(&route_policy), Some(&toggle_state), false, now)
            .and_then(|route| route.first_available(&mut attempted, |name, model| {
                let key = peers::provider_key(name);
                if input.required_capabilities.iter().any(|cap| cap.strip_prefix("provider:")
                    .is_some_and(|required| peers::provider_key(required) != key)) {
                    return false;
                }
                let local = svc.check_delegate_transport(key).is_ok();
                if probe_peers && (prefer || peers_only || !local) && let Some(balancer) = balance.balancer {
                    let Ok(requirements) = delegate_requirements(&input.required_capabilities, key) else {
                        return false;
                    };
                    let Ok(peers) = balancer.filtered_snapshot(
                        peer_live, Some(svc), balance.telemetry, (PlacementScope::Peers, placement_demand), &requirements,
                        |node, report| supports(node, report) && (!implicit_link || report.results)
                            && report.supports(key, model),
                    ) else { return false };
                    if matches!(peers.decision, BalanceDecision::Selected { .. }) {
                        preferred_peer = Some(peers);
                        return true;
                    }
                }
                if !local || peers_only {
                    return false;
                }
                if implicit_link {
                    return implicit_allowed(key);
                }
                let Some(balancer) = balance.balancer else { return true };
                let Ok(requirements) = delegate_requirements(&input.required_capabilities, key) else {
                    return false;
                };
                // Explicit handoffs cannot use auto. Reuse the selected snapshot below
                // so a second balance decision cannot invalidate this ranking.
                let scope = if probe_peers && !prefer { PlacementScope::Fleet } else { PlacementScope::Local };
                let Ok(candidate) = balancer.filtered_snapshot(
                    peer_live, Some(svc), balance.telemetry, (scope, placement_demand), &requirements,
                    |node, report| supports(node, report) && report.supports(key, model),
                ) else { return false };
                if !matches!(candidate.decision, BalanceDecision::Selected { .. }) {
                    return false;
                }
                ranked_placement = Some(candidate);
                true
            }));
        if preferred_peer.is_some() {
            input.target_node = Some("auto".into());
        }
        if prefer && !peers_only && preferred_peer.is_none() && text_only
            && input.text_only.unwrap_or(input.task_kind.is_none())
        {
            // Explicit placement still requires the configured local capabilities.
            // An unavailable local provider must leave the cloud fallback eligible.
            let local = match (input.target_node.as_ref(), balance.balancer) {
                (Some(_), Some(balancer)) => Some(balancer.local_capabilities()?),
                _ => None,
            };
            if let Some((provider, executor, model)) = dispatch_evaluate::preferred_loopback(
                svc, snap, &route_policy, &rule, ram_pct, now, false, |name| {
                let capability = format!("provider:{name}");
                permitted(name)
                    && (!implicit_link || implicit_allowed(name))
                    && local.as_ref().is_none_or(|caps| caps.contains(&capability))
                    && input.required_capabilities.iter()
                        .all(|cap| !cap.starts_with("provider:") || cap == &capability)
            }) {
                loopback = Some(provider);
                pinned = Some((executor, model));
            }
        }
        if let Some(provider) = loopback {
            (provider.to_owned(), "auto".into(), None)
        } else {
            if input.text_only == Some(true) {
                return Err(error(400, "invalid_text_only"));
            }
            let route = cloud.map_err(|code| error(503, code))?;
            (route.provider, route.model, Some(route.effort))
        }
    } else {
        let Some(model) = input.model.clone().or_else(|| {
            (input.provider == "codex").then(|| crate::dispatch_eval::ASTRA_MODEL.to_owned())
        }) else {
            return Err(error(400, "invalid_request"));
        };
        (input.provider.clone(), model, balance.schedule_effort.or(input.effort))
    };
    if input.text_only == Some(true) && custom.is_none() && loopback.is_none() {
        return Err(error(400, "invalid_text_only"));
    }
    if ml && ml_isolation && !ml_target(&provider, &model) {
        return Err(error(400, "ml_provider_excluded"));
    }
    if (explicit_text || input.provider == "auto") && !crate::web_host_routes::schedule_runner::admission::available(
        snap.status, snap.providers, &provider, false,
    ) {
        return Err(error(503, "delegate_provider_unavailable"));
    }
    if !permitted(&provider) {
        return Err(error(403, "project_provider_not_assigned"));
    }
    if !assigned.is_empty() && !crate::web_host_routes::schedule_runner::admission::project_available(
        snap, &provider, false, now,
    ) {
        return Err(error(503, "project_provider_unavailable"));
    }
    if let Some(selected) = balance.scheduled_selection {
        selected.replace(Some(provider.clone()));
    }
    let runner_provider = peers::provider_key(&provider);
    let _reservation = delegate_guards::admit_delegate_launch(
        toggles, svc, live, balance.telemetry, snap.status, snap.providers, &provider,
        runner_provider, mode == PermissionMode::ReadOnly,
        input.target_node.is_none() || balance.balancer.is_none(), now,
    ).map_err(delegate_guards::LaunchGateDenial::into_response)?;
    let automatic = input.provider == "auto" || balance.inherited_auto;
    let mut receipt = fw_contract::work::DelegateRouting {
        mode: if automatic { "auto" } else { "explicit" }.into(),
        provider: runner_provider.into(),
        model: pinned.as_ref().map_or_else(|| model.clone(), |(_, m)| m.clone()),
        effort: effort.map(|e| e.as_str().into()),
        target_node: "local".into(),
        reason: if !attempted.is_empty() { "prelaunch_failover" } else if automatic {
            "ranked_selection"
        } else { "explicit_provider" }.into(),
        fallbacks_attempted: attempted,
    };
    // A retry must not run locally if the previous peer has gone offline.
    if (prefer || input.target_node.is_some()) && let Some(balancer) = balance.balancer
        && let Some(id) = &input.id
    {
        if validate_id(id).is_err() {
            return Err(error(400, "invalid_id"));
        }
        balancer.check_remote_claim(id, None, now)?;
    }
    if let (Some(target), Some(balancer)) = (input.target_node.as_deref(), balance.balancer) {
        // A batch's completions must reach the same process-local parent inbox.
        let local_only = custom.is_some() || loopback.is_some() || target == "local"
            || input.worktree.is_some()
            || input.repo_path.is_some()
            || batch.is_some();
        let requirements = delegate_requirements(&input.required_capabilities, runner_provider)?;
        let scope = if handoff || peers_only { PlacementScope::Peers } else if local_only || prefer { PlacementScope::Local } else { PlacementScope::Fleet };
        let peer_first = preferred_peer.is_some();
        let placement = match preferred_peer.or(ranked_placement.filter(|_| loopback.is_none())) {
            Some(placement) => placement,
            None => balancer.filtered_snapshot(
                if handoff { linked_live.as_ref() } else { peer_live }, Some(svc), balance.telemetry, (scope, placement_demand), &requirements,
                |name, report| supports(name, report) && report.supports(runner_provider, &model)
                    && (!handoff || (name == target && report.results && report.projects.iter()
                        .any(|p| Some(&p.id) == input.remote_project_id.as_ref()))),
            )?,
        };
        match placement.decision {
            BalanceDecision::Saturated { .. } => {
                return Err(json_response(
                    503,
                    &json!({
                        "schema_version": SCHEMA_VERSION, "error": {"code": "delegation_saturated"},
                        "decision": placement.decision,
                    }),
                ));
            }
            BalanceDecision::Selected { node_id, .. } if node_id != "local" => {
                let Some(endpoint) = placement.endpoints.get(&node_id) else {
                    return Err(error(503, "balance_peer_unavailable"));
                };
                if handoff && (endpoint.session.is_none() || node_id != target) {
                    return Err(error(403, "peer_handoff_not_permitted"));
                }
                crate::runner::validate_delegate_fields(runner_provider, &model, &input.prompt, ml_isolation)
                    .map_err(map_service_error)?;
                if handoff { onboarding_routes::check_identity(svc, parent.project_id.as_deref(), balancer.peer_projects(&node_id), input.remote_project_id.as_deref())?; }
                input.permission_mode = Some(svc.authorized_delegate_mode(&input.parent_thread_id, Some(mode), Some(runner_provider))
                    .map_err(map_service_error)?);
                if local_rules {return Err(error(409,"peer_requires_local_policy"));}
                input.prompt.clone_from(&packet_prompt);
                peer_export::filter(&mut input)?;
                // An automatic peer retry must have the same durable identity.
                let id = input.id.take().ok_or_else(|| error(400, "peer_request_id_required"))?;
                input.id = Some(id.clone());
                input.target_node = Some("local".into());
                input.provider = runner_provider.into();
                input.task_kind = Some(link_kind);
                input.model = Some(model.clone());
                input.effort = effort;
                if ml { input.touches_ml = Some(true); }
                let mut pending = PendingPeer::default();
                if !handoff && !implicit_link {
                    for name in &placement.alternatives {
                        if name == "local" {
                            pending.allow_local = true;
                            break;
                        }
                        if let Some(peer) = placement.endpoints.get(name) {
                            pending.alternatives.push(peer.clone());
                        }
                    }
                    if peer_first && !peers_only && svc.check_delegate_transport(runner_provider).is_ok() {
                        pending.allow_local = balancer.snapshot_for(live, Some(svc), balance.telemetry,
                            PlacementScope::Local, &requirements, placement_demand)
                            .is_ok_and(|p| matches!(p.decision, BalanceDecision::Selected { .. }));
                    }
                }
                input.required_capabilities = requirements;
                receipt.target_node = node_id;
                input.routing = Some(receipt);
                match svc.get_delegate(&id) {
                    Ok(_) => return Err(error(409, "delegate_id_already_exists")),
                    Err(ServiceError::NotFound(_)) => {}
                    Err(err) => return Err(map_service_error(err)),
                }
                return Ok(DelegatePlacement::Remote {
                    endpoint: endpoint.clone(),
                    id,
                    input: Box::new(input),
                    pending: Box::new(pending),
                });
            }
            BalanceDecision::Selected { .. } => {}
        }
    }
    if loopback.is_some() || custom.is_some() {
        lineage.capability_grant = fw_contract::delegation_contract::CapabilityGrant::NONE;
        use fw_core::family_adapter::{ModelFamily, WorkerPacket};
        let mut packet_prompt = packet_prompt;
        let raw_bytes = balance.scheduled_request_bytes.unwrap_or(packet_prompt.len());
        let packet = WorkerPacket {
            task: &packet_prompt,
            owned_paths: input.touched_paths.as_deref().unwrap_or_default(),
            ..Default::default()
        };
        let family = if provider == "bonsai" { ModelFamily::LocalBonsai } else { ModelFamily::LocalQwen };
        let dispatch = family.render(&packet, effort, "read_only");
        // Computed schedules already contain their frozen rules. Charge the entire
        // supplement against the original request without preparing those rules twice.
        let supplement = dispatch.prompt.len().saturating_sub(raw_bytes);
        if balance.prepared_project.is_none() {
            svc.packet(&input.parent_thread_id, None, None, &mut packet_prompt, Some(supplement))
                .map_err(map_service_error)?;
        }
        if supplement > crate::context_packet::Audience::Local.bytes()
            || !dispatch.text_only || dispatch.prompt.len() > crate::runner::MAX_PROMPT_BYTES {
            return Err(error(400, "invalid_prompt"));
        }
        receipt.reason = match loopback {
            Some("colab") => "prefer_colab", Some(_) => "prefer_local_llm", None => "custom_text_only",
        }.into();
        *local_route = Some(receipt.clone());
        let delegate = svc.create_loopback_delegate(crate::threads::NewDelegate {
            id: input.id,
            parent_thread_id: input.parent_thread_id,
            provider,
            model,
            worktree: None,
        }, custom, Some(lineage), dispatch.prompt, input.output_schema.as_ref(), pinned, local_limit, batch, now).map_err(map_service_error)?;
        if let Some(balancer) = balance.balancer {
            balancer.record_dispatch("local");
        }
        return Ok(DelegatePlacement::Local(json_response(201, &json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": crate::host_label::here(&delegate),
            "command_plan": null,
            "routing": receipt,
            "routing_reason": receipt.reason,
            "isolation": {"mode": "none"},
            "target_node": "local",
        }))));
    }
    let (restore, supplement_limit) = prompt_routes::prepare_worker_restore(
        svc, if include_history { balance.recorded } else { Default::default() },
        &mut input, isolation.as_ref(), runner_provider, &model, &packet_prompt,
    )?;
    if build && mode != PermissionMode::ReadOnly && input.text_only != Some(true)
        && toggles.is_some()
    {
        crate::oss_reuse::append(&mut input.prompt, &toggle_state);
    }
    if let Some(paths) = input.touched_paths.as_deref().filter(|paths| !paths.is_empty()) {
        input.prompt.push_str("\nFile ownership (only these paths): ");
        input.prompt.push_str(&json!(paths).to_string());
    }
    if input.prompt.len() > balance.scheduled_request_bytes.unwrap_or(packet_prompt.len()) + supplement_limit {
        return Err(error(413,"protected_context_too_large"));
    }
    let _write_slot = balance.balancer
        .filter(|_| mode != PermissionMode::ReadOnly)
        .map(|b| b.reserve_write(svc, balance.telemetry)).transpose()?;
    let incoming_priority = match risk_level {
        crate::dispatch_eval::RiskLevel::High => 20,
        crate::dispatch_eval::RiskLevel::Medium => 10,
        crate::dispatch_eval::RiskLevel::Low => 0,
    };
    match svc.create_prepared_delegate_with_priority(
        StartDelegateRequest {
            id: input.id,
            parent_thread_id: input.parent_thread_id,
            provider: runner_provider.to_owned(),
            model,
            prompt: input.prompt,
            worktree: input.worktree,
            permission_mode: Some(mode),
            parent_permission_ceiling: None,
            output_schema: input.output_schema,
        },
        Some(lineage), isolation, effort, batch, None, Some(ml_isolation), Some(incoming_priority), now,
    ) {
        Ok((delegate, command_plan, provisioned)) => {
            if let Some(sha) = restore {
                prompt_routes::confirm_restore(&svc.thread_store(), &delegate.parent_thread_id, sha, now);
            }
            *local_route = Some(receipt.clone());
            if let Some(balancer) = balance.balancer {
                balancer.record_dispatch("local");
            }

            let isolation = match provisioned {
                Some(worktree) => json!({
                    "mode": "worktree",
                    "worktree_id": worktree.id,
                    "branch": worktree.branch,
                    "path": worktree.path,
                }),
                None => json!({"mode": "none"}),
            };
            let mut payload = json!({
                "schema_version": SCHEMA_VERSION,
                "delegate": crate::host_label::here(&delegate),
                "command_plan": command_plan,
                "routing": receipt,
                "isolation": isolation,
            });
            if prefer {
                payload["routing_reason"] = json!("cloud_fallback");
            }
            if input.target_node.is_some() {
                payload["target_node"] = json!("local");
            }
            Ok(DelegatePlacement::Local(json_response(201, &payload)))
        }
        Err(e) => Err(map_service_error(e)),
    }
}

include!("delegate_placement/pending_peer.rs");

#[cfg(test)]
mod delegate_placement { include!("delegate_placement/tests.rs"); }
