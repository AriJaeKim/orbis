//! Allowed methods and request body limits by resource.

use super::*;

pub(super) fn allowed_methods(res: Resource<'_>) -> &'static str {
    match res {
        Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_)
        | Resource::ApprovalDecide(_) | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::TeamInvite | Resource::TeamRole => "POST",
        Resource::RuntimeRequests => "GET, HEAD, POST",
        Resource::Bookmarks | Resource::Skills => "GET, HEAD, PUT",
        Resource::SyncStream => "GET",
        Resource::UiTheme => "GET, HEAD, PATCH",
        Resource::Traces => "GET, HEAD, DELETE",
        Resource::Trace(_) => "GET, HEAD",
        Resource::TracePolicy => "GET, HEAD, PUT",
        Resource::Approvals | Resource::RagTelemetry | Resource::TeamRoster | Resource::GlassesHud => ALLOW,
        Resource::HooksHealth | Resource::EfficiencyStatus => ALLOW,
        Resource::HooksRepair
            | Resource::EfficiencyApply | Resource::EfficiencyRollback => "POST",
        Resource::Peers => "GET, POST",
        Resource::PeerIdentity => "GET",
        Resource::PushRegister | Resource::PushUnregister => "POST",
        Resource::PeerEstop | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke => "POST",
        Resource::DelegationBalancePolicy => "PUT",
        Resource::Health
        | Resource::Capabilities
        | Resource::Status
        | Resource::Pacing
        | Resource::Providers
        | Resource::DashboardSnapshot
        | Resource::Ready
        | Resource::T3Quota
        | Resource::IntegrationStatus
        | Resource::ColabPacing
        | Resource::RegressionSummary
        | Resource::ColabStatus
        | Resource::TokenEconomics
        | Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
        | Resource::TelemetryResources
        | Resource::DelegationBalance
        | Resource::SlotRefillPools
        | Resource::TailscaleStatus
        | Resource::Doctor
        | Resource::DiagnosticsBinaries
        | Resource::StandaloneCutover
        | Resource::CoachLessons
        | Resource::ModelCatalog
        | Resource::License
        | Resource::CutoverReadiness
        | Resource::ProviderAuth
        | Resource::EventsStream
        | Resource::Delegate(_)
        | Resource::DelegateLogs(_)
        | Resource::WorktreeDiff(_)
        | Resource::WebUiIndex
        | Resource::WebUiSpaFallback
        | Resource::WebUiAsset(_)
        | Resource::WebUiVendorThree(_)
        | Resource::ApkDownload
        | Resource::ApkDownloadNamed(_)
        | Resource::ApkManifest
        | Resource::Healthz
        | Resource::PromptHistory
        | Resource::PromptTrace
        | Resource::PromptBudget
        | Resource::TurnEvents
        | Resource::TurnSettlement
        | Resource::ThreadOutput
        | Resource::ThreadTail(_)
        | Resource::ThreadHealth(_)
        | Resource::LocalLlmStatus
        | Resource::WorkspaceTree
        | Resource::LocalMedia | Resource::MediaProbe
        | Resource::T3Attachment(_)
        | Resource::WorkspaceFile
        | Resource::WorkspaceGit
        | Resource::Live
        | Resource::FleetPeers | Resource::FleetThreads
        | Resource::RagContents
        | Resource::RagProbe
        | Resource::LoopsCatalog
        | Resource::ProviderCapabilities
        | Resource::UpdaterStatus
        | Resource::SecretsPending
        | Resource::Devices
        | Resource::BacklogSummary | Resource::PreviewStatus => ALLOW,
        Resource::Threads
        | Resource::Delegates
        | Resource::RagThreadsSearch
        | Resource::RagQuery
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::Worktrees => "GET, HEAD, POST",
        Resource::HygieneStatus => ALLOW,
        Resource::HygieneRun => "POST",
        Resource::HygieneConfig => "PATCH",
        Resource::WorktreePrune => "POST",
        Resource::Blackboard | Resource::Backlog | Resource::FeatureRequests => "GET, HEAD, POST",
        Resource::AdHocThreads => "GET, HEAD, POST",
        Resource::ThreadProfile(_) => "GET, HEAD, PATCH",
        Resource::ThreadBookmark(_) => "GET, HEAD, POST",
        Resource::Thread(_) => "GET, HEAD, PATCH, DELETE",
        Resource::AdHocThread(_) => "GET, HEAD, DELETE",
        Resource::CustomScripts => "GET, HEAD, POST",
        Resource::CustomScriptsConfig => "GET, HEAD, PUT",
        Resource::CustomScript(_) => "GET, HEAD, PUT, PATCH, DELETE",
        Resource::CustomScriptRun(_) => "POST",
        Resource::CoreVerify => "POST",
        Resource::Cores => "GET, POST, PATCH, DELETE",
        Resource::Packs | Resource::PackRemovals => "GET, POST",
        Resource::Pack(_) => "PUT, DELETE",
        Resource::PackExport(_) => "POST",
        Resource::PackWaivers(_) => "PUT",
        Resource::PackRemoval(_) => "DELETE",
        Resource::ReviewProcess(target) => target.allowed_methods(),
        Resource::Experiments(route) => route.allow(),
        Resource::CustomHarnesses => "GET, POST, DELETE",
        Resource::ModelRegistry => "GET, HEAD, POST",
        Resource::RegistryItem => "PUT, DELETE",
        Resource::RegistryProbe => "POST",
        Resource::CustomProviders => "GET, HEAD, POST",
        Resource::CustomProvider(_) => "DELETE",
        Resource::ProviderIngest => "POST",
        Resource::PromptSteer => "GET, HEAD, POST",
        Resource::Toggles => "GET, HEAD, POST, PATCH",
        Resource::LocalLlmConfig => "PUT",
        Resource::McpConfigs => "GET",
        Resource::McpServers => "POST",
        Resource::McpServer(_) => "PATCH, DELETE",
        Resource::DispatchLedger => DISPATCH_LEDGER_ALLOW,
        Resource::FilePolicy => "GET, POST",
        Resource::FileSession => "GET",
        Resource::FileCheck
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::BacklogClose | Resource::BlackboardAck | Resource::BacklogLease | Resource::RagDocument | Resource::RagSyncConfig => "POST",
        Resource::RagPolicy => "GET, HEAD, PUT, POST",
        Resource::ContextPolicy | Resource::AutoPolicy | Resource::Grants | Resource::AgentRules => {
            "GET, HEAD, PUT"
        }
        Resource::ThreadMessages(_)
        | Resource::LicenseImport
        | Resource::ThreadHandoff(_)
        | Resource::ImportHandoff
        | Resource::ThreadClear(_)
        | Resource::ThreadLifecycle(_)
        | Resource::ThreadRestore(_) | Resource::ThreadContext(_)
        | Resource::ThreadArchive(_)
        | Resource::ThreadInterrupt(_)
        | Resource::DelegateCancel(_)
        | Resource::Verify
        | Resource::Reviews
        | Resource::ModelRefresh
        | Resource::DispatchEvaluate
        | Resource::DispatchT3
        | Resource::SafeConsoleCheck
        | Resource::SchedulePreview
        | Resource::HarnessPrompt
        | Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::WebPrompt
        | Resource::HooksToggle
        | Resource::LocalLlmStart
        | Resource::LocalLlmStop
        | Resource::HooksConfig
        | Resource::Clarify
        | Resource::Attachments
        | Resource::Transcribe
        | Resource::ProvidersTest
        | Resource::ProvidersScript
        | Resource::ExportConfigsMd
        | Resource::ExportInfo
        | Resource::ImportService
        | Resource::DiagnosticsExport
        | Resource::LoopsToggle
        | Resource::AutoClassify
        | Resource::ProviderEval
        | Resource::ProviderOutcome
        | Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::UpdaterRestart(_)
        | Resource::CoachLessonsPropose
        | Resource::CoachTick
        | Resource::CoachLessonsVerify
        | Resource::SecretsRequest
        | Resource::SecretsSubmit(_)
        | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_)
        | Resource::DeviceScreenshot(_)
        | Resource::DeviceAction(_)
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewSnapshot
        | Resource::PreviewFetch
        | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare => "POST",
        Resource::ColabSettings => "PATCH",
        Resource::ModelDrift(route) => route.allow(),
        Resource::Onboarding(route) => route.allow(),
        Resource::FeatureRequest(_) => "PATCH, DELETE",
        Resource::Review(_) => "GET",
        Resource::Worktree(_) => "DELETE",
        Resource::Projects => "GET, HEAD, POST",
        Resource::ProjectMemories(_) => "GET, HEAD, POST",
        Resource::ProjectMemory(_, _) => "PATCH, DELETE",
        Resource::ProjectRules(_) => "GET, HEAD",
        Resource::Project(_) => "GET, HEAD, PATCH, DELETE",
        Resource::ProjectDesignDoc(_) => DESIGN_DOC_ALLOW,
        Resource::MemoryFiles => MEMORY_LIST_ALLOW,
        Resource::MemoryFile(_) => MEMORY_SLOT_ALLOW,
        Resource::Estop => "GET, HEAD, POST, DELETE",
        Resource::WakeStatus => "GET, HEAD",
        Resource::WakePoll | Resource::WakeDelivery => "POST",
        Resource::T3Read(_) => ALLOW,
        Resource::T3Send(_) => "POST",
        Resource::T3Threads | Resource::Schedules | Resource::ScheduleBlueprints => "GET, HEAD, POST",
        Resource::Schedule(_) => "GET, HEAD, PATCH, DELETE",
        Resource::ScheduleRun(_) | Resource::ScheduleBlueprintInstantiate(_) => "POST",
        Resource::ScheduleBlueprint(_) => "PUT, DELETE",
        Resource::ScheduleNotepad(_) => "GET, HEAD, PUT, DELETE",
        Resource::ScheduleIncidents => ALLOW,
        Resource::ScheduleIncident(_) => "PATCH",
        Resource::Desktop(route) => route.methods(),
        Resource::HookTimers | Resource::HooksCustom => "GET, HEAD, POST",
        Resource::HooksWriteScan => "GET, HEAD, PUT",
        Resource::HookTimer(_) => "GET, HEAD, PATCH, DELETE",
        Resource::HookTimerRun(_) => "POST",
        Resource::HookTimerLogs(_) | Resource::ScheduleArtifact(..) => ALLOW,
        Resource::WakeInbox | Resource::PrWatches | Resource::PrCiLogs(_) => ALLOW,
        Resource::Messages => "GET, HEAD, POST",
        Resource::MessageAck(_) => "POST",
        Resource::Deliveries(route) => route.allow(),
        Resource::PrWatchSettings => "PUT",
        Resource::XWatch => "GET, HEAD, PATCH",
        Resource::PrWatchCreate | Resource::PrLinkCreate | Resource::PrCiRerun(_)
        | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_)
        | Resource::MergeTrainPlan | Resource::MergeTrainBuild => "POST",
        Resource::PrUnwatch(_) | Resource::PrUnlink(_) => "DELETE",
    }
}

