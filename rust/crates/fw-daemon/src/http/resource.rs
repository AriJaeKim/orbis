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

/// Keep the socket path, in-process router and status readback on one sentinel.
#[derive(Clone, Copy)]
pub(super) struct EstopStore<'a> {
    dir: Option<&'a std::path::Path>,
    sessions: Option<&'a SessionService>,
}

impl<'a> RouteServices<'a> {
    pub(super) fn estop_store(&self, rw: Option<&'a RwOptions>) -> EstopStore<'a> {
        let dir = rw.map(|r| r.daemon_dir.as_path())
            .or_else(|| self.web_host?.core_dir.as_deref())
            .or_else(|| self.live_services?.daemon_dir.as_deref())
            .or_else(|| self.rag_policy.map(RagPolicyStore::state_dir))
            .or_else(|| self.modular_choices.map(|s| s.state_dir()))
            .or_else(|| self.toggles.map(ToggleStore::state_dir))
            .or_else(|| self.auto_policy.map(|s| s.state_dir()))
            .or_else(|| self.schedules?.state_dir());
        EstopStore { dir, sessions: self.sessions }
    }
}

impl EstopStore<'_> {
    fn dir(&self) -> Result<Option<std::borrow::Cow<'_, std::path::Path>>, Response> {
        if let Some(dir) = self.dir {
            return Ok(Some(dir.into()));
        }
        // Resolve the session fallback only for requests that need the sentinel.
        self.sessions.map(|svc| {
            svc.read_store().map(|store| store.state_dir().to_owned().into())
                .map_err(|_| error(503, "estop_unavailable"))
        }).transpose()
    }

    pub(super) fn active(&self) -> Option<bool> {
        match self.dir() {
            Ok(dir) => dir.as_deref().map(crate::estop::active),
            Err(_) => Some(true),
        }
    }
}

