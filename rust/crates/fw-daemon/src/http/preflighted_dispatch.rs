//! Dispatch preflighted loopback HTTP requests to their resource handlers.

use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) fn respond_preflighted(
    res: Resource<'_>,
    estop_store: resource::EstopStore<'_>,
    head: &Head,
    rw: Option<&RwOptions>,
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    harness: Option<&Arc<HarnessService>>,
    colab: Option<&Arc<dyn ColabController>>,
    toggles: Option<&ToggleStore>,
    modular_choices: Option<&ModularChoicesStore>,
    rag_policy: Option<&RagPolicyStore>,
    auto_policy: Option<&AutoPolicyStore>,
    ad_hoc: Option<&AdHocStore>,
    custom_scripts: Option<&CustomScriptsStore>,
    web_host: Option<&WebHostConfig>,
    feature_requests: Option<&FeatureRequestStore>,
    feature_request_dispatcher: Option<&FeatureRequestDispatcher>,
    design_docs: Option<&DesignDocStore>,
    clarify_backend: Option<&Arc<dyn crate::clarify::ClarifyBackend>>,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    live_services: Option<&crate::live_routes::LiveServices>,
    tailscale_probe: Option<&dyn crate::tailscale::TailscaleProbe>,
    standalone_cutover_paths: Option<&crate::standalone_cutover_route::StandaloneCutoverPaths>,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    token_economics: Option<&crate::token_economics::TokenEconomicsCache>,
    colab_budget_paths: Option<&[PathBuf]>,
    license: Option<&LicenseConfig>,
    coach_lessons_path: Option<&std::path::Path>,
    schedules: Option<&ScheduleAccess>,
    custom_providers: Option<&CustomProviderStore>,
    provider_eval: Option<&ProviderEvalStore>,
    provider_ingest_transport: Option<&dyn ProviderIngestTransport>,
    provider_secret_lookup: Option<&dyn SecretLookup>,
    repo_updater: Option<&Arc<RepoUpdater>>,
    dispatch_ledger: Option<&DispatchLedgerStore>,
    preview_sessions: Option<&PreviewSessionStore>,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
    resource_telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    workload_balancer: Option<&crate::workload_balancer::WorkloadBalancer>,
    verified_peer: Option<&crate::peer_identity::VerifiedPeerRequest>,
) -> Response {
    // The startup snapshot predates Settings edits. Overlay only the public API
    // profiles here so an explicit billing choice is never added to Auto routing.
    let catalog;
    let refreshed;
    let demo = crate::demo::is_demo_snapshot(snap.status) || crate::demo::is_demo_query(head.query);
    let snap = if !demo && matches!(res, Resource::Providers | Resource::DashboardSnapshot)
        && let Some(rw) = rw
    {
        let mut entries = snap.providers.as_object().cloned().unwrap_or_default();
        entries.retain(|id, _| fw_core::providers::codex_api_id(id).is_none());
        entries.extend(crate::codex_api::views(&rw.skill_dir).unwrap_or_default());
        catalog = Value::Object(entries);
        refreshed = Snapshot { status: snap.status, providers: &catalog };
        &refreshed
    } else {
        snap
    };
    match res {
        Resource::McpConfigs | Resource::McpServers => {
            return crate::mcp_manager::respond(head, None);
        }
        Resource::McpServer(name) => return crate::mcp_manager::respond(head, Some(name)),
        _ => {}
    }
    if res == Resource::CoachTick {
        if head.query.is_some() {
            return error(400, "invalid_request");
        }
        if let Err(resp) = require_empty_run_body(head.body) {
            return resp;
        }
        return crate::live_routes::run_coach_tick(live_services);
    }
    if res == Resource::CoachLessons {
        return crate::coach_lessons::respond(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if res == Resource::CoachLessonsPropose {
        return crate::coach_lessons::respond_propose(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if res == Resource::CoachLessonsVerify {
        return crate::coach_lessons::respond_verify(
            head,
            rw.map(|r| (r.daemon_dir.as_path(), r.skill_dir.as_path())),
            live_services.and_then(|s| s.fw_dir.as_deref()),
            coach_lessons_path,
        );
    }
    if matches!(res, Resource::CutoverReadiness | Resource::SafeConsoleCheck) {
        let probes =
            crate::cutover_routes::Probes::read(snap.status, rw.map(|rw| rw.skill_dir.as_path()));
        let result = if res == Resource::CutoverReadiness {
            probes.readiness()
        } else {
            probes.console_check()
        };
        return json_response(200, &result);
    }
    if let Some(response) = web_delivery::respond(res, head, web_host, token, environment) {
        return response;
    }
    let mut pacing_status;
    let pacing_snapshot;
    // Delegate listings only read session records, even with a newer shared toggle schema.
    let needs_pacing = matches!(
        res,
        Resource::Pacing | Resource::DashboardSnapshot | Resource::DispatchEvaluate | Resource::DispatchT3
    ) || (res == Resource::Delegates && head.method == "POST")
        || (res == Resource::Peers && matches!(head.query, Some("scope=local" | "scope=delegate" | "scope=schedule" | "scope=handoff")));
    let preview_pacing = demo && matches!(res, Resource::Pacing | Resource::DashboardSnapshot);
    let snap = if needs_pacing && !preview_pacing && let Some(store) = toggles {
        let state = match store.load() {
            Ok(state) => state,
            Err(_) => return error(503, "pacing_settings_unavailable"),
        };
        pacing_status = snap.status.clone();
        crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut pacing_status, &state);
        crate::runtime::overlay_persisted_pacing_modes(
            &mut pacing_status,
            &Value::Null,
            Some(&state),
        );
        if matches!(res, Resource::Pacing | Resource::DashboardSnapshot | Resource::DispatchEvaluate) {
            pacing_status["burn_plan"] = crate::slot_refill_publisher::live::burn::published(
                store.state_dir(), &pacing_status, snap.providers, &state, now,
            );
        }
        if matches!(res, Resource::Pacing | Resource::DashboardSnapshot) {
            crate::dispatch_eval::usage::overlay(&mut pacing_status, snap.providers, &state, now);
        }
        pacing_snapshot = Snapshot {
            status: &pacing_status,
            providers: snap.providers,
        };
        &pacing_snapshot
    } else {
        snap
    };
    if let Some(response) = prompt_routes::respond(
        res, head, snap, web_host, sessions, token, custom_providers, rw, live_services,
        auto_policy, provider_eval, ad_hoc, feature_requests, now, workload_balancer, resource_telemetry,
    ) {
        return response;
    }
    let effective_daemon_dir = rw
        .map(|r| r.daemon_dir.as_path())
        .or_else(|| live_services.and_then(|s| s.daemon_dir.as_deref()));
    let panel_dir = || panels::state_dir(rw, live_services, modular_choices, rag_policy);
    if matches!(res, Resource::Approvals | Resource::ApprovalDecide(_)
        | Resource::RuntimeRequests | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::Bookmarks | Resource::Skills
        | Resource::UiTheme | Resource::RagTelemetry | Resource::TeamRoster | Resource::TeamInvite | Resource::TeamRole | Resource::GlassesHud) {
        return panels::respond(res, head, panel_dir(), now, snap, sessions, live_services, resource_telemetry);
    }
    if matches!(res, Resource::Traces | Resource::Trace(_) | Resource::TracePolicy) {
        return trace_history_routes::respond(res, head, web_host, panel_dir());
    }
    if matches!(res, Resource::Cores | Resource::CoreVerify) {
        return crate::cores::respond(head, effective_daemon_dir);
    }
    if res == Resource::Grants {
        return crate::grants::respond(head, effective_daemon_dir);
    }
    if let Resource::Desktop(route) = res {
        return route.respond(head, panel_dir());
    }
    if res == Resource::HooksConfig {
        return respond_hooks_config(
            head.query,
            head.body,
            rw.map(|r| r.skill_dir.as_path()),
            live_services.and_then(|s| s.fw_dir.as_deref()),
        );
    }
    if matches!(res, Resource::EfficiencyStatus | Resource::EfficiencyApply
        | Resource::EfficiencyRollback)
    {
        let home = crate::live_routes::default_home_dir();
        return token_efficiency::respond(res, head.query, head.body, home.as_deref());
    }
    if matches!(res, Resource::HooksHealth | Resource::HooksRepair) {
        let skill = live_services.and_then(|s| s.fw_dir.as_deref()).or(rw.map(|r| r.skill_dir.as_path()));
        let hosts = crate::web_host_routes::HookHosts::from_env();
        return crate::web_host_routes::respond_hooks_health(head.method, head.query, head.body, skill, &hosts);
    }
    if res == Resource::HooksCustom {
        return respond_hooks_custom(head.method, head.query, head.body, effective_daemon_dir);
    }
    if res == Resource::HooksWriteScan {
        return respond_hooks_write_scan(head.method, head.query, head.body, effective_daemon_dir);
    }
    if res == Resource::HooksToggle {
        return respond_hooks_toggle(
            head.query,
            head.body,
            effective_daemon_dir,
            live_services.and_then(|s| s.fw_dir.as_deref()),
            now,
        );
    }
    if let Some(action) = res.local_llm_action() {
        return respond_local_llm(action, head, web_host, live_services, token);
    }
    if matches!(res, Resource::Attachments | Resource::Transcribe | Resource::DeviceScreenshot(_) | Resource::PreviewScreenshot)
        && let Some(dir) = web_host.and_then(|web| web.uploads_dir.as_deref())
        && let Some(svc) = sessions
    {
        crate::web_host_routes::expire_uploads(dir, &svc.thread_store(), &[]);
    }
    if let Some(response) = interaction_routes::respond(
        res, head, web_host, effective_daemon_dir, preview_sessions, clarify_backend, now,
    ) {
        return response;
    }
    if matches!(res, Resource::Verify | Resource::DelegateLogs(_)) {
        return respond_verification(res, head, sessions, worktrees, token);
    }
    let registry = || custom_providers.map(|s| s.registry.clone())
        .or_else(|| effective_daemon_dir.map(crate::model_registry::ModelRegistry::new));
    if matches!(res, Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe) {
        return crate::model_registry::respond(head, registry().as_ref(), now);
    }
    if matches!(res, Resource::ModelCatalog | Resource::ModelRefresh) {
        return crate::model_catalog_routes::respond(res == Resource::ModelRefresh, head.body, t3_quota, snap.providers, registry().as_ref(), now);
    }
    use crate::slot_refill_publisher::live::pools;
    let pool_services = pools::Services {
        toggles, sessions, web: web_host, live: live_services, balancer: workload_balancer, telemetry: resource_telemetry,
    };
    if matches!(res, Resource::DispatchEvaluate | Resource::DispatchT3) {
        return respond_dispatch_evaluate(head, snap, now, host_memory, auto_policy, &pool_services);
    }
    if res == Resource::SchedulePreview {
        return respond_schedule_preview(head, now);
    }
    if matches!(res, Resource::License | Resource::LicenseImport) {
        return respond_license(res, head, license, token.is_some(), now.timestamp());
    }
    if res == Resource::HarnessPrompt {
        let cookie_auth_enabled = web_host.is_some_and(WebHostConfig::has_web_ui);
        return match harness_preflight(head, harness, sessions, token, cookie_auth_enabled) {
            Ok((service, prepared)) => match service.try_acquire() {
                Some(_slot) => service.execute(prepared),
                None => error(429, "harness_busy"),
            },
            Err(response) => response,
        };
    }
    if res == Resource::Toggles {
        return respond_toggles(head, toggles, now, rw.map(|r| r.skill_dir.as_path()));
    }
    if res == Resource::DispatchLedger {
        return respond_dispatch_ledger(
            head,
            dispatch_ledger,
            rw.map(|r| r.skill_dir.as_path()),
            now,
        );
    }
    if let Resource::ReviewProcess(target) = res {
        return crate::review_process_routes::respond(custom_providers, head.method, target, head.query, head.body);
    }
    if let Resource::Packs | Resource::Pack(_) | Resource::PackExport(_) = res {
        let id = match res {
            Resource::Pack(id) | Resource::PackExport(id) => Some(id),
            _ => None,
        };
        return crate::packs::respond(custom_providers, head.method, id, head.body);
    }
    if let Resource::PackWaivers(id) = res {
        return crate::packs::respond_waivers(custom_providers, id, head.body);
    }
    if let Resource::PackRemovals | Resource::PackRemoval(_) = res {
        let id = if let Resource::PackRemoval(id) = res { Some(id) } else { None };
        return crate::packs::respond_removals(custom_providers, head.method, id, head.body);
    }
    if let Resource::Experiments(route) = res {
        let dir = live_services.and_then(|services| services.daemon_dir.as_deref());
        return crate::experiment_routes::respond(head, route, dir, now);
    }
    if res == Resource::CustomHarnesses {
        return crate::custom_harnesses::respond(custom_providers, head.method, head.query, head.body);
    }
    if res == Resource::CustomProviders {
        return respond_custom_providers(head, None, custom_providers, provider_secret_lookup, now);
    }
    if let Resource::CustomProvider(id) = res {
        return respond_custom_providers(
            head,
            Some(id),
            custom_providers,
            provider_secret_lookup,
            now,
        );
    }
    if res == Resource::ProviderIngest {
        return respond_provider_ingest(
            head,
            custom_providers,
            provider_ingest_transport,
            provider_secret_lookup,
            now,
        );
    }
    if res == Resource::RagEngine {
        return respond_rag_engine(head, modular_choices, now);
    }
    if res == Resource::RagPolicy {
        return if head.method == "POST" {
            crate::rag_admin::respond_source_update(head, rag_policy, now.timestamp_millis())
        } else {
            respond_rag_policy(head, rag_policy, now)
        };
    }
    if res == Resource::RagDocument {
        return crate::rag_admin::respond_document(head, live_services, rag_policy.map(RagPolicyStore::state_dir));
    }
    if res == Resource::RagQuery {
        return crate::rag_admin::respond_query(
            head, modular_choices,
            live_services,
            rag_policy.map(RagPolicyStore::state_dir),
        );
    }
    if res == Resource::LoopsCatalog {
        return respond_loops_catalog(head, modular_choices, schedules);
    }
    if res == Resource::LoopsToggle {
        return respond_loops_toggle(head, modular_choices, schedules, now);
    }
    if res == Resource::AutoPolicy {
        return respond_auto_policy(head, auto_policy, now);
    }
    if res == Resource::AutoClassify {
        return respond_auto_classify(head, auto_policy);
    }
    if res == Resource::AdHocThreads {
        return respond_adhoc_collection(
            head,
            snap,
            ad_hoc,
            web_host,
            auto_policy,
            provider_eval,
            now,
        );
    }
    if let Resource::AdHocThread(id) = res {
        return respond_adhoc_item(head, id, ad_hoc);
    }
    if res == Resource::CustomScripts {
        return respond_scripts_collection(head, custom_scripts, now);
    }
    if res == Resource::CustomScriptsConfig {
        return respond_scripts_config(head, custom_scripts);
    }
    if let Resource::CustomScript(id) = res {
        return respond_script_item(head, id, custom_scripts, now);
    }
    if let Resource::CustomScriptRun(id) = res {
        return respond_script_run(head, id, custom_scripts, now);
    }
    if res == Resource::ProviderCapabilities {
        return respond_provider_capabilities(head, provider_eval);
    }
    if res == Resource::ProviderEval {
        return respond_provider_eval(head, provider_eval, now);
    }
    if res == Resource::ProviderOutcome {
        return respond_provider_outcome(head, provider_eval, now);
    }
    if matches!(res, Resource::CodexApiSettings | Resource::ProviderPacingMode | Resource::ProviderAuth)
        || is_schedule_resource(res)
        || is_hook_timer_resource(res)
    {
        return error(503, "endpoint_unavailable");
    }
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
            | Resource::ThreadRestore(_)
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
    if let Resource::ModelDrift(route) = res {
        let drift = provider_eval.map(ProviderEvalStore::drift);
        return crate::model_drift::routes::respond(route, head, drift, now);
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
    if res == Resource::XWatch {
        let fw_dir = live_services.and_then(|s| s.fw_dir.as_deref());
        return crate::x_watch::respond(head, fw_dir);
    }
    if res == Resource::AgentRules {
        let fw_dir = live_services.and_then(|s| s.fw_dir.as_deref());
        return crate::agent_rules::respond(head, fw_dir, policy_dir);
    }
    if res == Resource::LocalMedia {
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
        res, head, snap, rw, sessions, toggles, live_services, effective_daemon_dir,
        custom_providers, coach_lessons_path, schedules, t3_quota, rag_policy, policy_dir, now,
    ) {
        return response;
    }
    if matches!(res, Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke) {
        return peer_identity_routes::respond(head, toggles, now);
    }
    if res == Resource::Peers {
        return peers::respond(head, token, workload_balancer, sessions, resource_telemetry, snap, toggles, auto_policy, live_services, verified_peer, now);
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
        if let Some(active) = estop_store.active() {
            value["estop"] = json!({"active": active});
        }
        value["tls_group"] = json!(head.tls_group);
        if let Some(store) = toggles && let Ok(state) = store.load() {
            value["toggles"] = json!({
                "prefer_local_colab_mesh_delegates": state.prefer_local_colab_mesh_delegates,
            });
        }
    }
    if !demo && res == Resource::Status
        && let Some(slots) = web_host
            .and_then(|cfg| cfg.prompt_executor.as_deref())
            .and_then(PromptExecutor::provider_slot_snapshot)
        && let Some(obj) = value.as_object_mut()
    {
        obj.insert(
            "provider_slots".to_owned(),
            serde_json::to_value(slots).expect("serializable provider_slots"),
        );
    }
    let body = serde_json::to_vec(&value).expect("serializable snapshot");
    if res == Resource::Health {
        json_bytes_response(200, body)
    } else {
        tagged_json(head, body, cache)
    }
}
