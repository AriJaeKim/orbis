//! Applies the restart admission gate to HTTP requests.
#![forbid(unsafe_code)]

use super::super::*;
use crate::runtime::admission::{Draining, Permit, WorkKind};

/// Clients that honor `Retry-After` should not sleep through a cancelled drain.
const MAX_RETRY_AFTER_S: u64 = 30;

/// `None` means the request neither starts nor completes work. The match names every
/// resource, so a new route must be classified before it can start work during a drain.
#[rustfmt::skip]
fn work_kind(res: &Resource<'_>, method: &str, query: Option<&str>) -> Option<WorkKind> {
    if matches!(method, "GET" | "HEAD" | "OPTIONS") {
        return None;
    }
    Some(match res {
        Resource::HygieneRun => WorkKind::Job,
        Resource::HygieneStatus | Resource::HygieneConfig => return None,
        Resource::WebPrompt | Resource::AdHocThreads => WorkKind::Prompt,
        Resource::HarnessPrompt => WorkKind::Harness,
        Resource::Delegates => WorkKind::Delegate,
        // A linked peer places work here. Its other scopes do not.
        Resource::Peers if matches!(query, Some("scope=delegate" | "scope=schedule" | "scope=handoff")) => {
            WorkKind::Delegate
        }
        // Starts a T3 thread, like `Resource::T3Threads`.
        Resource::Peers if matches!(query, Some("scope=t3_resume" | "scope=thread_send" | "scope=thread_proxy")) => WorkKind::Job,
        Resource::DispatchT3 => WorkKind::Dispatch,
        Resource::CustomScriptRun(_) => WorkKind::Script,
        Resource::ScheduleRun(_) => WorkKind::Schedule,
        Resource::HookTimerRun(_) => WorkKind::HookTimer,
        Resource::CoachTick => WorkKind::Coach,
        // These start a job, a provider call or a child process of their own.
        Resource::CoachLessonsVerify | Resource::ColabStart | Resource::CoreVerify
        | Resource::DeviceAction(_) | Resource::DeviceScreenshot(_) | Resource::ImportService
        | Resource::LocalLlmStart | Resource::PreviewScreenshot
        | Resource::PreviewSnapshot | Resource::PreviewFetch
        | Resource::ModelRefresh | Resource::PrCiRerun(_) | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_) | Resource::PreviewOpen
        | Resource::MergeTrainPlan | Resource::MergeTrainBuild
        | Resource::ProviderEval | Resource::ProvidersScript | Resource::ProvidersTest
        | Resource::RagRebuild | Resource::RagSync | Resource::RegistryProbe
        | Resource::T3Send(_) | Resource::ApprovalRespond(_) | Resource::T3Threads
        | Resource::ThreadContext(_) | Resource::Transcribe
        | Resource::UpdaterCheck | Resource::Verify | Resource::WorktreePrune => WorkKind::Job,
        // These wait for a person or another agent, and the client repeats them.
        // The emergency stop must stay usable while a restart drains.
        Resource::Estop | Resource::PeerEstop | Resource::SecretsRequest | Resource::WakePoll | Resource::UpdaterRestart(_) => {
            return None;
        }
        // Reads, settings, and requests that end or feed running work.
        Resource::PushRegister | Resource::PushUnregister
        | Resource::Approvals | Resource::ApprovalDecide(_) | Resource::ApprovalCheck(_) | Resource::RuntimeRequests
        | Resource::RuntimeRequestCancel(_) | Resource::RuntimeRequestConsume(_) | Resource::Bookmarks
        | Resource::Skills | Resource::UiTheme | Resource::Traces | Resource::Trace(_) | Resource::TracePolicy
        | Resource::RagTelemetry | Resource::TeamRoster
        | Resource::TeamInvite | Resource::TeamRole | Resource::GlassesHud | Resource::Health
        | Resource::Capabilities | Resource::WakeStatus | Resource::WakeDelivery | Resource::Status
        | Resource::Pacing | Resource::Providers | Resource::DashboardSnapshot | Resource::Ready
        | Resource::T3Quota | Resource::IntegrationStatus | Resource::T3Read(_) | Resource::ColabPacing
        | Resource::ColabStatus | Resource::ColabStop | Resource::ColabClearLock | Resource::ColabSettings
        | Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
        | Resource::RegressionSummary | Resource::TokenEconomics | Resource::TelemetryResources
        | Resource::Peers | Resource::PeerIdentity | Resource::PeerIdentityHost
        | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke
        | Resource::DelegationBalance | Resource::DelegationBalancePolicy
        | Resource::TailscaleStatus | Resource::Doctor | Resource::DiagnosticsBinaries | Resource::StandaloneCutover
        | Resource::CoachLessons | Resource::CoachLessonsPropose | Resource::License
        | Resource::LicenseImport | Resource::Toggles | Resource::McpConfigs | Resource::McpServers
        | Resource::McpServer(_) | Resource::CodexApiSettings | Resource::ProviderPacingMode
        | Resource::ProviderAuth | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
        | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_) | Resource::HooksWriteScan
        | Resource::ReviewProcess(_) | Resource::Experiments(_) | Resource::CustomHarnesses
        | Resource::CustomProviders | Resource::CustomProvider(_) | Resource::ProviderIngest
        | Resource::CutoverReadiness | Resource::SafeConsoleCheck | Resource::Threads | Resource::Thread(_)
        | Resource::ThreadMessages(_) | Resource::ThreadClear(_) | Resource::ThreadProfile(_)
        | Resource::ThreadHealth(_) | Resource::ThreadBookmark(_) | Resource::ThreadLifecycle(_)
        | Resource::ThreadRestore(_) | Resource::ThreadHandoff(_) | Resource::ImportHandoff
        | Resource::ThreadArchive(_) | Resource::ThreadInterrupt(_) | Resource::ContextPolicy
        | Resource::Delegate(_) | Resource::DelegateCancel(_) | Resource::DelegateLogs(_)
        | Resource::Worktrees | Resource::Worktree(_) | Resource::WorktreeDiff(_) | Resource::Reviews
        | Resource::Review(_) | Resource::Blackboard | Resource::BlackboardAck | Resource::Backlog | Resource::BacklogClose | Resource::BacklogLease | Resource::BacklogSummary
        | Resource::FeatureRequests | Resource::FeatureRequest(_) | Resource::ModelRegistry
        | Resource::RegistryItem | Resource::ModelCatalog | Resource::DispatchEvaluate
        | Resource::SchedulePreview | Resource::Schedules | Resource::Schedule(_)
        // An instantiated blueprint only saves a schedule; the gated worker runs it.
        | Resource::ScheduleBlueprints | Resource::ScheduleBlueprint(_) | Resource::ScheduleBlueprintInstantiate(_)
        | Resource::PromptBudget
        | Resource::ScheduleArtifact(_, _) | Resource::ScheduleNotepad(_)
        | Resource::ScheduleIncidents | Resource::ScheduleIncident(_) | Resource::HookTimers | Resource::HookTimer(_)
        | Resource::HookTimerLogs(_) | Resource::SyncStream | Resource::EventsStream | Resource::WebUiIndex
        | Resource::WebUiSpaFallback | Resource::WebUiAsset(_) | Resource::WebUiVendorThree(_)
        | Resource::ApkDownload | Resource::ApkDownloadNamed(_) | Resource::ApkManifest | Resource::Healthz
        | Resource::LocalLlmStatus | Resource::LocalLlmStop | Resource::LocalLlmConfig
        | Resource::Attachments | Resource::Desktop(_) | Resource::HooksToggle | Resource::HooksConfig
        | Resource::HooksCustom | Resource::EfficiencyStatus | Resource::EfficiencyApply
        | Resource::EfficiencyRollback | Resource::HooksHealth | Resource::HooksRepair | Resource::Clarify
        | Resource::PromptHistory | Resource::PromptTrace | Resource::TurnEvents | Resource::TurnSettlement
        | Resource::PromptSteer | Resource::ThreadOutput | Resource::Projects | Resource::Project(_)
        | Resource::ProjectMemories(_) | Resource::ProjectMemory(_, _) | Resource::ProjectRules(_)
        | Resource::ProjectDesignDoc(_) | Resource::MemoryFiles | Resource::MemoryFile(_)
        | Resource::FilePolicy | Resource::FileCheck | Resource::FileSession | Resource::WorkspaceTree
        | Resource::LocalMedia | Resource::MediaProbe | Resource::T3Attachment(_) | Resource::WorkspaceFile
        | Resource::WorkspaceGit | Resource::Live | Resource::FleetPeers | Resource::FleetThreads | Resource::RagContents
        | Resource::RagProbe | Resource::RagQuery | Resource::RagDocument | Resource::RagThreadsSearch
        | Resource::RagEngine | Resource::RagCollections | Resource::RagSyncConfig | Resource::RagPolicy
        | Resource::Cores | Resource::Grants | Resource::AgentRules | Resource::XWatch
        | Resource::LoopsCatalog | Resource::LoopsToggle | Resource::AutoPolicy | Resource::AutoClassify
        | Resource::AdHocThread(_) | Resource::CustomScripts
        | Resource::CustomScriptsConfig | Resource::CustomScript(_) | Resource::ProviderCapabilities
        | Resource::ProviderOutcome | Resource::ModelDrift(_) | Resource::Onboarding(_) | Resource::ExportConfigsMd
        | Resource::ExportInfo | Resource::DiagnosticsExport | Resource::UpdaterStatus
        | Resource::UpdaterRemove | Resource::UpdaterRestore | Resource::DispatchLedger
        | Resource::SecretsPending | Resource::SecretsSubmit(_) | Resource::SecretsCancel(_)
        | Resource::SecretsConsume(_) | Resource::Devices
        | Resource::PreviewStatus | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare
        | Resource::ThreadTail(_) | Resource::WakeInbox | Resource::Messages | Resource::MessageAck(_)
        | Resource::Deliveries(_) | Resource::SlotRefillPools
        | Resource::PrWatches | Resource::PrWatchSettings | Resource::PrWatchCreate | Resource::PrUnwatch(_)
        | Resource::PrLinkCreate | Resource::PrUnlink(_) | Resource::PrCiLogs(_)
            => WorkKind::Callback,
    })
}

