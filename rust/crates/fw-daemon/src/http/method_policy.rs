//! Allowed HTTP methods for each resource.

use super::*;

pub(super) fn method_allowed(res: Resource<'_>, method: &str) -> bool {
    match res {
        Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_)
        | Resource::ApprovalDecide(_) | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::TeamInvite | Resource::TeamRole => method == "POST",
        Resource::RuntimeRequests => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Bookmarks | Resource::Skills => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::SyncStream => method == "GET",
        Resource::UiTheme => matches!(method, "GET" | "HEAD" | "PATCH"),
        Resource::Traces => matches!(method, "GET" | "HEAD" | "DELETE"),
        Resource::Trace(_) => matches!(method, "GET" | "HEAD"),
        Resource::TracePolicy => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::Approvals | Resource::RagTelemetry | Resource::TeamRoster | Resource::GlassesHud => matches!(method, "GET" | "HEAD"),
        Resource::HooksHealth | Resource::EfficiencyStatus => matches!(method, "GET" | "HEAD"),
        Resource::HooksRepair
            | Resource::EfficiencyApply | Resource::EfficiencyRollback => method == "POST",
        Resource::Peers => matches!(method, "GET" | "POST"),
        Resource::PeerIdentity => method == "GET",
        Resource::PushRegister | Resource::PushUnregister => method == "POST",
        Resource::PeerEstop | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke => method == "POST",
        Resource::DelegationBalancePolicy => method == "PUT",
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
        | Resource::BacklogSummary | Resource::PreviewStatus => matches!(method, "GET" | "HEAD"),
        Resource::Threads
        | Resource::Delegates
        | Resource::RagThreadsSearch
        | Resource::RagQuery
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::Worktrees => {
            matches!(method, "GET" | "HEAD" | "POST")
        }
        Resource::Blackboard | Resource::Backlog | Resource::FeatureRequests => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::AdHocThreads => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::ThreadProfile(_) => matches!(method, "GET" | "HEAD" | "PATCH"),
        Resource::ThreadBookmark(_) => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Thread(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::AdHocThread(_) => matches!(method, "GET" | "HEAD" | "DELETE"),
        Resource::CustomScripts => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::CustomScriptsConfig => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::CustomScript(_) => matches!(method, "GET" | "HEAD" | "PUT" | "PATCH" | "DELETE"),
        Resource::HygieneStatus => matches!(method, "GET" | "HEAD"),
        Resource::HygieneRun => method == "POST",
        Resource::HygieneConfig => method == "PATCH",
        Resource::WorktreePrune | Resource::CustomScriptRun(_) => method == "POST",
        Resource::CoreVerify => method == "POST",
        Resource::Cores => matches!(method, "GET" | "POST" | "PATCH" | "DELETE"),
        Resource::Packs | Resource::PackRemovals => matches!(method, "GET" | "POST"),
        Resource::Pack(_) => matches!(method, "PUT" | "DELETE"),
        Resource::PackExport(_) => method == "POST",
        Resource::PackWaivers(_) => method == "PUT",
        Resource::PackRemoval(_) => method == "DELETE",
        Resource::ReviewProcess(target) => target.allows(method),
        Resource::Experiments(route) => route.allows(method),
        Resource::CustomHarnesses => matches!(method, "GET" | "POST" | "DELETE"),
        Resource::ModelRegistry => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::RegistryItem => matches!(method, "PUT" | "DELETE"),
        Resource::RegistryProbe => method == "POST",
        Resource::CustomProviders => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::CustomProvider(_) => method == "DELETE",
        Resource::ProviderIngest => method == "POST",
        Resource::PromptSteer => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Toggles => matches!(method, "GET" | "HEAD" | "POST" | "PATCH"),
        Resource::LocalLlmConfig => method == "PUT",
        Resource::McpConfigs => method == "GET",
        Resource::McpServers => method == "POST",
        Resource::McpServer(_) => matches!(method, "PATCH" | "DELETE"),
        Resource::DispatchLedger => matches!(method, "GET" | "HEAD" | "POST" | "PATCH"),
        Resource::FilePolicy => matches!(method, "GET" | "POST"),
        Resource::FileSession => method == "GET",
        Resource::FileCheck
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::BacklogClose | Resource::BlackboardAck | Resource::BacklogLease | Resource::RagDocument | Resource::RagSyncConfig => {
            method == "POST"
        }
        Resource::RagPolicy => matches!(method, "GET" | "HEAD" | "PUT" | "POST"),
        Resource::ContextPolicy | Resource::AutoPolicy | Resource::Grants | Resource::AgentRules => {
            matches!(method, "GET" | "HEAD" | "PUT")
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
        | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare => method == "POST",
        Resource::ColabSettings => method == "PATCH",
        Resource::ModelDrift(route) => route.accepts(method),
        Resource::Onboarding(route) => route.accepts(method),
        Resource::FeatureRequest(_) => matches!(method, "PATCH" | "DELETE"),
        Resource::Review(_) => method == "GET",
        Resource::Worktree(_) => method == "DELETE",
        Resource::Projects => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::ProjectMemories(_) => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::ProjectMemory(_, _) => matches!(method, "PATCH" | "DELETE"),
        Resource::ProjectRules(_) => matches!(method, "GET" | "HEAD"),
        Resource::Project(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::ProjectDesignDoc(_) => matches!(method, "GET" | "HEAD" | "PUT" | "POST"),
        Resource::MemoryFiles => matches!(method, "GET" | "HEAD"),
        Resource::MemoryFile(_) => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::Estop => matches!(method, "GET" | "HEAD" | "POST" | "DELETE"),
        Resource::WakeStatus => matches!(method, "GET" | "HEAD"),
        Resource::WakePoll | Resource::WakeDelivery => method == "POST",
        Resource::T3Read(_) => matches!(method, "GET" | "HEAD"),
        Resource::T3Send(_) => method == "POST",
        Resource::T3Threads | Resource::Schedules | Resource::ScheduleBlueprints => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::Schedule(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::ScheduleRun(_) | Resource::ScheduleBlueprintInstantiate(_) => method == "POST",
        Resource::ScheduleBlueprint(_) => matches!(method, "PUT" | "DELETE"),
        Resource::ScheduleNotepad(_) => matches!(method, "GET" | "HEAD" | "PUT" | "DELETE"),
        Resource::ScheduleIncidents => matches!(method, "GET" | "HEAD"),
        Resource::ScheduleIncident(_) => method == "PATCH",
        Resource::Desktop(route) => route.methods().split(", ").any(|m| m == method),
        Resource::HookTimers | Resource::HooksCustom => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::HooksWriteScan => matches!(method, "GET" | "HEAD" | "PUT"),
        Resource::HookTimer(_) => matches!(method, "GET" | "HEAD" | "PATCH" | "DELETE"),
        Resource::HookTimerRun(_) => method == "POST",
        Resource::HookTimerLogs(_) | Resource::ScheduleArtifact(..) => {
            matches!(method, "GET" | "HEAD")
        }
        Resource::WakeInbox | Resource::PrWatches | Resource::PrCiLogs(_) => {
            matches!(method, "GET" | "HEAD")
        }
        Resource::Messages => matches!(method, "GET" | "HEAD" | "POST"),
        Resource::MessageAck(_) => method == "POST",
        Resource::Deliveries(route) => route.accepts(method),
        Resource::PrWatchSettings => method == "PUT",
        Resource::XWatch => matches!(method, "GET" | "HEAD" | "PATCH"),
        Resource::PrWatchCreate | Resource::PrLinkCreate | Resource::PrCiRerun(_)
        | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_)
        | Resource::MergeTrainPlan | Resource::MergeTrainBuild => {
            method == "POST"
        }
        Resource::PrUnwatch(_) | Resource::PrUnlink(_) => method == "DELETE",
    }
}
