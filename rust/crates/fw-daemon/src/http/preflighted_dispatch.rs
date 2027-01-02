//! Dispatch preflighted loopback HTTP requests to their resource handlers.

use super::*;

/// One preflighted request and everything its resource handlers may use.
///
/// `services` leaves the wake, hook timer and secret prompt stores unset because their routes are
/// answered before dispatch. Its provider transport and secret lookup are unset too; only
/// `respond_preflighted` uses those.
#[derive(Clone, Copy)]
pub(super) struct DispatchContext<'a> {
    pub(super) res: Resource<'a>,
    pub(super) estop_store: resource::EstopStore<'a>,
    pub(super) head: &'a Head<'a>,
    pub(super) rw: Option<&'a RwOptions>,
    pub(super) snap: &'a Snapshot<'a>,
    pub(super) token: Option<&'a BearerToken>,
    pub(super) t3_quota: &'a T3QuotaConfig,
    pub(super) token_economics: Option<&'a crate::token_economics::TokenEconomicsCache>,
    pub(super) colab_budget_paths: Option<&'a [PathBuf]>,
    pub(super) now: DateTime<Utc>,
    pub(super) verified_peer: Option<&'a crate::peer_identity::VerifiedPeerRequest>,
    pub(super) services: RouteServices<'a>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the connection and route pipeline pass every optional service separately"
)]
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
    event_bus: Option<&crate::sse::EventBus>,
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
        Resource::PushRegister | Resource::PushUnregister => {
            return push_routes::respond(res, head, rw, token);
        }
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
            | Resource::Onboarding(_)
    ) || (res == Resource::Delegates && head.method == "POST")
        || (res == Resource::Peers && matches!(head.query, Some("scope=local" | "scope=delegate" | "scope=schedule" | "scope=handoff" | peers::preflight::QUERY)));
    let preview_pacing = demo && matches!(res, Resource::Pacing | Resource::DashboardSnapshot);
    let snap = if needs_pacing && !preview_pacing && let Some(store) = toggles {
        let state = match store.load() {
            Ok(state) => state,
            Err(_) => return error(503, "pacing_settings_unavailable"),
        };
        pacing_status = Arc::new(Value::clone(snap.status));
        let pacing = Arc::make_mut(&mut pacing_status);
        crate::dispatch_eval::overlay_pre_reset_burn_windows(pacing, &state);
        crate::runtime::overlay_persisted_pacing_modes(
            pacing,
            &Value::Null,
            Some(&state),
        );
        if matches!(res, Resource::Pacing | Resource::DashboardSnapshot | Resource::DispatchEvaluate) {
            pacing["burn_plan"] = crate::slot_refill_publisher::live::burn::published(
                store.state_dir(), pacing, snap.providers, &state, now,
            );
        }
        if matches!(res, Resource::Pacing | Resource::DashboardSnapshot) {
            crate::dispatch_eval::usage::overlay(pacing, snap.providers, &state, now);
        }
        pacing_snapshot = Snapshot {
            status: &pacing_status,
            providers: snap.providers,
        };
        &pacing_snapshot
    } else {
        snap
    };
    let ctx = DispatchContext {
        res, estop_store, head, rw, snap, token, t3_quota, token_economics, colab_budget_paths,
        now, verified_peer,
        services: RouteServices {
            host_memory, resource_telemetry, workload_balancer, environment, sessions, worktrees,
            harness, colab, toggles, dispatch_ledger, modular_choices, rag_policy, auto_policy,
            ad_hoc, custom_scripts, web_host, feature_requests, feature_request_dispatcher,
            design_docs, coach_lessons_path, clarify_backend, workspace_roots, live_services,
            tailscale_probe, standalone_cutover_paths, schedules, custom_providers, provider_eval,
            repo_updater, preview_sessions, event_bus,
            ..RouteServices::default()
        },
    };
    if let Some(response) = prompt_routes::respond(ctx) {
        return response;
    }
    let effective_daemon_dir = rw
        .map(|r| r.daemon_dir.as_path())
        .or_else(|| live_services.and_then(|s| s.daemon_dir.as_deref()));
    let panel_dir = || panels::state_dir(rw, live_services, modular_choices, rag_policy);
    if matches!(res, Resource::Approvals | Resource::ApprovalDecide(_)
        | Resource::RuntimeRequests | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::Bookmarks | Resource::Skills
        | Resource::UiTheme | Resource::RagTelemetry | Resource::TeamRoster | Resource::TeamInvite | Resource::TeamRole | Resource::GlassesHud) {
        return panels::respond(ctx, panel_dir());
    }
    if matches!(res, Resource::Blackboard | Resource::BlackboardAck) {
        return blackboard_routes::respond(res, head, panel_dir(), now.timestamp_millis(), event_bus);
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
        return route.respond(head, panel_dir(), now);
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
    let drift_store = || {
        provider_eval
            .map(|store| store.drift().clone())
            .or_else(|| {
                effective_daemon_dir
                    .or_else(|| custom_providers.map(CustomProviderStore::state_dir))
                    .map(crate::model_drift::ModelDriftStore::new)
            })
    };
    if let Resource::ModelDrift(route) = res {
        let drift = drift_store();
        return crate::model_drift::routes::respond(route, head, drift.as_ref(), now);
    }
    if matches!(res, Resource::ModelCatalog | Resource::ModelRefresh) {
        return crate::model_catalog_routes::respond(
            res == Resource::ModelRefresh,
            head.body,
            t3_quota,
            snap.providers,
            registry().as_ref(),
            drift_store().as_ref(),
            event_bus,
            now,
        );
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
        return respond_toggles(
            head, toggles, sessions, now, rw.map(|r| r.skill_dir.as_path()), snap.providers,
        );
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
            drift_store().as_ref(),
            event_bus,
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
    super::preflighted_data::respond(ctx, demo)
}
