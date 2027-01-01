//! Conversation, workspace and dashboard routes after control requests.
use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn respond(
    res: Resource<'_>,
    estop_store: resource::EstopStore<'_>,
    head: &Head,
    rw: Option<&RwOptions>,
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    colab: Option<&Arc<dyn ColabController>>,
    toggles: Option<&ToggleStore>,
    modular_choices: Option<&ModularChoicesStore>,
    rag_policy: Option<&RagPolicyStore>,
    auto_policy: Option<&AutoPolicyStore>,
    web_host: Option<&WebHostConfig>,
    feature_requests: Option<&FeatureRequestStore>,
    feature_request_dispatcher: Option<&FeatureRequestDispatcher>,
    design_docs: Option<&DesignDocStore>,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<&crate::live_routes::LiveServices>,
    tailscale_probe: Option<&dyn crate::tailscale::TailscaleProbe>,
    standalone_cutover_paths: Option<&crate::standalone_cutover_route::StandaloneCutoverPaths>,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    token_economics: Option<&crate::token_economics::TokenEconomicsCache>,
    colab_budget_paths: Option<&[PathBuf]>,
    coach_lessons_path: Option<&std::path::Path>,
    schedules: Option<&ScheduleAccess>,
    custom_providers: Option<&CustomProviderStore>,
    repo_updater: Option<&Arc<RepoUpdater>>,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
    resource_telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    workload_balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    verified_peer: Option<&crate::peer_identity::VerifiedPeerRequest>,
    demo: bool,
) -> Response {
    let effective_daemon_dir = rw
        .map(|r| r.daemon_dir.as_path())
        .or_else(|| live_services.and_then(|s| s.daemon_dir.as_deref()));
    if matches!(res, Resource::HygieneStatus | Resource::HygieneRun | Resource::HygieneConfig) {
        return crate::build_hygiene::respond(
            effective_daemon_dir, head, live_services.map(|s| &s.worktree_activity),
            crate::runtime::HYGIENE_SIGNALS,
        );
    }
    let panel_dir = || panels::state_dir(rw, live_services, modular_choices, rag_policy);
    use crate::slot_refill_publisher::live::pools;
    let pool_services = pools::Services {
        toggles, sessions, web: web_host, live: live_services, balancer: workload_balancer, telemetry: resource_telemetry,
    };
    if matches!(res, Resource::Messages | Resource::MessageAck(_)) {
        return misc_routes::respond_messages(
            res, head, sessions, token, live_services, web_host, now,
        );
    }
    if let Resource::Deliveries(route) = res {
        return misc_routes::respond_deliveries(route, head, sessions, token, live_services, now);
    }
    if matches!(
        res,
        Resource::Threads
            | Resource::Thread(_)
            | Resource::ThreadTail(_)
            | Resource::ThreadHealth(_)
            | Resource::ThreadProfile(_)
            | Resource::ThreadBookmark(_)
            | Resource::ThreadLifecycle(_)
            | Resource::ThreadRestore(_) | Resource::ThreadContext(_)
            | Resource::ThreadMessages(_)
            | Resource::ThreadHandoff(_)
            | Resource::ImportHandoff
            | Resource::ThreadClear(_)
            | Resource::ThreadArchive(_)
            | Resource::ContextPolicy
            | Resource::Delegates
            | Resource::Delegate(_)
            | Resource::DelegateCancel(_)
            | Resource::WakeInbox
            | Resource::PrWatches
            | Resource::PrWatchSettings
            | Resource::PrWatchCreate
            | Resource::PrUnwatch(_)
            | Resource::PrLinkCreate
            | Resource::PrUnlink(_)
            | Resource::PrCiLogs(_)
            | Resource::PrCiRerun(_)
    ) {
        return respond_session(live_services, res, head, sessions, snap, toggles, auto_policy, now, workload_balancer);
    }
    if matches!(
        res,
        Resource::WorktreePrune | Resource::Worktrees | Resource::Worktree(_) | Resource::WorktreeDiff(_)
    ) {
        let cookie_auth_enabled = web_host.is_some_and(WebHostConfig::has_web_ui);
        return respond_worktree(res, head, worktrees, token, cookie_auth_enabled);
    }
    if matches!(res, Resource::Reviews | Resource::Review(_)) {
        return respond_review(res, head, worktrees, token, web_host.is_some_and(WebHostConfig::has_web_ui), now);
    }
    let train_route = match res {
        Resource::MergeTrainPlan => Some(TrainRoute::Plan),
        Resource::MergeTrainBuild => Some(TrainRoute::Build),
        _ => None,
    };
    if let Some(route) = train_route {
        return crate::merge_train::routes::respond(route, head, sessions, worktrees, map_worktree_error);
    }
    if matches!(res, Resource::Backlog | Resource::BacklogSummary | Resource::BacklogClose | Resource::BacklogLease) {
        return crate::backlog::respond(head, feature_requests);
    }
    if matches!(
        res,
        Resource::FeatureRequests | Resource::FeatureRequest(_)
    ) {
        return respond_feature_requests(
            res,
            head,
            feature_requests,
            feature_request_dispatcher,
            now,
        );
    }
    if res == Resource::Ready {
        return ready_response(head.query, snap, now);
    }
    if matches!(res, Resource::T3Threads | Resource::T3Read(_) | Resource::T3Send(_)) {
        use crate::t3_chat::Target;
        let target = match res {
            Resource::T3Read(target) => target,
            Resource::T3Send(id) => Target::Thread(id),
            _ => Target::Threads,
        };
        let uploads = web_host.and_then(|cfg| cfg.uploads_dir.as_deref());
        let export = |source: &str| {
            validate_id(source).map_err(|_| error(400, "invalid_id"))?;
            let svc = sessions.ok_or_else(|| error(503, "sessions_unavailable"))?;
            let thread = svc.get_thread(source).map_err(map_service_error)?;
            let ml_isolation = toggles
                .map(|store| {
                    store
                        .load()
                        .ok()
                        .is_none_or(|state| state.safety_guardrails.claude_ml_context_isolation)
                })
                .or_else(|| effective_daemon_dir.map(crate::toggles::ml_isolation_enabled))
                .unwrap_or_else(|| svc.ml_isolation_enabled());
            crate::t3_chat::project_export(&thread, ml_isolation, || {
                crate::portable_handoff::Export::default()
                    .build(&thread, &svc.context_policy().map_err(map_service_error)?)
                    .map_err(|err| map_service_error(err.into()))
            })
        };
        return thread_ownership::bridge(sessions, head, target, live_services, || {
            let profiles = sessions.map(|svc| svc.thread_store());
            crate::t3_chat::respond(
                crate::t3_chat::deliver, head, target, live_services, uploads, profiles.as_deref(), export,
            )
        });
    }
    if res == Resource::IntegrationStatus {
        if head.query.is_some_and(|q| !q.is_empty()) {
            return error(400, "invalid_query");
        }
        return thread_ownership::inventory(sessions, crate::t3_integration::status(
            snap.status, t3_quota, now, live_services, worktrees, workspace_roots,
        ));
    }
    if res == Resource::T3Quota {
        return t3_quota_response(head.query, snap, t3_quota, now);
    }
    if res == Resource::ColabPacing {
        let report = crate::colab_pacing::evaluate_colab_pacing_from_paths(colab_budget_paths, now);
        let mut value = serde_json::to_value(&report).expect("serializable colab pacing report");
        if let Some(obj) = value.as_object_mut() {
            crate::colab_pacing::insert_daily_and_total_cu_fields(obj, &report, now);
        }
        crate::colab_routes::project_fleet(&mut value,colab);
        return json_response(200, &value);
    }
    if res == Resource::RegressionSummary {
        return crate::regression::respond_summary(effective_daemon_dir);
    }
    if res == Resource::ColabStatus {
        return respond_colab_status(head, colab);
    }
    if res == Resource::ColabStart {
        return respond_colab_start(head, colab);
    }
    if res == Resource::ColabStop {
        return respond_colab_stop(head, colab);
    }
    if res == Resource::ColabClearLock {
        return crate::colab_clear_lock::respond_colab_clear_lock(head, colab);
    }
    if res == Resource::ColabSettings {
        return respond_colab_settings(head, colab);
    }
    let restart = rw.map(|rw| (rw.restart.as_ref(), rw.daemon_dir.as_path()));
    if res == Resource::UpdaterStatus {
        let status = respond_updater(UpdaterRoute::Status, head, repo_updater, schedules, now);
        return crate::updater_restart_routes::with_restart(status, restart);
    }
    if let Resource::UpdaterRestart(route) = res {
        return crate::updater_restart_routes::respond(route, head, restart);
    }
    if res == Resource::UpdaterCheck {
        return respond_updater(UpdaterRoute::Check, head, repo_updater, schedules, now);
    }
    if res == Resource::UpdaterRemove {
        return respond_updater(UpdaterRoute::Remove, head, repo_updater, schedules, now);
    }
    if res == Resource::UpdaterRestore {
        return respond_updater(UpdaterRoute::Restore, head, repo_updater, schedules, now);
    }
    let policy_dir = rag_policy.map(RagPolicyStore::state_dir);
    if let Resource::Onboarding(route) = res {
        return onboarding_routes::respond(
            route, head, snap, rw, sessions, toggles, design_docs, workspace_roots,
            workload_balancer, live_services, custom_providers, rag_policy, now,
        );
    }
    if res == Resource::XWatch {
        let fw_dir = live_services.and_then(|s| s.fw_dir.as_deref());
        return crate::x_watch::respond(head, fw_dir);
    }
    if res == Resource::AgentRules {
        let fw_dir = live_services.and_then(|s| s.fw_dir.as_deref());
        return crate::agent_rules::respond(crate::file_policy::RULES_ACCESS,head, fw_dir, policy_dir);
    }
    if res == Resource::PreviewHtmlPrepare {
        return crate::preview_routes::html_prepare::respond(head.query, head.body, |path| {
            local_media::open_html(path, workspace_roots, effective_daemon_dir, policy_dir)
        });
    }
    if matches!(res, Resource::LocalMedia | Resource::MediaProbe) {
        return local_media::respond(head, workspace_roots, web_host, effective_daemon_dir, policy_dir);
    }
    if let Resource::T3Attachment(id) = res {
        let dir = live_services.and_then(|s| s.bridge_userdata.as_deref());
        return t3_attachments::respond(head, id, dir, sessions);
    }
    if let Some(response) = workspace_routes::respond(
        res, head, design_docs, sessions, workspace_roots, policy_dir, token, now, live_services,
    ) {
        if matches!((res, head.method), (Resource::Projects, "POST") | (Resource::Project(_), "PATCH" | "DELETE"))
            && (200..300).contains(&response.status)
        {
            crate::rag_indexer::projects_changed(live_services, rag_policy);
        }
        return response;
    }
    if res == Resource::FleetThreads {
        if let Some(auth::Browser::Peer(..)) = token.map(|t| &t.browser) {
            let denied = || error(403, "service_sharing_disabled");
            if head.method != "GET" || head.query != Some("local_only=1") {
                return denied();
            }
            let Some(b) = workload_balancer else { return denied() };
            let sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
            let Some(names) = peers::allowed_inbound_links(token, b, live_services, &sharing, false)
            else { return denied() };
            let [name] = names.as_slice() else { return denied() };
            if let Err(response) = peer_verify::check_sender(toggles, verified_peer, name, head) {
                return response;
            }
        }
        return crate::live_routes::fleet_threads::respond(
            head.query, sessions, live_services, web_host, workload_balancer, toggles,
        );
    }
    if let Some(response) = live_rag_routes::respond(
        res, head, snap, rw, sessions, toggles, live_services, web_host, effective_daemon_dir,
        custom_providers, coach_lessons_path, schedules, t3_quota, rag_policy, policy_dir, now,
    ) {
        return response;
    }
    if matches!(res, Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke) {
        return peer_identity_routes::respond(head, toggles, now);
    }
    if res == Resource::Peers {
        return peers::respond(head, token, workload_balancer, sessions, resource_telemetry, snap, toggles, auto_policy, live_services, verified_peer, workspace_roots, now);
    }
    if matches!(res, Resource::DelegationBalance | Resource::DelegationBalancePolicy) {
        return crate::workload_balancer::respond(
            head, workload_balancer, live_services, sessions, resource_telemetry,
        );
    }
    if res == Resource::SlotRefillPools {
        return pools::respond(head.query, snap, &pool_services);
    }
    if res == Resource::TelemetryResources {
        if head.query == Some("view=latest") {
            let now_ms = now.timestamp_millis().max(0) as u64;
            return json_response(200, &crate::resource_telemetry::latest(resource_telemetry, now_ms));
        }
        let value = resource_telemetry
            .map(crate::resource_telemetry::ResourceTelemetry::snapshot)
            .unwrap_or_else(|| Arc::new(crate::resource_telemetry::empty_history()));
        return json_response(200, &value);
    }
    let analytics = |handler: fn(&Head, Option<&crate::analytics_sqlite::AnalyticsStore>, Option<&str>, DateTime<Utc>) -> Response| {
        let store = panel_dir().map(crate::analytics_sqlite::AnalyticsStore::for_state_dir);
        let home = crate::live_routes::default_home_dir();
        handler(head, store.as_ref(), home.as_deref().and_then(std::path::Path::to_str), now)
    };
    match res {
        Resource::AnalyticsScorecard => return analytics(crate::analytics_routes::respond_fleet_scorecard),
        Resource::AnalyticsExport => return analytics(crate::analytics_routes::respond_analytics_export),
        Resource::AnalyticsWeeklyDigest => return analytics(crate::analytics_routes::respond_weekly_digest),
        _ => {}
    }
    if res == Resource::TokenEconomics {
        let value = if let Some(cache) = token_economics {
            cache.trigger_refresh();
            cache.snapshot()
        } else {
            Arc::new(crate::token_economics::unavailable_value())
        };
        if let Some(anchor) = web_host.and_then(|web| web.prompt_trace_store.usage_anchor_summary())
        {
            let mut value = Arc::unwrap_or_clone(value);
            value["usage_anchor"] = json!(anchor);
            return json_response(200, &value);
        }
        return json_response(200, &value);
    }
    if res == Resource::DiagnosticsBinaries {
        return binary_diagnostics::respond();
    }
    if res == Resource::Doctor {
        return doctor_route::respond(snap, environment, host_memory, panel_dir(), now);
    }
    if res == Resource::TailscaleStatus {
        let default_probe = crate::tailscale::SystemTailscaleProbe;
        let fleet_sharing = crate::toggles::FleetSharingConfig::from_store(toggles);
        return crate::tailscale::respond(
            head,
            tailscale_probe.unwrap_or(&default_probe),
            fleet_sharing,
        );
    }
    if res == Resource::StandaloneCutover {
        let effective_index = web_host.and_then(WebHostConfig::effective_web_ui_index_path);
        let default_paths = crate::standalone_cutover_route::StandaloneCutoverPaths::from_runtime(
            effective_daemon_dir,
            effective_index.as_deref(),
        );
        return crate::standalone_cutover_route::respond(
            head,
            snap,
            standalone_cutover_paths.unwrap_or(&default_paths),
            now,
        );
    }
    if res == Resource::DashboardSnapshot {
        return dashboard_snapshot_response_for(head.query, snap, now, environment);
    }
    if res == Resource::SyncStream {
        return error(400, "websocket_upgrade_required");
    }
    if res == Resource::EventsStream {
        return match crate::sse::stream_cursor(head.last_event_id, head.query) {
            Ok(_) => crate::sse::sse_handshake_response(),
            Err(code) => error(400, code),
        };
    }
    let (mut value, cache) = representation_for(res, head.query, snap, environment, now);
    if res == Resource::Capabilities {
        value["runtime"] = json!(live_services.and_then(|s| s.runtime_capabilities));
        if let Some(svc) = sessions.filter(|svc| svc.pr_watch_config.is_some()) {
            let enabled = svc.pr_watcher().is_some();
            value["runtime"]["prs"] = json!(crate::runtime_capabilities::pr_status(
                enabled, false, enabled, enabled && panels::gh_available(),
            ));
            value["runtime"]["prs"]["enabled"] = json!(enabled);
            value["runtime"]["prs"]["configurable"] = json!(true);
        }
    }
    if !demo && res == Resource::Status {
        status_cache::add_live_fields(&mut value, estop_store, head.tls_group, toggles, web_host);
    }
    let body = serde_json::to_vec(&value).expect("serializable snapshot");
    if res == Resource::Health {
        json_bytes_response(200, body)
    } else {
        tagged_json(head, body, cache)
    }
}
