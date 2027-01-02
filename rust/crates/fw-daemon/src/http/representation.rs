//! HTTP representation (extracted from `http.rs`).

use super::*;

pub(super) fn representation_for(
    res: Resource<'_>,
    query: Option<&str>,
    snap: &Snapshot,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
) -> (Value, &'static str) {
    let demo = crate::demo::is_demo_query(query) || crate::demo::is_demo_snapshot(snap.status);
    match res {
        Resource::Capabilities => (
            json!({
                "schema_version": SCHEMA_VERSION,
                "environment": environment.as_str(),
                "simd_backend": fw_core::rag_compact::simd_backend(),
            }),
            "no-store",
        ),
        Resource::Health => (health_value_for(snap, environment), "no-store"),
        Resource::Status => {
            if demo {
                (
                    json!({
                        "schema_version": SCHEMA_VERSION,
                        "environment": environment.as_str(),
                        "demo_mode": true,
                        "synthetic": true,
                        "demo_banner": crate::demo::DEMO_BANNER,
                        "status": crate::demo::synthetic_status(now),
                    }),
                    "no-store",
                )
            } else {
                (
                    json!({
                        "schema_version": SCHEMA_VERSION,
                        "environment": environment.as_str(),
                        "status": sanitized_status(snap),
                    }),
                    "no-cache",
                )
            }
        }
        Resource::Pacing => {
            if demo {
                let status = std::sync::Arc::new(crate::demo::synthetic_status(now));
                let providers = crate::demo::synthetic_providers();
                let demo_snap = Snapshot {
                    status: &status,
                    providers: &providers,
                };
                (
                    json!({
                        "schema_version": SCHEMA_VERSION,
                        "demo_mode": true,
                        "synthetic": true,
                        "demo_banner": crate::demo::DEMO_BANNER,
                        "pacing": derived_pacing(&demo_snap, now),
                    }),
                    "no-store",
                )
            } else {
                (
                    json!({"schema_version":SCHEMA_VERSION,"pacing":derived_pacing(snap, now)}),
                    "no-cache",
                )
            }
        }
        Resource::Providers => {
            if demo {
                (
                    json!({
                        "schema_version": SCHEMA_VERSION,
                        "demo_mode": true,
                        "synthetic": true,
                        "demo_banner": crate::demo::DEMO_BANNER,
                        "providers": crate::demo::synthetic_providers(),
                    }),
                    "no-store",
                )
            } else {
                (
                    json!({"schema_version":SCHEMA_VERSION,"providers":providers_view(snap)}),
                    "no-cache",
                )
            }
        }
        Resource::Approvals | Resource::ApprovalDecide(_) | Resource::RuntimeRequests
        | Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_)
        | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::Bookmarks | Resource::Skills | Resource::UiTheme | Resource::RagTelemetry
        | Resource::Traces | Resource::Trace(_) | Resource::TracePolicy
        | Resource::TeamRoster | Resource::TeamInvite | Resource::TeamRole | Resource::GlassesHud
        | Resource::DashboardSnapshot
        | Resource::Ready
        | Resource::T3Quota
        | Resource::IntegrationStatus
        | Resource::T3Threads | Resource::T3Read(_) | Resource::T3Send(_)
        | Resource::ColabPacing
        | Resource::RegressionSummary
        | Resource::ColabStatus
        | Resource::ColabStart
        | Resource::ColabStop
        | Resource::ColabClearLock
        | Resource::ColabSettings
        | Resource::TokenEconomics
        | Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
        | Resource::TelemetryResources
        | Resource::Peers
        | Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke
        | Resource::DelegationBalance
        | Resource::SlotRefillPools
        | Resource::DelegationBalancePolicy
        | Resource::TailscaleStatus
        | Resource::Doctor
        | Resource::DiagnosticsBinaries
        | Resource::StandaloneCutover
        | Resource::CoachLessons
        | Resource::CoachLessonsPropose
        | Resource::CoachTick
        | Resource::CoachLessonsVerify
        | Resource::ModelCatalog
        | Resource::License
        | Resource::LicenseImport
        | Resource::Toggles
        | Resource::McpConfigs
        | Resource::McpServers
        | Resource::McpServer(_)
        | Resource::CodexApiSettings
        | Resource::ProviderPacingMode
        | Resource::Experiments(_)
        | Resource::CustomHarnesses
        | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
        | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_)
        | Resource::ReviewProcess(_)
        | Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe

        | Resource::CustomProviders
        | Resource::CustomProvider(_)
        | Resource::ProviderIngest
        | Resource::CutoverReadiness
        | Resource::ProviderAuth
        | Resource::SyncStream | Resource::EventsStream
        | Resource::Threads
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
        | Resource::ThreadInterrupt(_)
        | Resource::ContextPolicy
        | Resource::Delegates
        | Resource::Delegate(_)
        | Resource::DelegateCancel(_)
        | Resource::DelegateLogs(_)
        | Resource::Verify
        | Resource::HygieneStatus | Resource::HygieneRun | Resource::HygieneConfig
        | Resource::WorktreePrune
        | Resource::Worktrees
        | Resource::Worktree(_)
        | Resource::WorktreeDiff(_)
        | Resource::Reviews
        | Resource::Review(_)
        | Resource::Blackboard | Resource::BlackboardAck | Resource::Backlog | Resource::BacklogSummary | Resource::BacklogClose | Resource::BacklogLease | Resource::FeatureRequests
        | Resource::FeatureRequest(_)
        | Resource::ModelRefresh
        | Resource::DispatchEvaluate
        | Resource::DispatchT3
        | Resource::DispatchLedger
        | Resource::SafeConsoleCheck
        | Resource::FleetPeers | Resource::FleetThreads
        | Resource::PushRegister | Resource::PushUnregister
        | Resource::Estop | Resource::PeerEstop
        | Resource::WakeStatus
        | Resource::WakePoll
        | Resource::WakeDelivery
        | Resource::WakeInbox
        | Resource::Messages
        | Resource::MessageAck(_)
        | Resource::Deliveries(_)
        | Resource::PrWatches
        | Resource::PrWatchSettings
        | Resource::PrWatchCreate
        | Resource::PrUnwatch(_)
        | Resource::PrLinkCreate
        | Resource::PrUnlink(_)
        | Resource::PrCiLogs(_)
        | Resource::PrCiRerun(_)
        | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_)
        | Resource::MergeTrainPlan | Resource::MergeTrainBuild
        | Resource::SchedulePreview
        | Resource::Schedules
        | Resource::Schedule(_)
        | Resource::ScheduleRun(_)
        | Resource::ScheduleNotepad(_)
        | Resource::ScheduleIncidents
        | Resource::ScheduleIncident(_)
        | Resource::ScheduleArtifact(..)
        | Resource::ScheduleBlueprints
        | Resource::ScheduleBlueprint(_)
        | Resource::ScheduleBlueprintInstantiate(_)
        | Resource::PromptBudget
        | Resource::HarnessPrompt
        | Resource::WebUiIndex
        | Resource::WebUiSpaFallback
        | Resource::WebUiAsset(_)
        | Resource::WebUiVendorThree(_)
        | Resource::ApkDownload
        | Resource::ApkDownloadNamed(_)
        | Resource::ApkManifest
        | Resource::Healthz
        | Resource::WebPrompt
        | Resource::LocalLlmStatus
        | Resource::LocalLlmStart
        | Resource::LocalLlmStop
        | Resource::LocalLlmConfig
        | Resource::Desktop(_)
        | Resource::HooksToggle
        | Resource::HooksConfig
        | Resource::HooksCustom
        | Resource::HooksWriteScan
        | Resource::EfficiencyStatus
        | Resource::EfficiencyApply
        | Resource::EfficiencyRollback
        | Resource::HooksHealth
        | Resource::HooksRepair
        | Resource::Clarify
        | Resource::Attachments
        | Resource::Transcribe
        | Resource::PromptHistory
        | Resource::PromptTrace
        | Resource::TurnEvents
        | Resource::TurnSettlement
        | Resource::PromptSteer
        | Resource::ThreadOutput
        | Resource::Projects
        | Resource::Project(_) | Resource::ProjectRules(_)
        | Resource::ProjectMemories(_) | Resource::ProjectMemory(_, _)
        | Resource::ProjectDesignDoc(_)
        | Resource::MemoryFiles
        | Resource::MemoryFile(_)
        | Resource::WorkspaceTree
        | Resource::LocalMedia | Resource::MediaProbe
        | Resource::T3Attachment(_)
        | Resource::WorkspaceFile
        | Resource::WorkspaceGit
        | Resource::Live
        | Resource::ProvidersTest
        | Resource::ProvidersScript
        | Resource::RagContents
        | Resource::RagProbe
        | Resource::RagQuery
        | Resource::RagSyncConfig | Resource::RagDocument
        | Resource::RagThreadsSearch
        | Resource::RagEngine
        | Resource::RagCollections
        | Resource::RagRebuild
        | Resource::RagSync
        | Resource::FileSession
        | Resource::FilePolicy
        | Resource::FileCheck
        | Resource::RagPolicy
        | Resource::Cores
        | Resource::CoreVerify
        | Resource::Grants
        | Resource::AgentRules
        | Resource::XWatch
        | Resource::LoopsCatalog
        | Resource::LoopsToggle
        | Resource::AutoPolicy
        | Resource::AutoClassify
        | Resource::AdHocThreads
        | Resource::AdHocThread(_)
        | Resource::CustomScripts
        | Resource::CustomScriptsConfig
        | Resource::CustomScript(_)
        | Resource::CustomScriptRun(_)
        | Resource::ProviderCapabilities
        | Resource::ProviderEval
        | Resource::ProviderOutcome
        | Resource::ModelDrift(_)
        | Resource::Onboarding(_)
        | Resource::ExportConfigsMd
        | Resource::ExportInfo
        | Resource::ImportService
        | Resource::DiagnosticsExport
        | Resource::UpdaterStatus
        | Resource::UpdaterCheck
        | Resource::UpdaterRemove
        | Resource::UpdaterRestore
        | Resource::UpdaterRestart(_)
        | Resource::HookTimers
        | Resource::HookTimer(_)
        | Resource::HookTimerRun(_)
        | Resource::HookTimerLogs(_)
        | Resource::SecretsRequest
        | Resource::SecretsPending
        | Resource::SecretsSubmit(_)
        | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_)
        | Resource::Devices
        | Resource::DeviceScreenshot(_)
        | Resource::DeviceAction(_)
        | Resource::PreviewStatus
        | Resource::PreviewOpen
        | Resource::PreviewScreenshot
        | Resource::PreviewSnapshot
        | Resource::PreviewFetch
        | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare => {
            unreachable!("route handled by dedicated responder")
        }
    }
}
