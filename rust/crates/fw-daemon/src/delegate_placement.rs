fn delegate_requirements(required: &[String], provider: &str) -> Result<Vec<String>, Response> {
    let mut requirements = required.to_vec();
    let capability = format!("provider:{provider}");
    if !requirements.contains(&capability) {
        requirements.push(capability);
    }
    if !crate::workload_balancer::valid_capabilities(&requirements) {
        return Err(error(400, "invalid_delegate_placement"));
    }
    Ok(requirements)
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
    let mut ticket = None;
    let is_keyed = input.client_request_id.is_some();
    if input.client_request_id.is_some() || input.id.is_some() {
        let key_owned = match input.client_request_id.clone() {
            Some(k) => k,
            None => crate::threads::generate_id("unkeyed").map_err(|e| map_service_error(e.into()))?,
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
        let scope = format!("delegate/{}", input.parent_thread_id);
        let unavailable = |_| error(503, "execution_journal_unavailable");
        match Ticket::begin_submitted(&dir, &scope, key, &input, &root, None).map_err(unavailable)? {
            Admission::Conflict => {
                let code = if is_keyed { "client_request_id_conflict" } else { "delegate_id_already_exists" };
                return Err(error(409, code));
            }
            Admission::Busy => return Err(error(503, "execution_journal_full")),
            Admission::Replay(receipt) => {
                let response = match svc.get_delegate(&receipt.root) {
                    Ok(run) if run.parent_thread_id == input.parent_thread_id =>
                        json_response(200, &json!({"schema_version": SCHEMA_VERSION, "delegate": run, "replayed": true})),
                    Ok(_) => return Err(error(409, "delegate_id_already_exists")),
                    Err(ServiceError::NotFound(_)) => json_response(202, &json!({
                        "schema_version":SCHEMA_VERSION,"run_id":receipt.root,"phase":receipt.phase,"replayed":true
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
    let mut result = place_admitted_delegate(input, svc, snap, toggles, auto_policy, balance, now);
    if let Some((t, root)) = ticket {
        let write = match &mut result {
            Ok(DelegatePlacement::Local(_)) if !is_keyed => t.release(),
            Ok(DelegatePlacement::Local(response)) => t.confirm(response.status),
            Ok(DelegatePlacement::Remote { pending, .. }) => {
                pending.0 = Some(t);
                Ok(())
            }
            Err(_) if matches!(svc.get_delegate(&root), Err(ServiceError::NotFound(_))) => t.release(),
            Err(_) => t.unknown(),
        };
        write.map_err(|_| error(503, "execution_journal_unavailable"))?;
    }
    result
}

fn place_admitted_delegate(
    mut input: CreateDelegateBody,
    svc: &SessionService,
    snap: &Snapshot<'_>,
    toggles: Option<&ToggleStore>,
    auto_policy: Option<&AutoPolicyStore>,
    balance: BalanceContext<'_>,
    now: DateTime<Utc>,
) -> Result<DelegatePlacement, Response> {
    let batch = crate::wake_inbox::DelegateBatch::from_fields(
        input.batch_group_id.take(),
        input.batch_size.take(),
    )
    .map_err(|code| error(400, code))?;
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
        Some("auto" | "local") if valid_capabilities(&input.required_capabilities) => {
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
    if balance.prepared_project.is_none() {
        svc.prepare_delegate_prompt(
            &input.parent_thread_id,
            isolation.as_ref(),
            input.worktree.as_deref(),
            &mut input.prompt,
        ).map_err(map_service_error)?;
    }
    if input.prompt.len() > crate::runner::MAX_PROMPT_BYTES {
        return Err(error(400, "invalid_prompt"));
    }
    let mut pinned = None;
    let text_only = isolation.is_none() && input.worktree.is_none()
        && input.permission_mode <= crate::runner::PermissionMode::Supervised;
    let guarded;
    let mut live = balance.live;
    let mut local_limit = None;
    let routing = if input.provider == "auto" || balance.inherited_auto {
        if input.provider == "auto" && !matches!(input.model.as_deref(), None | Some("auto")) {
            return Err(error(400, "auto_delegate_requires_auto_model"));
        }
        let policy = auto_policy.ok_or_else(|| error(503, "auto_policy_unavailable"))?;
        let flags = policy.frozen_security_flags();
        input.permission_mode = input.permission_mode.min(flags.max_runtime_mode());
        if flags.enforce_grants() {
            // Resolve the parent through its persisted grant before admitting its
            // identity to the breaker. The runner rechecks before dispatch.
            input.permission_mode = svc
                .authorized_delegate_mode(&input.parent_thread_id, Some(input.permission_mode), None)
                .map_err(map_service_error)?;
        }
        let (mut route_policy, admitted) = policy
            .authorize_auto_delegate(&input.parent_thread_id, &input.prompt, || {
                let parent = svc
                    .get_thread(&input.parent_thread_id)
                    .map_err(|err| match err {
                        ServiceError::NotFound(_) => (404, "not_found"),
                        _ => (503, "auto_policy_unavailable"),
                    })?;
                if parent.archived {
                    return Err((409, "thread_archived"));
                }
                Ok(())
            })
            .map_err(|(status, code)| error(status, code))?;
        route_policy.managed = fw_core::managed_policy::read_system_managed_policy()
            .map_err(|_| error(503, crate::managed::UNAVAILABLE))?;
        guarded = delegate_guards::admit(&admitted, &input.prompt, svc, live, now)?;
        live = Some(&guarded);
        local_limit = Some(route_policy.max_concurrent_local_requests);
        Some(route_policy)
    } else {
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
    let mut preferred_peer = None;
    let mut prefer = false;
    let mut loopback = match input.provider.as_str() {
        "local" | "qwen4" => Some("qwen4"),
        "colab" | "qwen4_colab" => Some("colab"),
        _ => None,
    };
    let (provider, model, effort) = if let Some(provider) = loopback {
        if !text_only {
            return Err(error(400, "loopback_delegate_read_only"));
        }
        if let Some(exec) = balance.schedule_loopback {
            pinned = Some((exec, input.model.clone().ok_or_else(|| error(400, "invalid_request"))?));
            local_limit = Some(crate::auto_router::MAX_CONCURRENT_LOCAL_REQUESTS);
        }
        (provider.to_owned(), input.model.clone().unwrap_or_else(|| "auto".into()), None)
    } else if let Some(route_policy) = routing.filter(|_| input.provider == "auto") {
        let rules = match toggles.map(ToggleStore::load).transpose() {
            Ok(Some(state)) => {
                prefer = state.prefer_local_colab_mesh_delegates;
                state.auto_routing_rules
            }
            Ok(None) => crate::auto_task_routing::default_rules(),
            Err(_) => return Err(error(503, "auto_routing_unavailable")),
        };
        let rule = crate::auto_task_routing::resolve_rule(
            &rules,
            &input.prompt,
            &[],
            route_policy.is_high_risk,
        );
        // Cloud admission supplies the provider capability for peer placement. A
        // missing cloud route must not prevent an eligible text-only delegate.
        let cloud = crate::web_host_routes::select_task_route(snap, &rule, Some(&route_policy), balance.is_orchestrator, now);
        if prefer && balance.authenticated && batch.is_none()
            && input.worktree.is_none() && input.repo_path.is_none()
            && matches!(input.target_node.as_deref(), None | Some("auto"))
            && let Some(balancer) = balance.balancer
            && let Ok(route) = &cloud
        {
            let requirements = delegate_requirements(&input.required_capabilities, &route.provider)?;
            let peers = balancer.snapshot(
                live, Some(svc), balance.telemetry, PlacementScope::Peers, &requirements,
            )?;
            if matches!(peers.decision, BalanceDecision::Selected { .. }) {
                preferred_peer = Some(peers);
                input.target_node = Some("auto".into());
            }
        }
        if prefer && preferred_peer.is_none() && text_only
            && let Some(exec) = svc.loopback_executor.as_ref()
        {
            // Explicit placement still requires the configured local capabilities.
            // An unavailable local provider must leave the cloud fallback eligible.
            let local = match (input.target_node.as_ref(), balance.balancer) {
                (Some(_), Some(balancer)) => Some(balancer.local_capabilities()?),
                _ => None,
            };
            if let Some((provider, executor, model)) = exec.preferred_text_delegate(&route_policy, |name| {
                let capability = format!("provider:{name}");
                permitted(name)
                    && crate::web_host_routes::schedule_runner::admission::available(
                        snap.status, snap.providers, name, balance.is_orchestrator)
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
            let route = cloud.map_err(|code| error(503, code))?;
            (route.provider, route.model, Some(route.effort))
        }
    } else {
        let Some(model) = input.model.clone() else {
            return Err(error(400, "invalid_request"));
        };
        (input.provider.clone(), model, balance.schedule_effort)
    };
    if !permitted(&provider) {
        return Err(error(403, "project_provider_not_assigned"));
    }
    if !assigned.is_empty() && !crate::web_host_routes::schedule_runner::admission::project_available(
        snap, &provider, balance.is_orchestrator, now,
    ) {
        return Err(error(503, "project_provider_unavailable"));
    }
    let _reservation = delegate_guards::reserve(
        toggles,
        svc,
        live,
        snap.status,
        &provider,
        balance.is_orchestrator,
        now,
    )?;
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
        let local_only = loopback.is_some() || target == "local"
            || input.worktree.is_some()
            || input.repo_path.is_some()
            || batch.is_some();
        let requirements = delegate_requirements(&input.required_capabilities, &provider)?;
        let scope = if local_only || prefer { PlacementScope::Local } else { PlacementScope::Fleet };
        let placement = match preferred_peer {
            Some(placement) => placement,
            None => balancer.snapshot(
                live, Some(svc), balance.telemetry, scope, &requirements,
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
                crate::runner::validate_delegate_fields(&provider, &model, &input.prompt)
                    .map_err(map_service_error)?;
                match svc.authorized_delegate_mode(&input.parent_thread_id, Some(input.permission_mode), Some(&provider)) {
                    Ok(mode) => input.permission_mode = mode,
                    Err(err) => return Err(map_service_error(err)),
                }
                let id = match input.id.take() {
                    Some(id) => id,
                    None => match crate::threads::generate_id("del") {
                        Ok(id) => id,
                        Err(err) => return Err(map_service_error(err.into())),
                    },
                };
                input.id = Some(id.clone());
                input.target_node = Some("local".into());
                if input.provider == "auto" {
                    input.required_capabilities = requirements;
                }
                match svc.get_delegate(&id) {
                    Ok(_) => return Err(error(409, "delegate_id_already_exists")),
                    Err(ServiceError::NotFound(_)) => {}
                    Err(err) => return Err(map_service_error(err)),
                }
                return Ok(DelegatePlacement::Remote {
                    endpoint: endpoint.clone(),
                    id,
                    input: Box::new(input),
                    pending: PendingPeer::default(),
                });
            }
            BalanceDecision::Selected { .. } => {}
        }
    }
    if let Some(endpoint) = loopback {
        let delegate = svc.create_loopback_delegate(crate::threads::NewDelegate {
            id: input.id,
            parent_thread_id: input.parent_thread_id,
            provider,
            model,
            worktree: None,
        }, input.prompt, pinned, local_limit, batch, now).map_err(map_service_error)?;
        if let Some(balancer) = balance.balancer {
            balancer.record_dispatch("local");
        }
        return Ok(DelegatePlacement::Local(json_response(201, &json!({
            "schema_version": SCHEMA_VERSION,
            "delegate": delegate,
            "command_plan": null,
            "routing_reason": if endpoint == "qwen4" { "prefer_local_llm" } else { "prefer_colab" },
            "isolation": {"mode": "none"},
            "target_node": "local",
        }))));
    }
    // The task router and schedule editor use the service name, the runner uses the CLI name.
    let provider = match provider.as_str() {
        "antigravity" | "gemini" => "agy".to_owned(),
        _ => provider,
    };
    match svc.create_prepared_delegate(
        StartDelegateRequest {
            id: input.id,
            parent_thread_id: input.parent_thread_id,
            provider,
            model,
            prompt: input.prompt,
            worktree: input.worktree,
            permission_mode: Some(input.permission_mode),
            parent_permission_ceiling: None,
        },
        isolation,
        effort,
        batch,
        now,
    ) {
        Ok((delegate, command_plan, provisioned)) => {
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
                "delegate": delegate,
                "command_plan": command_plan,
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

// Dropping an unstarted dispatch (including a failed thread spawn) must
// release the reservation. Disarm just before the first possible wire write.
#[derive(Default)]
struct PendingPeer(Option<crate::execution_journal::Ticket>);

impl Drop for PendingPeer {
    fn drop(&mut self) {
        if let Some(ticket) = self.0.take() && let Err(err) = ticket.release() {
            eprintln!("peer receipt release failed: {err}");
        }
    }
}

impl PendingPeer {
    fn start(&mut self) -> Option<crate::execution_journal::Ticket> {
        self.0.take()
    }
}