fn refusal(draining: Draining) -> Response {
    let mut response = json_response(
        503,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {"code": "daemon_draining"},
            "drain_remaining_ms": draining.remaining_ms,
        }),
    );
    let seconds = draining.remaining_ms.div_ceil(1000);
    response.headers.push((
        "Retry-After",
        seconds.clamp(1, MAX_RETRY_AFTER_S).to_string(),
    ));
    response
}

impl LoopbackServer {
    /// Admits a request. Requests that complete running work are counted, never refused.
    pub(super) fn admit(
        &self,
        res: &Resource<'_>,
        head: &Head<'_>,
    ) -> Result<Option<Permit>, Response> {
        let (Some(rw), Some(kind)) = (&self.rw_options, work_kind(res, head.method, head.query)) else {
            return Ok(None);
        };
        let gate = rw.restart.gate();
        if kind == WorkKind::Callback {
            return Ok(Some(gate.enter_accepted(kind)));
        }
        gate.try_enter(kind).map(Some).map_err(refusal)
    }

    /// Lets a committed restart end the prompts that run on this handler thread.
    pub(in crate::http) fn install_interrupt(&self) {
        if let Some(rw) = &self.rw_options {
            crate::runtime::interrupt::install(rw.restart.gate());
        }
    }

    /// Shared by the HTTP handlers and the daemon loop.
    pub(crate) fn restart_control(&self) -> Option<Arc<crate::runtime::restart::RestartControl>> {
        self.rw_options.as_ref().map(|rw| Arc::clone(&rw.restart))
    }