/// Methods whose request may carry a body. Every other method is rejected with
/// `request_body_not_allowed` when bytes follow the head.
pub(super) fn method_carries_body(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH")
}

pub(super) fn max_body_bytes_for(res: Resource<'_>, web_host_uploads: bool) -> usize {
    match res {
        Resource::ApprovalDecide(_) => crate::approval_inbox::MAX_APPROVAL_DECIDE_BODY_BYTES,
        Resource::ApprovalRespond(_) => approval_routes::MAX_RESPOND_BODY_BYTES,
        Resource::ApprovalCheck(_) => approval_routes::MAX_CHECK_BODY_BYTES,
        Resource::RuntimeRequests | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) => {
            crate::approval_inbox::MAX_RUNTIME_REQUEST_BODY_BYTES
        }
        Resource::TeamInvite | Resource::TeamRole => crate::team_collab::MAX_BODY_BYTES,
        Resource::Bookmarks => crate::backlog_bookmarks::MAX_BODY_BYTES,
        Resource::UiTheme => crate::ui_theme::MAX_BODY_BYTES,
        Resource::TracePolicy => trace_history_routes::MAX_POLICY_BODY_BYTES,
        Resource::Blackboard => blackboard_routes::MAX_POST_BYTES,
        Resource::BlackboardAck => blackboard_routes::MAX_ACK_BYTES,
        Resource::Peers => MAX_BODY_BYTES,
        Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke => 4096,
        Resource::DelegationBalancePolicy => crate::workload_balancer::MAX_POLICY_BYTES,
        Resource::ModelRefresh => crate::model_catalog_routes::MAX_MODEL_REFRESH_BODY_BYTES,
        Resource::DispatchEvaluate | Resource::DispatchT3 => MAX_DISPATCH_EVAL_BODY_BYTES,
        Resource::DispatchLedger => MAX_DISPATCH_LEDGER_BODY_BYTES,
        Resource::Thread(_) | Resource::ThreadProfile(_) | Resource::ThreadRestore(_) | Resource::ThreadContext(_) | Resource::ThreadLifecycle(_) => {
            MAX_THREAD_PATCH_BODY_BYTES
        }
        Resource::ThreadBookmark(_) => crate::threads::bookmark::MAX_JSON_BYTES,
        Resource::SafeConsoleCheck | Resource::WakePoll => 0,
        Resource::PushRegister | Resource::PushUnregister => push_routes::MAX_BYTES,
        Resource::Estop | Resource::PeerEstop => crate::estop::MAX_REQUEST_BYTES,
        Resource::WakeDelivery => crate::wake_router::MAX_WAKE_DELIVERY_BODY_BYTES,
        Resource::SchedulePreview => MAX_SCHEDULE_PREVIEW_BODY_BYTES,
        Resource::Schedules | Resource::Schedule(_) | Resource::ScheduleBlueprints => MAX_SCHEDULE_WRITE_BODY_BYTES,
        Resource::ScheduleBlueprint(_) | Resource::ScheduleBlueprintInstantiate(_) => MAX_SCHEDULE_WRITE_BODY_BYTES,
        Resource::ScheduleNotepad(_) => schedule_notepad_routes::MAX_NOTEPAD_WRITE_BODY_BYTES,
        Resource::ScheduleIncident(_) => schedule_incident_routes::MAX_INCIDENT_BODY_BYTES,
        Resource::ScheduleRun(_) | Resource::CoachTick => MAX_SCHEDULE_RUN_BODY_BYTES,
        Resource::HookTimers | Resource::HookTimer(_) => MAX_HOOK_TIMER_WRITE_BODY_BYTES,
        Resource::HookTimerRun(_) => MAX_HOOK_TIMER_RUN_BODY_BYTES,
        Resource::LicenseImport => MAX_LICENSE_BYTES,
        Resource::HarnessPrompt => MAX_HARNESS_BODY_BYTES,
        Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::ColabSettings => {
            MAX_COLAB_BODY_BYTES
        }
        Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::UpdaterRestart(_) => MAX_UPDATER_BODY_BYTES,
        Resource::CoachLessonsPropose | Resource::CoachLessonsVerify => MAX_COACH_WRITE_BODY_BYTES,
        Resource::SecretsRequest => MAX_SECRET_REQUEST_BODY_BYTES,
        Resource::SecretsSubmit(_) => MAX_SECRET_SUBMIT_BODY_BYTES,
        Resource::SecretsCancel(_) | Resource::SecretsConsume(_) => MAX_SECRET_ACTION_BODY_BYTES,
        Resource::Toggles => MAX_TOGGLES_BODY_BYTES,
        Resource::T3Threads | Resource::T3Send(_) => crate::t3_chat::MAX_BODY,
        Resource::ThreadHandoff(_) => MAX_HANDOFF_EXPORT_BODY_BYTES,
        Resource::ImportHandoff => crate::handoff_budget::HANDOFF_BYTE_CAP as usize,
        Resource::McpServers | Resource::McpServer(_) => crate::mcp_manager::MAX_BODY_BYTES,
        Resource::LocalLlmConfig => crate::local_llm::MAX_CONFIG_BYTES,
        Resource::LocalLlmStatus | Resource::LocalLlmStart | Resource::LocalLlmStop => 0,
        Resource::WebPrompt => {
            if web_host_uploads {
                MAX_PROMPT_WITH_IMAGES_BODY_BYTES
            } else {
                MAX_PROMPT_BODY_BYTES
            }
        }
        Resource::PromptSteer => MAX_PROMPT_STEER_BODY_BYTES,
        Resource::Desktop(route) => route.body_limit(),
        Resource::HooksToggle => MAX_HOOKS_TOGGLE_BODY_BYTES,
        Resource::HooksWriteScan => MAX_HOOKS_WRITE_SCAN_BODY_BYTES,
        Resource::HooksConfig | Resource::HooksCustom | Resource::HooksRepair
            | Resource::EfficiencyApply | Resource::EfficiencyRollback => MAX_HOOKS_EDIT_BODY_BYTES,
        Resource::Clarify => crate::clarify::MAX_CLARIFY_BODY_BYTES,
        // A photo is base64 JSON far above the plain prompt cap. Without an uploads
        // directory the route answers 503 uploads_unavailable, never a false 413.
        Resource::Attachments => crate::uploads::media_magic::VIDEO_LIMIT,
        Resource::Transcribe => {
            if web_host_uploads {
                MAX_PROMPT_WITH_IMAGES_BODY_BYTES
            } else {
                MAX_PROMPT_BODY_BYTES
            }
        }
        Resource::ProvidersTest | Resource::ProvidersScript => {
            crate::live_routes::MAX_PROVIDER_TEST_BODY_BYTES
        }
        Resource::ExportConfigsMd => {
            crate::export_import_routes::MAX_EXPORT_CONFIGS_BODY_BYTES
        }
        Resource::ExportInfo | Resource::ImportService => {
            crate::export_import_routes::MAX_EXPORT_BODY_BYTES
        }
        Resource::DiagnosticsExport => {
            crate::export_import_routes::MAX_DIAGNOSTICS_EXPORT_BODY_BYTES
        }
        Resource::Backlog | Resource::BacklogClose | Resource::BacklogLease | Resource::FeatureRequests | Resource::FeatureRequest(_) => MAX_FEATURE_REQUEST_BODY_BYTES,
        Resource::CodexApiSettings => crate::codex_api::MAX_BODY_BYTES,
        Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
        | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_) => crate::packs::MAX_BODY_BYTES,
        Resource::ReviewProcess(_) => crate::review_process_routes::MAX_BODY_BYTES,
        Resource::Experiments(_) => crate::experiment_routes::MAX_EXPERIMENT_BODY_BYTES,
        Resource::CustomHarnesses => crate::custom_harnesses::MAX_BODY_BYTES,
        Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe => MAX_CUSTOM_PROVIDER_BODY_BYTES,
        Resource::CustomProviders => MAX_CUSTOM_PROVIDER_BODY_BYTES,
        Resource::ProviderIngest => MAX_PROVIDER_INGEST_BODY_BYTES,
        Resource::RagThreadsSearch => crate::thread_rag::MAX_THREAD_RAG_BODY_BYTES,
        Resource::RagRebuild | Resource::RagSync => crate::rag_rebuild::MAX_BODY_BYTES,
        Resource::RagCollections => crate::rag_collections::MAX_BODY_BYTES,
        Resource::RagEngine => MAX_RAG_ENGINE_BODY_BYTES,
        Resource::FilePolicy | Resource::FileCheck => crate::file_policy::MAX_BODY_BYTES,
        Resource::RagPolicy => crate::rag_admin::MAX_SOURCE_BODY_BYTES.max(MAX_RAG_POLICY_BODY_BYTES),
        Resource::RagQuery | Resource::RagDocument => crate::rag_admin::MAX_QUERY_BODY_BYTES,
        Resource::RagSyncConfig => crate::rag_indexer::MAX_CONFIG_BODY_BYTES,
        Resource::CoreVerify => crate::cores::VERIFY_LIMIT,
        Resource::Cores => crate::cores::LIMIT,
        Resource::Grants => crate::grants::MAX_BODY_BYTES,
        Resource::AgentRules => crate::agent_rules::MAX_BODY_BYTES,
        Resource::XWatch => crate::x_watch::MAX_BODY_BYTES,
        Resource::LoopsToggle => MAX_LOOPS_TOGGLE_BODY_BYTES,
        Resource::AutoPolicy => MAX_AUTO_POLICY_BODY_BYTES,
        Resource::AutoClassify => MAX_AUTO_CLASSIFY_BODY_BYTES,
        Resource::AdHocThreads => MAX_ADHOC_BODY_BYTES,
        Resource::CustomScripts
        | Resource::CustomScriptsConfig
        | Resource::CustomScript(_) => MAX_SCRIPT_BODY_BYTES,
        Resource::CustomScriptRun(_) => MAX_SCRIPT_RUN_BODY_BYTES,
        Resource::ProviderEval => MAX_EVAL_BODY_BYTES,
        Resource::ProviderOutcome => MAX_OUTCOME_BODY_BYTES,
        Resource::HygieneRun | Resource::HygieneConfig => crate::build_hygiene::LIMIT,
        Resource::ModelDrift(route) => route.max_body_bytes(),
        Resource::Onboarding(route) => route.max_body_bytes(),
        Resource::ProjectMemories(_) | Resource::ProjectMemory(_, _) => workspace_routes::MEMORY_BODY_BYTES,
        Resource::Projects | Resource::Project(_) => projects::LIMIT,
        Resource::ProjectDesignDoc(_) => MAX_DESIGN_DOC_BODY_BYTES,
        Resource::MemoryFile(_) => MAX_MEMORY_FILE_BODY_BYTES,
        Resource::DeviceScreenshot(_) | Resource::DeviceAction(_) => MAX_DEVICE_BODY_BYTES,
        Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewSnapshot
        | Resource::PreviewFetch => MAX_PREVIEW_BODY_BYTES,
        Resource::PreviewHtmlPrepare => crate::preview_routes::html_prepare::MAX_BODY,
        Resource::PreviewHtmlValidate => crate::html_render_safety::MAX_PAGE_BYTES as usize,
        Resource::PrWatchSettings
        | Resource::PrWatchCreate
        | Resource::PrLinkCreate
        | Resource::PrCiRerun(_) => {
            MAX_PR_WATCH_BODY_BYTES
        }
        Resource::Messages => misc_routes::MAX_MESSAGE_HTTP_BODY_BYTES,
        Resource::MessageAck(_) => misc_routes::MAX_MESSAGE_ACK_BODY_BYTES,
        Resource::Deliveries(route) => route.max_body_bytes(),
        _ => MAX_BODY_BYTES,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1.2 MB photo as a base64 `data_url` JSON body.
    const PHOTO_UPLOAD_BODY_BYTES: usize = 1_200_000 / 3 * 4 + 256;

    #[test]
    fn request_policy_attachment_cap_fits_a_photo_with_or_without_an_uploads_dir() {
        for uploads in [true, false] {
            let cap = max_body_bytes_for(Resource::Attachments, uploads);
            assert_eq!(cap, 64 * 1024 * 1024);
            assert!(cap > PHOTO_UPLOAD_BODY_BYTES);
        }
    }

    #[test]
    fn request_policy_keeps_text_only_caps_for_prompt_and_transcribe_without_uploads() {
        for res in [Resource::WebPrompt, Resource::Transcribe] {
            assert_eq!(max_body_bytes_for(res, false), MAX_PROMPT_BODY_BYTES);
            assert_eq!(max_body_bytes_for(res, true), MAX_PROMPT_WITH_IMAGES_BODY_BYTES);
        }
    }
}
