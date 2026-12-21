//! Resources recognized by the loopback HTTP router.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resource<'a> {
    Approvals,
    ApprovalDecide(&'a str),
    RuntimeRequests,
    RuntimeRequestCancel(&'a str),
    RuntimeRequestConsume(&'a str),
    Bookmarks,
    Skills,
    UiTheme,
    RagTelemetry,
    TeamRoster,
    TeamInvite,
    TeamRole,
    GlassesHud,
    Health,
    Capabilities,
    Estop,
    WakeStatus,
    WakePoll,
    WakeDelivery,
    Status,
    Pacing,
    Providers,
    DashboardSnapshot,
    Ready,
    T3Quota,
    IntegrationStatus,
    T3Threads,
    T3Read(crate::t3_chat::Target<'a>),
    T3Send(&'a str),
    ColabPacing,
    ColabStatus,
    ColabStart,
    ColabStop,
    ColabClearLock,
    ColabSettings,
    RegressionSummary,
    TokenEconomics,
    TelemetryResources,
    Peers,
    DelegationBalance,
    DelegationBalancePolicy,
    TailscaleStatus,
    Doctor,
    StandaloneCutover,
    CoachLessons,
    CoachLessonsPropose,
    CoachLessonsVerify,
    CoachTick,
    License,
    LicenseImport,
    Toggles,
    McpConfigs,
    McpServers,
    McpServer(&'a str),
    CodexApiSettings,
    ProviderPacingMode,
    ProviderAuth,
    Packs,
    Pack(&'a str),
    PackExport(&'a str),
    ReviewProcess(crate::review_process_routes::Target<'a>),
    Experiments(ExperimentRoute<'a>),
    CustomHarnesses,
    CustomProviders,
    CustomProvider(&'a str),
    ProviderIngest,
    CutoverReadiness,
    SafeConsoleCheck,
    Threads,
    Thread(&'a str),
    ThreadMessages(&'a str),
    ThreadClear(&'a str),
    ThreadProfile(&'a str),
    ThreadHealth(&'a str),
    ThreadBookmark(&'a str),
    ThreadLifecycle(&'a str),
    ThreadRestore(&'a str),
    ThreadHandoff(&'a str),
    ImportHandoff,
    ThreadArchive(&'a str),
    ThreadInterrupt(&'a str),
    ContextPolicy,
    Delegates,
    Delegate(&'a str),
    DelegateCancel(&'a str),
    DelegateLogs(&'a str),
    Verify,
    WorktreePrune,
    Worktrees,
    Worktree(&'a str),
    WorktreeDiff(&'a str),
    Reviews,
    Review(&'a str),
    Backlog,
    BacklogClose,
    BacklogSummary,
    FeatureRequests,
    FeatureRequest(&'a str),
    ModelRegistry,
    RegistryItem,
    RegistryProbe,
    ModelCatalog,
    ModelRefresh,
    DispatchEvaluate,
    DispatchT3,
    SchedulePreview,
    /// `GET`/`POST /v1/schedules`.
    Schedules,
    /// `PATCH`/`DELETE /v1/schedules/{id}`.
    Schedule(&'a str),
    /// `POST /v1/schedules/{id}/run`.
    ScheduleRun(&'a str),
    /// `GET /v1/schedules/{id}/runs/{number}/artifact`.
    ScheduleArtifact(&'a str, u64),
    /// `GET`/`POST /v1/hook-timers`.
    HookTimers,
    /// `GET`/`PATCH`/`DELETE /v1/hook-timers/{id}`.
    HookTimer(&'a str),
    /// `POST /v1/hook-timers/{id}/run`.
    HookTimerRun(&'a str),
    /// `GET /v1/hook-timers/{id}/logs`.
    HookTimerLogs(&'a str),
    EventsStream,
    HarnessPrompt,
    WebUiIndex,
    WebUiSpaFallback,
    WebUiAsset(&'a str),
    WebUiVendorThree(&'a str),
    ApkDownload,
    ApkDownloadNamed(&'a str),
    ApkManifest,
    Healthz,
    WebPrompt,
    LocalLlmStatus,
    LocalLlmStart,
    LocalLlmStop,
    LocalLlmConfig,
    Attachments,
    Transcribe,
    Desktop(DesktopRoute<'a>),
    HooksToggle,
    HooksConfig,
    HooksCustom,
    EfficiencyStatus,
    EfficiencyApply,
    EfficiencyRollback,
    HooksHealth,
    HooksRepair,
    Clarify,
    PromptHistory,
    PromptTrace,
    TurnEvents,
    TurnSettlement,
    PromptSteer,
    ThreadOutput,
    Projects,
    Project(&'a str),
    ProjectMemories(&'a str),
    ProjectMemory(&'a str, &'a str),
    ProjectRules(&'a str),
    ProjectDesignDoc(&'a str),
    MemoryFiles,
    MemoryFile(&'a str),
    FilePolicy,
    FileCheck,
    FileSession,
    WorkspaceTree,
    LocalMedia,
    T3Attachment(&'a str),
    WorkspaceFile,
    WorkspaceGit,
    Live,
    FleetPeers,
    ProvidersTest,
    ProvidersScript,
    RagContents,
    RagProbe,
    RagQuery,
    RagDocument,
    RagThreadsSearch,
    RagEngine,
    RagCollections,
    RagRebuild,
    RagSync,
    RagSyncConfig,
    RagPolicy,
    Cores,
    CoreVerify,
    Grants,
    AgentRules,
    /// `GET|HEAD|PATCH /v1/x-watch`
    XWatch,
    LoopsCatalog,
    LoopsToggle,
    AutoPolicy,
    AutoClassify,
    AdHocThreads,
    AdHocThread(&'a str),
    CustomScripts,
    CustomScriptsConfig,
    CustomScript(&'a str),
    CustomScriptRun(&'a str),
    ProviderCapabilities,
    ProviderEval,
    ProviderOutcome,
    ModelDrift(crate::model_drift::routes::DriftRoute),
    ExportConfigsMd,
    ExportInfo,
    ImportService,
    DiagnosticsExport,
    UpdaterStatus,
    UpdaterCheck,
    UpdaterRemove,
    UpdaterRestore,
    DispatchLedger,
    SecretsRequest,
    SecretsPending,
    SecretsSubmit(&'a str),
    SecretsCancel(&'a str),
    SecretsConsume(&'a str),
    Devices,
    DeviceScreenshot(&'a str),
    DeviceAction(&'a str),
    PreviewStatus,
    PreviewOpen,
    PreviewScreenshot,
    PreviewHtmlValidate,
    /// `GET /v1/threads/{id}/tail`.
    ThreadTail(&'a str),
    /// `GET /v1/wake/inbox`: structured wake events (delegate completions, PR updates).
    WakeInbox,
    /// `GET|HEAD|POST /v1/messages`: unified cross-provider thread mailbox.
    Messages,
    /// `POST /v1/messages/{id}/ack`: acknowledge a mailbox envelope.
    MessageAck(&'a str),
    /// `GET /v1/prs`.
    PrWatches,
    /// `PUT /v1/prs/settings`.
    PrWatchSettings,
    /// `POST /v1/prs/watch`.
    PrWatchCreate,
    /// `DELETE /v1/prs/watch/{id}`.
    PrUnwatch(&'a str),
    /// `POST /v1/prs/links`.
    PrLinkCreate,
    /// `DELETE /v1/prs/links/{id}`.
    PrUnlink(&'a str),
    /// `GET /v1/prs/{id}/ci-logs`.
    PrCiLogs(&'a str),
    /// `POST /v1/prs/{id}/ci-rerun`.
    PrCiRerun(&'a str),
}

impl Resource<'_> {
    // Both the socket server (including its short-circuit handlers) and the
    // in-process router call this after authentication and body preflight.
    pub(super) fn estop_response(
        self,
        head: &Head<'_>,
        dir: Option<&std::path::Path>,
        sessions: Option<&SessionService>,
        now: DateTime<Utc>,
    ) -> Option<Response> {
        use crate::estop;
        let admission = head.method == "POST" && matches!(
            self,
            Self::DispatchEvaluate | Self::Delegates | Self::WakePoll
                | Self::ScheduleRun(_) | Self::HookTimerRun(_) | Self::WebPrompt
                | Self::HarnessPrompt | Self::T3Threads | Self::T3Send(_)
                | Self::CoachTick | Self::CustomScriptRun(_) | Self::ColabStart
        );
        if self != Self::Estop && !admission {
            return None;
        }
        let fallback;
        let dir = if let Some(dir) = dir {
            dir
        } else if let Some(service) = sessions {
            fallback = match service.read_store() {
                Ok(store) => store,
                Err(_) => return Some(error(503, "estop_unavailable")),
            };
            fallback.state_dir()
        } else if admission {
            // Stateless route fixtures have no daemon store or executor.
            return None;
        } else {
            return Some(error(503, "estop_unavailable"));
        };
        if admission {
            return estop::active(dir).then(|| error(503, estop::BLOCKED));
        }
        if head.query.is_some() {
            return Some(error(400, "estop_query_not_allowed"));
        }
        let result = match head.method {
            "POST" => {
                let input = if head.body.is_empty() {
                    fw_contract::operations::EstopRequest::default()
                } else {
                    match serde_json::from_slice(head.body) {
                        Ok(input) => input,
                        Err(_) => return Some(error(400, "invalid_estop_request")),
                    }
                };
                estop::engage(dir, input.reason, now)
            }
            "DELETE" => estop::clear(dir),
            _ => Ok(()),
        };
        Some(match result {
            Ok(()) => json_response(200, &json!(estop::status(dir))),
            Err(_) => error(503, "estop_store_error"),
        })
    }

    pub(super) fn local_llm_action(self) -> Option<crate::local_llm::Action> {
        match self {
            Self::LocalLlmStatus => Some(crate::local_llm::Action::Status),
            Self::LocalLlmStart => Some(crate::local_llm::Action::Start),
            Self::LocalLlmStop => Some(crate::local_llm::Action::Stop),
            Self::LocalLlmConfig => Some(crate::local_llm::Action::Config),
            _ => None,
        }
    }
}

#[cfg(test)]
mod estop_tests {
    use super::*;

    #[test]
    fn estop_http_auth_lifecycle_and_admission() {
        let tmp = crate::storage::tests::TempDir::new("estop-api");
        let mut live = crate::live_routes::LiveServices::new();
        live.daemon_dir = Some(tmp.path().to_owned());
        let token = "0123456789abcdef0123456789abcdef";
        let request = |method: &str, path: &str, body: &str, auth: bool| {
            let header = if auth { format!("Authorization: Bearer {token}\r\n") } else { String::new() };
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{header}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            route_full(
                raw.as_bytes(),
                &Snapshot { status: &json!({}), providers: &json!({}) },
                RouteServices { live_services: Some(&live), ..Default::default() },
                Some(&BearerToken::new(token).unwrap()),
                &T3QuotaConfig::default(),
                Utc::now(),
            )
        };
        let call = |method, body| {
            let response = request(method, "/v1/estop", body, true);
            assert_eq!(response.status, 200, "{:?}", response.body);
            serde_json::from_slice::<Value>(&response.body).unwrap()
        };
        for method in ["GET", "POST", "DELETE"] {
            assert_eq!(request(method, "/v1/estop", "", false).status, 401);
        }
        assert_eq!(call("GET", "")["active"], false);
        assert_eq!(request("POST", "/v1/estop", "{", true).status, 400);
        assert_eq!(call("POST", "")["active"], true);
        let state = call("POST", r#"{"reason":"maintenance"}"#);
        assert_eq!(state["active"], true);
        assert_eq!(state["reason"], "maintenance");
        assert_eq!(state["activated_by"], "local_api");
        assert_eq!(state["scope"], "global");
        assert!(state["activated_at"].is_string());
        assert_eq!(state, call("GET", ""));
        assert!(request("HEAD", "/v1/estop", "", true).body.is_empty());
        let paths = [
            "/v1/delegates", "/v1/dispatch/evaluate",
            "/v1/wake/poll", "/v1/schedules/nightly/run", "/v1/prompt",
            "/v1/integrations/t3/threads", "/v1/integrations/t3/threads/one/send",
        ];
        for path in paths {
            let response = request("POST", path, "", true);
            assert_eq!(response.status, 503, "{path}");
            assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], "estop_active", "{path}");
        }
        assert_eq!(request("GET", "/v1/health", "", false).status, 200);
        let summary = request("GET", "/v1/status", "", true);
        assert_eq!(serde_json::from_slice::<Value>(&summary.body).unwrap()["estop"]["active"], true);
        for (method, path) in [("GET", "/v1/wake/status"), ("GET", "/v1/delegates"),
            ("POST", "/v1/wake/delivery"), ("POST", "/v1/delegates/one/cancel")] {
            let response = request(method, path, "", true);
            assert!(!String::from_utf8_lossy(&response.body).contains("estop_active"));
        }
        std::fs::write(tmp.path().join("ESTOP"), b"").unwrap();
        assert_eq!(call("GET", "")["corrupt"], true);
        assert_eq!(request("POST", "/v1/dispatch/evaluate", "", true).status, 503);
        for _ in 0..2 {
            assert_eq!(call("DELETE", "")["active"], false);
        }
        for path in paths {
            let response = request("POST", path, "", true);
            assert!(!String::from_utf8_lossy(&response.body).contains("estop_active"), "{path}");
        }
    }
}