    /// Prompts (with detached ones), harness runs, and scripts (with peer dispatches) that are still running, for the drain census.
    pub(crate) fn running_work(&self) -> (Option<usize>, Option<usize>, Option<usize>) {
        (
            Some(
                self.active_web_prompts.load(Ordering::Acquire)
                    + self.ad_hoc.as_ref().map_or(0, AdHocStore::active_workers),
            ),
            Some(self.harness.as_ref().map_or(0, |harness| harness.in_flight())),
            Some(
                self.active_script_runs.load(Ordering::Acquire)
                    + self.active_peer_dispatches.load(Ordering::Acquire)
                    + self.active_backlog_claims.load(Ordering::Acquire),
            ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_requests_that_start_work_are_refusable() {
        for (res, kind) in [
            (Resource::WebPrompt, WorkKind::Prompt),
            (Resource::HarnessPrompt, WorkKind::Harness),
            (Resource::Delegates, WorkKind::Delegate),
            (Resource::DispatchT3, WorkKind::Dispatch),
            (Resource::CustomScriptRun("s"), WorkKind::Script),
            (Resource::ScheduleRun("s"), WorkKind::Schedule),
            (Resource::HookTimerRun("s"), WorkKind::HookTimer),
            (Resource::CoachTick, WorkKind::Coach),
            (Resource::Verify, WorkKind::Job),
            (Resource::WorktreePrune, WorkKind::Job),
            (Resource::LocalLlmStart, WorkKind::Job),
            (Resource::ColabStart, WorkKind::Job),
            (Resource::RagRebuild, WorkKind::Job),
            (Resource::RagSync, WorkKind::Job),
            (Resource::T3Send("t"), WorkKind::Job),
            (Resource::ApprovalRespond("t"), WorkKind::Job),
            (Resource::ApprovalCheck("t"), WorkKind::Callback),
            (Resource::ThreadContext("t3%3At"), WorkKind::Job),
            (Resource::T3Threads, WorkKind::Job),
            (Resource::PrCiRerun("p"), WorkKind::Job),
            (Resource::MergeTrainBuild, WorkKind::Job),
            (Resource::DeviceAction("d"), WorkKind::Job),
            (Resource::DeviceScreenshot("d"), WorkKind::Job),
            (Resource::PreviewScreenshot, WorkKind::Job),
            (Resource::PreviewSnapshot, WorkKind::Job),
            (Resource::PreviewFetch, WorkKind::Job),
            (Resource::AdHocThreads, WorkKind::Prompt),
            (Resource::AdHocThread("a"), WorkKind::Callback),
            (Resource::LocalLlmStop, WorkKind::Callback),
            (Resource::ColabStop, WorkKind::Callback),
            (Resource::SecretsSubmit("s"), WorkKind::Callback),
            (Resource::RuntimeRequestCancel("r"), WorkKind::Callback),
            (Resource::Messages, WorkKind::Callback),
            (Resource::WakeDelivery, WorkKind::Callback),
            (Resource::ApprovalDecide("a"), WorkKind::Callback),
            (Resource::DelegateCancel("d"), WorkKind::Callback),
            (Resource::PromptSteer, WorkKind::Callback),
        ] {
            assert_eq!(work_kind(&res, "POST", None), Some(kind));
            assert_eq!(work_kind(&res, "GET", None), None);
        }
        assert_eq!(work_kind(&Resource::WakePoll, "POST", None), None);
        let ad_hoc = Resource::AdHocThread("a");
        assert_eq!(work_kind(&ad_hoc, "DELETE", None), Some(WorkKind::Callback));
    }

    #[test]
    fn only_peer_requests_that_place_work_are_refusable() {
        for (query, kind) in [
            (Some("scope=delegate"), WorkKind::Delegate),
            (Some("scope=schedule"), WorkKind::Delegate),
            (Some("scope=handoff"), WorkKind::Delegate),
            (Some("scope=t3_resume"), WorkKind::Job),
            (Some("scope=thread_proxy"), WorkKind::Job),
            (Some("scope=thread_send"), WorkKind::Job),
            (Some("scope=thread_inspect"), WorkKind::Callback),
            (Some("scope=lease_handoff"), WorkKind::Callback),
            (Some("scope=t3_checkpoints"), WorkKind::Callback),
            (Some("scope=backlog_claim"), WorkKind::Callback),
            (Some("scope=t3_drain"), WorkKind::Callback),
            (None, WorkKind::Callback),
        ] {
            assert_eq!(work_kind(&Resource::Peers, "POST", query), Some(kind), "{query:?}");
            assert_eq!(work_kind(&Resource::Peers, "GET", query), None);
        }
    }

    #[test]
    fn refusal_reports_the_remaining_drain_and_a_bounded_retry() {
        for (remaining_ms, retry) in [(0, "1"), (1_200, "2"), (900_000, "30")] {
            let response = refusal(Draining { remaining_ms });
            assert_eq!(response.status, 503);
            assert_eq!(response.header("Retry-After"), Some(retry));
            let body: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(body["error"]["code"], "daemon_draining");
            assert_eq!(body["drain_remaining_ms"], remaining_ms);
        }
    }
}
