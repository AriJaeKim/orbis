//! Map request paths to daemon resources.

use super::*;

pub(super) use lookup::resource;

// The route tools read every route from the lookup entry point up to the first column-0 closing
// brace. Keep all helpers indented inside this module, after the entry point, or their routes
// disappear from the contract and architecture checks.
mod lookup {
    use super::*;

    /// Exact paths win over item prefixes. The prefix groups are disjoint, so a prefix that
    /// matches without naming a resource cannot be picked up by a later group.
    pub(in crate::http) fn resource(path: &str) -> Option<Resource<'_>> {
        integration_routes(path)
            .or_else(|| approval_and_trace_routes(path))
            .or_else(|| console_paths(path))
            .or_else(|| fleet_paths(path))
            .or_else(|| work_paths(path))
            .or_else(|| thread_items(path))
            .or_else(|| delivery_and_pr_items(path))
            .or_else(|| record_items(path))
            .or_else(|| project_items(path))
            .or_else(|| schedule_items(path))
            .or_else(|| device_and_web_items(path))
    }

    /// Route families with their own parser, and the T3 bridge items.
    fn integration_routes(path: &str) -> Option<Resource<'_>> {
        if let Some(route) = crate::http::onboarding::OnboardingRoute::lookup(path) {
            return Some(Resource::Onboarding(route));
        }
        if let Some(route) = crate::updater_restart_routes::RestartRoute::from_path(path) {
            return Some(Resource::UpdaterRestart(route));
        }
        if let Some(route) = DesktopRoute::resolve(path) {
            return Some(Resource::Desktop(route));
        }
        // fw_contract::T3_ATTACHMENT. t3_attachments tests resolve the contract path through here.
        if let Some(id) = path.strip_prefix("/v1/integrations/t3/attachments/") {
            return Some(Resource::T3Attachment(id));
        }
        if let Some(rest) = path.strip_prefix("/v1/integrations/t3/threads/") {
            return Some(match rest.strip_suffix("/send") {
                Some(id) if !id.is_empty() && !id.contains('/') => Resource::T3Send(id),
                _ => Resource::T3Read(crate::t3_chat::Target::Thread(rest)),
            });
        }
        None
    }

    /// Approval, runtime-request and trace items.
    fn approval_and_trace_routes(path: &str) -> Option<Resource<'_>> {
        if let Some(id) = path.strip_prefix(crate::approval_inbox::APPROVAL_INBOX_PATH)
            .and_then(|s| s.strip_prefix('/')).and_then(|s| s.strip_suffix("/decide"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
        {
            return Some(Resource::ApprovalDecide(id));
        }
        if let Some(id) = path.strip_prefix(crate::approval_inbox::APPROVAL_INBOX_PATH)
            .and_then(|s| s.strip_prefix('/')).and_then(|s| s.strip_suffix("/respond"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
        {
            return Some(Resource::ApprovalRespond(id));
        }
        if let Some(id) = path.strip_prefix(crate::approval_inbox::APPROVAL_INBOX_PATH)
            .and_then(|s| s.strip_prefix('/')).and_then(|s| s.strip_suffix("/check"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
        {
            return Some(Resource::ApprovalCheck(id));
        }
        if let Some(id) = path.strip_prefix(crate::approval_inbox::RUNTIME_REQUESTS_PATH)
            .and_then(|s| s.strip_prefix('/')).and_then(|s| s.strip_suffix("/cancel"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
        {
            return Some(Resource::RuntimeRequestCancel(id));
        }
        if let Some(id) = path.strip_prefix(crate::approval_inbox::RUNTIME_REQUESTS_PATH)
            .and_then(|s| s.strip_prefix('/')).and_then(|s| s.strip_suffix("/consume"))
            .filter(|s| !s.is_empty() && !s.contains('/'))
        {
            return Some(Resource::RuntimeRequestConsume(id));
        }
        if let Some(id) = path.strip_prefix("/v1/traces/") {
            if id == "policy" {
                return Some(Resource::TracePolicy);
            }
            return Some(Resource::Trace(id));
        }
        None
    }

    /// Exact console, prompt, hook, workspace and RAG paths.
    fn console_paths(path: &str) -> Option<Resource<'_>> {
        match path {
            crate::approval_inbox::APPROVAL_INBOX_PATH => Some(Resource::Approvals),
            crate::approval_inbox::RUNTIME_REQUESTS_PATH => Some(Resource::RuntimeRequests),
            "/v1/skills" => Some(Resource::Skills),
            "/v1/backlog/bookmarks" => Some(Resource::Bookmarks),
            crate::ui_theme::UI_THEME_PATH => Some(Resource::UiTheme),
            "/v1/traces" => Some(Resource::Traces),
            "/v1/rag/telemetry" => Some(Resource::RagTelemetry),
            "/v1/team/roster" => Some(Resource::TeamRoster),
            "/v1/team/invite" => Some(Resource::TeamInvite),
            "/v1/team/role" => Some(Resource::TeamRole),
            "/v1/glasses/hud" => Some(Resource::GlassesHud),
            "/v1/integrations/t3/outputs" => Some(Resource::T3Read(crate::t3_chat::Target::Outputs)),
            EXPERIMENTS_PATH => Some(Resource::Experiments(ExperimentRoute::Collection)),
            EXPERIMENTS_SETTINGS_PATH => Some(Resource::Experiments(ExperimentRoute::Settings)),
            p if p.starts_with(EXPERIMENTS_ITEM_PREFIX) => {
                ExperimentRoute::item(p.strip_prefix(EXPERIMENTS_ITEM_PREFIX)?).map(Resource::Experiments)
            }
            "/v1/integrations/t3/threads" => Some(Resource::T3Threads),
            WEB_UI_INDEX_PATH => Some(Resource::WebUiIndex),
            APK_DOWNLOAD_PATH => Some(Resource::ApkDownload),
            APK_MANIFEST_PATH => Some(Resource::ApkManifest),
            HEALTHZ_PATH => Some(Resource::Healthz),
            V1_PROMPT_PATH => Some(Resource::WebPrompt),
            "/v1/local-llm/status" => Some(Resource::LocalLlmStatus),
            "/v1/local-llm/start" => Some(Resource::LocalLlmStart),
            "/v1/local-llm/stop" => Some(Resource::LocalLlmStop),
            "/v1/local-llm/config" => Some(Resource::LocalLlmConfig),
            V1_HOOK_MODULES_TOGGLE_PATH => Some(Resource::HooksToggle),
            API_HOOKS_CONFIG_PATH => Some(Resource::HooksConfig),
            API_HOOKS_CUSTOM_PATH => Some(Resource::HooksCustom),
            API_HOOKS_WRITE_SCAN_PATH => Some(Resource::HooksWriteScan),
            "/v1/token-efficiency/status" => Some(Resource::EfficiencyStatus),
            "/v1/token-efficiency/apply" => Some(Resource::EfficiencyApply),
            "/v1/token-efficiency/rollback" => Some(Resource::EfficiencyRollback),
            API_HOOKS_HEALTH_PATH => Some(Resource::HooksHealth),
            API_HOOKS_REPAIR_PATH => Some(Resource::HooksRepair),
            crate::attachments_routes::V1_ATTACHMENTS_PATH => Some(Resource::Attachments),
            crate::attachments_routes::V1_TRANSCRIBE_PATH => Some(Resource::Transcribe),
            crate::clarify::CLARIFY_PATH => Some(Resource::Clarify),
            V1_PROMPT_HISTORY_PATH => Some(Resource::PromptHistory),
            V1_PROMPT_TRACE_PATH => Some(Resource::PromptTrace),
            "/v1/prompt/budget" => Some(Resource::PromptBudget),
            "/v1/schedules/blueprints" => Some(Resource::ScheduleBlueprints),
            "/v1/schedules/incidents" => Some(Resource::ScheduleIncidents),
            V1_TURNS_EVENTS_PATH => Some(Resource::TurnEvents),
            V1_TURNS_SETTLEMENT_PATH => Some(Resource::TurnSettlement),
            V1_PROMPT_STEER_PATH => Some(Resource::PromptSteer),
            V1_THREAD_OUTPUT_PATH => Some(Resource::ThreadOutput),
            "/v1/file-policy" => Some(Resource::FilePolicy),
            "/v1/file-policy/check" => Some(Resource::FileCheck),
            "/v1/file-policy/session" => Some(Resource::FileSession),
            crate::workspace_routes::WORKSPACE_TREE_PATH => Some(Resource::WorkspaceTree),
            "/v1/media/probe" => Some(Resource::MediaProbe),
            "/v1/media/local" => Some(Resource::LocalMedia),
            crate::workspace_routes::WORKSPACE_FILE_PATH => Some(Resource::WorkspaceFile),
            crate::workspace_routes::WORKSPACE_GIT_PATH => Some(Resource::WorkspaceGit),
            crate::live_routes::LIVE_PATH => Some(Resource::Live),
            crate::live_routes::fleet_threads::PATH => Some(Resource::FleetThreads),
            crate::live_routes::FLEET_PEERS_PATH => Some(Resource::FleetPeers),
            crate::live_routes::PROVIDERS_TEST_PATH => Some(Resource::ProvidersTest),
            crate::live_routes::PROVIDERS_SCRIPT_PATH => Some(Resource::ProvidersScript),
            crate::live_routes::RAG_CONTENTS_PATH => Some(Resource::RagContents),
            crate::live_routes::RAG_PROBE_PATH => Some(Resource::RagProbe),
            crate::thread_rag::RAG_THREADS_SEARCH_PATH => Some(Resource::RagThreadsSearch),
            "/v1/rag/document" => Some(Resource::RagDocument),
            "/v1/rag/query" => Some(Resource::RagQuery),
            "/v1/rag/sync" => Some(Resource::RagSync),
            "/v1/rag/sync/config" => Some(Resource::RagSyncConfig),
            "/v1/rag/rebuild" => Some(Resource::RagRebuild),
            "/v1/rag/collections" => Some(Resource::RagCollections),
            RAG_ENGINE_PATH => Some(Resource::RagEngine),
            DYNAMIC_RAG_POLICY_PATH => Some(Resource::RagPolicy),
            "/v1/cores/verify" => Some(Resource::CoreVerify),
            p if crate::cores::suffix(p).is_some() => Some(Resource::Cores),
            crate::grants::PATH => Some(Resource::Grants),
            crate::agent_rules::PATH => Some(Resource::AgentRules),
            crate::x_watch::PATH => Some(Resource::XWatch),
            _ => None,
        }
    }

    /// Exact loop, provider, model, pack, Colab and updater paths.
    fn fleet_paths(path: &str) -> Option<Resource<'_>> {
        match path {
            LOOPS_CATALOG_PATH => Some(Resource::LoopsCatalog),
            LOOPS_TOGGLE_PATH => Some(Resource::LoopsToggle),
            AUTO_POLICY_PATH => Some(Resource::AutoPolicy),
            AUTO_CLASSIFY_PATH => Some(Resource::AutoClassify),
            ADHOC_THREADS_PATH => Some(Resource::AdHocThreads),
            CUSTOM_SCRIPTS_PATH => Some(Resource::CustomScripts),
            CUSTOM_SCRIPTS_CONFIG_PATH => Some(Resource::CustomScriptsConfig),
            PROVIDER_CAPABILITIES_PATH => Some(Resource::ProviderCapabilities),
            PROVIDER_EVAL_PATH => Some(Resource::ProviderEval),
            PROVIDER_OUTCOME_PATH => Some(Resource::ProviderOutcome),
            crate::model_drift::MODEL_DRIFT_PATH => Some(Resource::ModelDrift(
                crate::model_drift::routes::DriftRoute::View,
            )),
            crate::model_drift::MODEL_DRIFT_OUTCOME_PATH => Some(Resource::ModelDrift(
                crate::model_drift::routes::DriftRoute::Outcome,
            )),
            crate::model_drift::MODEL_DRIFT_CONFIG_PATH => Some(Resource::ModelDrift(
                crate::model_drift::routes::DriftRoute::Config,
            )),
            crate::model_drift::MODEL_DRIFT_CATALOG_PATH => Some(Resource::ModelDrift(
                crate::model_drift::routes::DriftRoute::Catalog,
            )),
            crate::model_drift::MODEL_DRIFT_CATALOG_ACK_PATH => Some(Resource::ModelDrift(
                crate::model_drift::routes::DriftRoute::CatalogAck,
            )),
            crate::export_import_routes::EXPORT_CONFIGS_MD_PATH => Some(Resource::ExportConfigsMd),
            crate::export_import_routes::EXPORT_INFO_PATH => Some(Resource::ExportInfo),
            crate::export_import_routes::IMPORT_SERVICE_PATH => Some(Resource::ImportService),
            "/v1/diagnostics/binaries" => Some(Resource::DiagnosticsBinaries),
            crate::export_import_routes::DIAGNOSTICS_EXPORT_PATH => Some(Resource::DiagnosticsExport),
            "/v1/capabilities" => Some(Resource::Capabilities),
            "/v1/push/register" => Some(Resource::PushRegister),
            "/v1/push/unregister" => Some(Resource::PushUnregister),
            "/v1/estop" => Some(Resource::Estop),
            "/v1/health" => Some(Resource::Health),
            "/v1/cutover/readiness" => Some(Resource::CutoverReadiness),
            "/v1/cutover/safe-console-check" => Some(Resource::SafeConsoleCheck),
            "/v1/status" => Some(Resource::Status),
            "/v1/pacing" => Some(Resource::Pacing),
            "/v1/providers" => Some(Resource::Providers),
            TOGGLES_PATH => Some(Resource::Toggles),
            crate::mcp_manager::COLLECTION => Some(Resource::McpConfigs),
            crate::mcp_manager::SERVERS => Some(Resource::McpServers),
            "/v1/providers/codex-api" => Some(Resource::CodexApiSettings),
            "/v1/providers/pacing-mode" => Some(Resource::ProviderPacingMode),
            "/v1/providers/auth" => Some(Resource::ProviderAuth),
            _ if path.starts_with(crate::review_process_routes::ROOT) => {
                crate::review_process_routes::Target::parse(path).map(Resource::ReviewProcess)
            }
            "/v1/packs" => Some(Resource::Packs),
            _ if path.starts_with("/v1/packs/") => {
                let rest = path.strip_prefix("/v1/packs/")?;
                let (id, action) = rest.split_once('/').map_or((rest, None), |(id, a)| (id, Some(a)));
                let resource = match action {
                    None => Resource::Pack(id),
                    Some("export") => Resource::PackExport(id),
                    Some("waivers") => Resource::PackWaivers(id),
                    Some(_) => return None,
                };
                crate::packs::valid_id(id).then_some(resource)
            }
            "/v1/pack-removals" => Some(Resource::PackRemovals),
            _ if path.starts_with("/v1/pack-removals/") => {
                let id = path.strip_prefix("/v1/pack-removals/")?;
                crate::packs::valid_id(id).then_some(Resource::PackRemoval(id))
            }
            "/v1/harnesses" => Some(Resource::CustomHarnesses),
            "/v1/models/registry" => Some(Resource::ModelRegistry),
            "/v1/models/probe" | "/v1/models/registry/probe" => Some(Resource::RegistryProbe),
            p if p.starts_with("/v1/models/registry/") => Some(Resource::RegistryItem),
            CUSTOM_PROVIDERS_PATH => Some(Resource::CustomProviders),
            PROVIDER_INGEST_PATH => Some(Resource::ProviderIngest),
            "/v1/dashboard" | "/v1/dashboard/snapshot" => Some(Resource::DashboardSnapshot),
            "/v1/ready" => Some(Resource::Ready),
            "/v1/integrations/t3" => Some(Resource::IntegrationStatus),
            "/v1/integrations/t3/quota-source" => Some(Resource::T3Quota),
            "/v1/colab/pacing" => Some(Resource::ColabPacing),
            crate::regression::REGRESSION_SUMMARY_PATH => Some(Resource::RegressionSummary),
            COLAB_STATUS_PATH | crate::colab_routes::COLAB_PROBE_PATH => Some(Resource::ColabStatus),
            COLAB_START_PATH => Some(Resource::ColabStart),
            COLAB_STOP_PATH => Some(Resource::ColabStop),
            COLAB_CLEAR_LOCK_PATH => Some(Resource::ColabClearLock),
            COLAB_SETTINGS_PATH => Some(Resource::ColabSettings),
            UPDATER_STATUS_PATH => Some(Resource::UpdaterStatus),
            UPDATER_CHECK_PATH => Some(Resource::UpdaterCheck),
            UPDATER_REMOVE_PATH => Some(Resource::UpdaterRemove),
            UPDATER_RESTORE_PATH => Some(Resource::UpdaterRestore),
            crate::analytics_routes::ANALYTICS_SCORECARD_PATH => Some(Resource::AnalyticsScorecard),
            crate::analytics_routes::ANALYTICS_EXPORT_PATH => Some(Resource::AnalyticsExport),
            crate::analytics_routes::ANALYTICS_WEEKLY_DIGEST_PATH => Some(Resource::AnalyticsWeeklyDigest),
            _ => None,
        }
    }

    /// Exact peer, coach, dispatch, preview, schedule, thread and backlog paths.
    fn work_paths(path: &str) -> Option<Resource<'_>> {
        match path {
            "/v1/token-economics" => Some(Resource::TokenEconomics),
            "/v1/telemetry/resources" => Some(Resource::TelemetryResources),
            "/v1/peers/estop" => Some(Resource::PeerEstop),
            "/v1/peers" => Some(Resource::Peers),
            "/v1/peers/identity" => Some(Resource::PeerIdentity),
            "/v1/peers/identity/host" => Some(Resource::PeerIdentityHost),
            "/v1/peers/identity/pin" => Some(Resource::PeerIdentityPin),
            "/v1/peers/identity/rotate" => Some(Resource::PeerIdentityRotate),
            "/v1/peers/identity/revoke" => Some(Resource::PeerIdentityRevoke),
            "/v1/delegation/balance" => Some(Resource::DelegationBalance),
            "/v1/slot-refill/pools" => Some(Resource::SlotRefillPools),
            "/v1/delegation/balance/policy" => Some(Resource::DelegationBalancePolicy),
            fw_contract::DOCTOR => Some(Resource::Doctor),
            crate::tailscale::TAILSCALE_STATUS_PATH => Some(Resource::TailscaleStatus),
            crate::standalone_cutover_route::STANDALONE_CUTOVER_PATH => Some(Resource::StandaloneCutover),
            COACH_LESSONS_PATH => Some(Resource::CoachLessons),
            COACH_LESSONS_PROPOSE_PATH => Some(Resource::CoachLessonsPropose),
            "/v1/coach/tick" => Some(Resource::CoachTick),
            COACH_LESSONS_VERIFY_PATH => Some(Resource::CoachLessonsVerify),
            "/v1/license" => Some(Resource::License),
            LICENSE_IMPORT_PATH => Some(Resource::LicenseImport),
            crate::model_catalog_routes::MODEL_CATALOG_PATH | "/v1/models" => {
                Some(Resource::ModelCatalog)
            }
            crate::model_catalog_routes::MODEL_REFRESH_PATH => Some(Resource::ModelRefresh),
            "/v1/dispatch/t3" => Some(Resource::DispatchT3),
            "/v1/dispatch/evaluate" => Some(Resource::DispatchEvaluate),
            DISPATCH_LEDGER_PATH => Some(Resource::DispatchLedger),
            SECRETS_REQUEST_PATH => Some(Resource::SecretsRequest),
            SECRETS_PENDING_PATH => Some(Resource::SecretsPending),
            DEVICES_PATH => Some(Resource::Devices),
            PREVIEW_STATUS_PATH => Some(Resource::PreviewStatus),
            PREVIEW_OPEN_PATH => Some(Resource::PreviewOpen),
            PREVIEW_SCREENSHOT_PATH => Some(Resource::PreviewScreenshot),
            PREVIEW_SNAPSHOT_PATH => Some(Resource::PreviewSnapshot),
            PREVIEW_FETCH_PATH => Some(Resource::PreviewFetch),
            "/v1/preview/html/prepare" => Some(Resource::PreviewHtmlPrepare),
            PREVIEW_HTML_VALIDATE_PATH => Some(Resource::PreviewHtmlValidate),
            SCHEDULE_PREVIEW_PATH => Some(Resource::SchedulePreview),
            "/v1/wake/status" => Some(Resource::WakeStatus),
            "/v1/wake/poll" => Some(Resource::WakePoll),
            "/v1/wake/delivery" => Some(Resource::WakeDelivery),
            "/v1/wake/inbox" => Some(Resource::WakeInbox),
            "/v1/messages" => Some(Resource::Messages),
            "/v1/prs/settings" => Some(Resource::PrWatchSettings),
            "/v1/prs" => Some(Resource::PrWatches),
            "/v1/prs/watch" => Some(Resource::PrWatchCreate),
            "/v1/prs/links" => Some(Resource::PrLinkCreate),
            "/v1/merge-train/plan" => Some(Resource::MergeTrainPlan),
            "/v1/merge-train/build" => Some(Resource::MergeTrainBuild),
            SCHEDULES_PATH => Some(Resource::Schedules),
            HOOK_TIMERS_PATH => Some(Resource::HookTimers),
            "/v1/sync/stream" => Some(Resource::SyncStream),
            crate::sse::SSE_STREAM_PATH => Some(Resource::EventsStream),
            HARNESS_PROMPT_PATH => Some(Resource::HarnessPrompt),
            "/v1/context-policy" => Some(Resource::ContextPolicy),
            "/v1/projects" => Some(Resource::Projects),
            "/v1/threads" => Some(Resource::Threads),
            "/v1/delegates" => Some(Resource::Delegates),
            "/v1/verify" => Some(Resource::Verify),
            "/v1/reviews" => Some(Resource::Reviews),
            "/v1/hygiene/status" => Some(Resource::HygieneStatus),
            "/v1/hygiene/run" => Some(Resource::HygieneRun),
            "/v1/hygiene/config" => Some(Resource::HygieneConfig),
            "/v1/worktrees/prune" => Some(Resource::WorktreePrune),
            "/v1/worktrees" => Some(Resource::Worktrees),
            "/v1/feature-requests" => Some(Resource::FeatureRequests),
            "/v1/blackboard" => Some(Resource::Blackboard),
            "/v1/blackboard/ack" => Some(Resource::BlackboardAck),
            "/v1/backlog" => Some(Resource::Backlog),
            "/v1/backlog/status-summary" => Some(Resource::BacklogSummary),
            // These writes share the close route's POST-only policy and body limit.
            "/v1/backlog/propose" => Some(Resource::BacklogClose),
            _ if path.strip_prefix("/v1/backlog/").and_then(|s| s.strip_suffix("/close"))
                .is_some_and(|id| !id.is_empty() && !id.contains('/')) => Some(Resource::BacklogClose),
            _ if path.strip_prefix("/v1/backlog/").and_then(|s| s.strip_suffix("/promote"))
                .is_some_and(|id| !id.is_empty() && !id.contains('/')) => Some(Resource::BacklogClose),
            _ if path.strip_prefix("/v1/backlog/").and_then(|s| s.strip_suffix("/dismiss"))
                .is_some_and(|id| !id.is_empty() && !id.contains('/')) => Some(Resource::BacklogClose),
            _ if crate::backlog::is_lease_path(path) => Some(Resource::BacklogLease),
            _ => None,
        }
    }

    /// MCP server, thread and delegate items.
    fn thread_items(path: &str) -> Option<Resource<'_>> {
        if let Some(name) = path.strip_prefix(crate::mcp_manager::SERVER_PREFIX) {
            return Some(Resource::McpServer(name));
        }
        if let Some(rest) = path.strip_prefix("/v1/threads/") {
            if rest == "import-handoff" {
                return Some(Resource::ImportHandoff);
            }
            if let Some(id) = rest.strip_suffix("/handoff") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadHandoff(id));
            }
            if let Some(id) = rest.strip_suffix("/profile") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadProfile(id));
            }
            if let Some(id) = rest.strip_suffix("/health") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadHealth(id));
            }
            if let Some(id) = rest.strip_suffix("/bookmark") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadBookmark(id));
            }
            if let Some(id) = rest.strip_suffix("/context") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadContext(id));
            }
            if let Some(id) = rest.strip_suffix("/restore") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadRestore(id));
            }
            if let Some(id) = rest.strip_suffix("/lifecycle/evaluate") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadLifecycle(id));
            }
            if let Some(id) = rest.strip_suffix("/clear") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadClear(id));
            }
            if let Some(id) = rest.strip_suffix("/archive") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadArchive(id));
            }
            if let Some(id) = rest.strip_suffix("/interrupt") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadInterrupt(id));
            }
            if let Some(id) = rest.strip_suffix("/tail") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::ThreadTail(id));
            }
            if let Some(id) = rest.strip_suffix("/messages") {
                if !id.is_empty() && !id.contains('/') {
                    return Some(Resource::ThreadMessages(id));
                }
                return None;
            }
            if !rest.is_empty() && !rest.contains('/') {
                return Some(Resource::Thread(rest));
            }
            return None;
        }
        if let Some(rest) = path.strip_prefix("/v1/delegates/") {
            if let Some(id) = rest.strip_suffix("/logs") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::DelegateLogs(id));
            }
            if let Some(id) = rest.strip_suffix("/cancel") {
                if !id.is_empty() && !id.contains('/') {
                    return Some(Resource::DelegateCancel(id));
                }
                return None;
            }
            if !rest.is_empty() && !rest.contains('/') {
                return Some(Resource::Delegate(rest));
            }
            return None;
        }
        None
    }

    /// Delivery, message and pull-request items.
    fn delivery_and_pr_items(path: &str) -> Option<Resource<'_>> {
        if let Some(route) = misc_routes::DeliveryRoute::parse(path) {
            return Some(Resource::Deliveries(route));
        }
        if let Some(rest) = path.strip_prefix("/v1/messages/") {
            if let Some(id) = rest.strip_suffix("/ack") {
                return (!id.is_empty() && !id.contains('/')).then_some(Resource::MessageAck(id));
            }
            return None;
        }
        if let Some(id) = path.strip_prefix("/v1/prs/watch/") {
            return (!id.is_empty() && !id.contains('/')).then_some(Resource::PrUnwatch(id));
        }
        if let Some(id) = path.strip_prefix("/v1/prs/links/") {
            return (!id.is_empty() && !id.contains('/')).then_some(Resource::PrUnlink(id));
        }
        if let Some(rest) = path.strip_prefix("/v1/prs/") {
            if let Some(id) = rest.strip_suffix("/ci-logs") {
                return (!id.is_empty() && !id.contains('/')).then_some(Resource::PrCiLogs(id));
            }
            if let Some(id) = rest.strip_suffix("/ci-rerun") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::PrCiRerun(id));
            }
            if let Some(id) = rest.strip_suffix("/ci-heal/verify") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::PrCiHealVerify(id));
            }
            if let Some(id) = rest.strip_suffix("/ci-heal/record-failure") {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::PrCiHealRecordFailure(id));
            }
            return None;
        }
        None
    }

    /// Provider, review, feature-request, ad-hoc thread, secret, script and worktree items.
    fn record_items(path: &str) -> Option<Resource<'_>> {
        if let Some(id) = path.strip_prefix(CUSTOM_PROVIDER_ITEM_PREFIX) {
            return (!id.is_empty() && !id.contains('/')).then_some(Resource::CustomProvider(id));
        }
        if let Some(id) = path.strip_prefix("/v1/reviews/") {
            return (!id.is_empty() && !id.contains('/')).then_some(Resource::Review(id));
        }
        if let Some(id) = path.strip_prefix("/v1/feature-requests/") {
            return (!id.is_empty() && !id.contains('/'))
                .then_some(Resource::FeatureRequest(id));
        }
        if let Some(id) = path.strip_prefix(ADHOC_THREAD_ITEM_PREFIX) {
            return (!id.is_empty() && !id.contains('/'))
                .then_some(Resource::AdHocThread(id));
        }
        if let Some(rest) = path.strip_prefix(SECRETS_ITEM_PREFIX) {
            if let Some(id) = rest.strip_suffix(SECRETS_SUBMIT_SUFFIX) {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::SecretsSubmit(id));
            }
            if let Some(id) = rest.strip_suffix(SECRETS_CANCEL_SUFFIX) {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::SecretsCancel(id));
            }
            if let Some(id) = rest.strip_suffix(SECRETS_CONSUME_SUFFIX) {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::SecretsConsume(id));
            }
            return None;
        }
        if let Some(rest) = path.strip_prefix(CUSTOM_SCRIPTS_ITEM_PREFIX) {
            if let Some(id) = rest.strip_suffix(CUSTOM_SCRIPTS_RUN_SUFFIX) {
                return (!id.is_empty() && !id.contains('/'))
                    .then_some(Resource::CustomScriptRun(id));
            }
            return (!rest.is_empty() && !rest.contains('/'))
                .then_some(Resource::CustomScript(rest));
        }
        if let Some(rest) = path.strip_prefix("/v1/worktrees/") {
            if let Some(id) = rest.strip_suffix("/diff") {
                if !id.is_empty() && !id.contains('/') {
                    return Some(Resource::WorktreeDiff(id));
                }
                return None;
            }
            if !rest.is_empty() && !rest.contains('/') {
                return Some(Resource::Worktree(rest));
            }
            return None;
        }
        None
    }

    /// Memory-file and project items.
    fn project_items(path: &str) -> Option<Resource<'_>> {
        if path == "/v1/memory-files" {
            return Some(Resource::MemoryFiles);
        }
        if let Some(slot_key) = path.strip_prefix("/v1/memory-files/") {
            if !slot_key.is_empty() && !slot_key.contains('/') {
                return Some(Resource::MemoryFile(slot_key));
            }
            return None;
        }
        if let Some(rest) = path.strip_prefix(PROJECTS_PREFIX) {
            if let Some((project_id, id)) = rest.split_once("/memory/")
                && !project_id.is_empty() && !project_id.contains('/')
                && !id.is_empty() && !id.contains('/')
            {
                return Some(Resource::ProjectMemory(project_id, id));
            }
            if let Some(project_id) = rest.strip_suffix("/memory")
                && !project_id.is_empty() && !project_id.contains('/')
            {
                return Some(Resource::ProjectMemories(project_id));
            }
            if let Some(id) = rest.strip_suffix("/rules")
                && !id.is_empty()
                && !id.contains('/')
            {
                return Some(Resource::ProjectRules(id));
            }
            if let Some(id) = rest.strip_suffix(DESIGN_DOC_SUFFIX)
                && !id.is_empty()
                && !id.contains('/')
            {
                return Some(Resource::ProjectDesignDoc(id));
            }
            if !rest.is_empty() && !rest.contains('/') {
                return Some(Resource::Project(rest));
            }
            return None;
        }
        None
    }

    /// Schedule blueprints, incidents, runs and hook timers.
    fn schedule_items(path: &str) -> Option<Resource<'_>> {
        if let Some(rest) = path.strip_prefix("/v1/schedules/blueprints/") {
            let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
            if let Some(id) = rest.strip_suffix("/instantiate") {
                return single_segment(id).then_some(Resource::ScheduleBlueprintInstantiate(id));
            }
            return single_segment(rest).then_some(Resource::ScheduleBlueprint(rest));
        }
        if let Some(id) = path.strip_prefix("/v1/schedules/incidents/") {
            let raw = id;
            let id = raw.parse::<i64>().ok()?;
            return (id > 0 && raw == id.to_string()).then_some(Resource::ScheduleIncident(id));
        }
        // The preview route matched above, so preview is never parsed as an id.
        if let Some(rest) = path.strip_prefix(SCHEDULE_ITEM_PREFIX) {
            let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
            if let Some(path) = rest.strip_suffix("/artifact") {
                let (id, raw) = path.split_once("/runs/")?;
                crate::threads::validate_id(id).ok()?;
                let number = raw.parse::<u64>().ok()?;
                return (number > 0 && raw == number.to_string())
                    .then_some(Resource::ScheduleArtifact(id, number));
            }
            if let Some(id) = rest.strip_suffix(SCHEDULE_RUN_SUFFIX) {
                return single_segment(id).then_some(Resource::ScheduleRun(id));
            }
            if let Some(id) = rest.strip_suffix(SCHEDULE_NOTEPAD_SUFFIX) {
                return single_segment(id).then_some(Resource::ScheduleNotepad(id));
            }
            return single_segment(rest).then_some(Resource::Schedule(rest));
        }
        if let Some(rest) = path.strip_prefix(HOOK_TIMER_ITEM_PREFIX) {
            let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
            if let Some(id) = rest.strip_suffix(HOOK_TIMER_RUN_SUFFIX) {
                return single_segment(id).then_some(Resource::HookTimerRun(id));
            }
            if let Some(id) = rest.strip_suffix(HOOK_TIMER_LOGS_SUFFIX) {
                return single_segment(id).then_some(Resource::HookTimerLogs(id));
            }
            return single_segment(rest).then_some(Resource::HookTimer(rest));
        }
        None
    }

    /// Device actions and static web delivery.
    fn device_and_web_items(path: &str) -> Option<Resource<'_>> {
        if let Some(rest) = path.strip_prefix(DEVICES_ITEM_PREFIX) {
            let single_segment = |id: &str| !id.is_empty() && !id.contains('/');
            if let Some(id) = rest.strip_suffix(DEVICE_SCREENSHOT_SUFFIX) {
                return single_segment(id).then_some(Resource::DeviceScreenshot(id));
            }
            if let Some(id) = rest.strip_suffix(DEVICE_ACTION_SUFFIX) {
                return single_segment(id).then_some(Resource::DeviceAction(id));
            }
            return None;
        }
        if let Some(filename) = path.strip_prefix(APK_DOWNLOAD_PREFIX) {
            return (!filename.is_empty()
                && !filename.contains('/')
                && !filename.contains('\\'))
            .then_some(Resource::ApkDownloadNamed(filename));
        }
        if let Some(asset_rel) = path.strip_prefix(WEB_UI_ASSETS_PREFIX) {
            return (!asset_rel.is_empty()).then_some(Resource::WebUiAsset(asset_rel));
        }
        if let Some(name) = path.strip_prefix(WEB_UI_VENDOR_THREE_PREFIX) {
            return (!name.is_empty()).then_some(Resource::WebUiVendorThree(name));
        }
        None
    }
}