impl Resource<'_> {
    // Both the socket server (including its short-circuit handlers) and the
    // in-process router call this after authentication and body preflight.
    pub(super) fn estop_response(
        self,
        head: &Head<'_>,
        store: EstopStore<'_>,
        events: Option<&crate::sse::EventBus>,
        now: DateTime<Utc>,
    ) -> Option<Response> {
        use crate::estop;
        let admission = head.method == "POST" && matches!(
            self,
            Self::DispatchEvaluate | Self::Delegates | Self::WakePoll
                | Self::ScheduleRun(_) | Self::HookTimerRun(_) | Self::WebPrompt
                | Self::HarnessPrompt | Self::T3Threads | Self::T3Send(_)
                | Self::CoachTick | Self::CustomScriptRun(_) | Self::ColabStart
                | Self::LocalLlmStart | Self::Verify | Self::CoreVerify
                | Self::ProvidersScript | Self::ProvidersTest | Self::PrCiRerun(_)
        );
        if self != Self::Estop && !admission {
            return None;
        }
        let resolved = match store.dir() {
            Ok(Some(dir)) => dir,
            // Stateless route fixtures have no daemon store or executor.
            Ok(None) if admission => return None,
            Ok(None) => return Some(error(503, "estop_unavailable")),
            Err(response) => return Some(response),
        };
        let dir = resolved.as_ref();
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
        let status = estop::status(dir);
        if matches!(head.method, "POST" | "DELETE") && let Some(bus) = events {
            // Use the existing status-refetch marker. Never replace the full reading
            // with a partial snapshot or broadcast the operator's reason.
            bus.publish(crate::sse::LiveEvent::LocalReadingUpdated {
                snapshot: json!({"truncated": true, "reason": "estop_changed",
                    "estop": {"active": status.active}}),
                updated_at: Some(now.to_rfc3339()),
            });
        }
        Some(match result {
            Ok(()) => json_response(200, &json!(status)),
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

    fn assert_error(response: Response, status: u16, code: &str) {
        assert_eq!(response.status, status);
        assert_eq!(serde_json::from_slice::<Value>(&response.body).unwrap()["error"]["code"], code);
    }

    #[test]
    fn estop_requires_local_bearer_even_when_browser_auth_is_enabled() {
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let cookie = format!("{}={}", token.session_cookie(), token.legacy_browser_cookie());
        assert!(token.authorizes_cookie(Some(&cookie)));
        for method in ["GET", "POST", "DELETE"] {
            let reject = |header: &str| {
                let raw = format!("{method} /v1/estop HTTP/1.1\r\nHost: localhost\r\n{header}\r\nContent-Length: 0\r\n\r\n");
                let head = parse_head(raw.as_bytes()).unwrap();
                preflight_head(&head, Some(&token), false, false, true, false).err().unwrap()
            };
            assert_error(reject("Authorization: Peer remote"), 403, "local_session_required");
            assert_eq!(reject(&format!("Cookie: {cookie}")).status, 401);
        }
    }

    #[test]
    fn estop_sse_requests_status_refresh_on_both_mutations() {
        use crate::sse::{EventBus, LiveEvent, RecvOutcome, SseStatusRecovery};
        let tmp = crate::storage::tests::TempDir::new("estop-events");
        let schedules = ScheduleAccess::open(tmp.path());
        let store = RouteServices { schedules: Some(&schedules), ..Default::default() }.estop_store(None);
        let bus = EventBus::new();
        let mut stream = bus.subscribe(None).unwrap();
        for (method, active) in [("POST", true), ("DELETE", false)] {
            let raw = format!("{method} /v1/estop HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
            let head = parse_head(raw.as_bytes()).unwrap();
            let response = Resource::Estop.estop_response(&head, store, Some(&bus), Utc::now()).unwrap();
            assert_eq!(response.status, 200);
            let Some(RecvOutcome::Event(event)) = stream.try_recv() else { panic!("missing update") };
            let LiveEvent::LocalReadingUpdated { snapshot, .. } = &event.event else { panic!("wrong event") };
            assert_eq!(snapshot["estop"]["active"], active);
            assert_eq!(SseStatusRecovery::default().on_event(event.event), Some("/v1/status"));
        }
    }

    #[test]
    fn estop_http_auth_lifecycle_and_admission() {
        let tmp = crate::storage::tests::TempDir::new("estop-api");
        let mut live = crate::live_routes::LiveServices::new();
        live.daemon_dir = Some(tmp.path().to_owned());
        let token = "0123456789abcdef0123456789abcdef";
        let schedules = ScheduleAccess::open(tmp.path());
        let request = |method: &str, path: &str, body: &str, auth: bool| {
            let header = if auth { format!("Authorization: Bearer {token}\r\n") } else { String::new() };
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{header}Content-Length: {}\r\n\r\n{body}",
                body.len()
            );
            route_full(
                raw.as_bytes(),
                &Snapshot { status: &json!({}), providers: &json!({}) },
                RouteServices { live_services: Some(&live), schedules: Some(&schedules), ..Default::default() },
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
        assert_error(request("POST", "/v1/estop", "{", true), 400, "invalid_estop_request");
        assert_error(request("POST", "/v1/estop?x=1", "", true), 400, "estop_query_not_allowed");
        let oversized = " ".repeat(crate::estop::MAX_REQUEST_BYTES + 1);
        assert_eq!(request("POST", "/v1/estop", &oversized, true).status, 413);
        assert_eq!(call("GET", "")["active"], false);
        assert_eq!(call("POST", "")["active"], true);
        let state = call("POST", r#"{"reason":"maintenance"}"#);
        assert_eq!(state["active"], true);
        assert_eq!(state["reason"], "maintenance");
        assert_eq!(state["activated_by"], "local_api");
        assert_eq!(state["scope"], "global");
        assert!(state["activated_at"].is_string());
        assert_eq!(state, call("GET", ""));
        let head = request("HEAD", "/v1/estop", "", true);
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        let paths = [
            "/v1/delegates", "/v1/dispatch/evaluate",
            "/v1/local-llm/start", "/v1/verify", "/v1/cores/verify",
            "/v1/providers/script", "/v1/providers/test", "/v1/prs/one/ci-rerun",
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
        // An unconfigured backend may independently return 503. Exercise a wired
        // schedule route and check admission directly for all other routes.
        assert_eq!(request("POST", "/v1/schedules/nightly/run", "", true).status, 404);
        let store = RouteServices { live_services: Some(&live), ..Default::default() }.estop_store(None);
        for path in paths {
            let raw = format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n");
            let head = parse_head(raw.as_bytes()).unwrap();
            let res = worktree_routes::request_resource(&head).unwrap();
            assert!(res.estop_response(&head, store, None, Utc::now()).is_none(), "{path}");
        }
    }
}
