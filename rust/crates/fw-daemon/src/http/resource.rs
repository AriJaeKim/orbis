//! Resources recognized by the loopback HTTP router.
use super::*;
mod estop_input;
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Resource<'a> {
    Approvals,
    ApprovalDecide(&'a str), ApprovalRespond(&'a str), ApprovalCheck(&'a str),
    RuntimeRequests,
    RuntimeRequestCancel(&'a str),
    RuntimeRequestConsume(&'a str),
    Bookmarks,
    Skills,
    UiTheme,
    Traces,
    Trace(&'a str),
    TracePolicy,
    RagTelemetry,
    TeamRoster,
    TeamInvite,
    TeamRole,
    GlassesHud,
    Health,
    Capabilities,
    PushRegister,
    PushUnregister,
    Estop,
    PeerEstop,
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
    AnalyticsScorecard,
    AnalyticsExport,
    AnalyticsWeeklyDigest,
    TokenEconomics,
    TelemetryResources,
    Peers,
    PeerIdentity,
    PeerIdentityHost,
    PeerIdentityPin,
    PeerIdentityRotate,
    PeerIdentityRevoke,
    DelegationBalance,
    DelegationBalancePolicy,
    SlotRefillPools,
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
    PackWaivers(&'a str),
    PackRemovals,
    PackRemoval(&'a str),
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
    ThreadContext(&'a str),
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
    HygieneStatus, HygieneRun, HygieneConfig,
    WorktreePrune,
    Worktrees,
    Worktree(&'a str),
    WorktreeDiff(&'a str),
    Reviews,
    Review(&'a str),
    Blackboard,
    BlackboardAck,
    Backlog,
    BacklogClose,
    BacklogLease,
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
    /// `GET`/`PUT`/`DELETE /v1/schedules/{id}/notepad`.
    ScheduleNotepad(&'a str),
    /// `GET /v1/schedules/incidents`.
    ScheduleIncidents,
    /// `PATCH /v1/schedules/incidents/{id}`.
    ScheduleIncident(i64),
    /// `GET /v1/schedules/{id}/runs/{number}/artifact`.
    ScheduleArtifact(&'a str, u64),
    /// `GET`/`POST /v1/schedules/blueprints`.
    ScheduleBlueprints,
    /// `PUT`/`DELETE /v1/schedules/blueprints/{id}`.
    ScheduleBlueprint(&'a str),
    /// `POST /v1/schedules/blueprints/{id}/instantiate`.
    ScheduleBlueprintInstantiate(&'a str),
    /// `GET /v1/prompt/budget`.
    PromptBudget,
    /// `GET`/`POST /v1/hook-timers`.
    HookTimers,
    /// `GET`/`PATCH`/`DELETE /v1/hook-timers/{id}`.
    HookTimer(&'a str),
    /// `POST /v1/hook-timers/{id}/run`.
    HookTimerRun(&'a str),
    /// `GET /v1/hook-timers/{id}/logs`.
    HookTimerLogs(&'a str),
    EventsStream,
    SyncStream,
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
    HooksWriteScan,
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
    LocalMedia, MediaProbe,
    T3Attachment(&'a str),
    WorkspaceFile,
    WorkspaceGit,
    Live,
    FleetPeers,
    FleetThreads,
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
    Onboarding(crate::http::onboarding::OnboardingRoute),
    ExportConfigsMd,
    ExportInfo,
    ImportService,
    DiagnosticsBinaries,
    DiagnosticsExport,
    UpdaterStatus,
    UpdaterCheck,
    UpdaterRemove,
    UpdaterRestore,
    UpdaterRestart(crate::updater_restart_routes::RestartRoute),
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
    PreviewSnapshot,
    PreviewFetch,
    PreviewHtmlValidate, PreviewHtmlPrepare,
    /// `GET /v1/threads/{id}/tail`.
    ThreadTail(&'a str),
    /// `GET /v1/wake/inbox`: structured wake events (delegate completions, PR updates).
    WakeInbox,
    /// `GET|HEAD|POST /v1/messages`: unified cross-provider thread mailbox.
    Messages,
    /// `POST /v1/messages/{id}/ack`: acknowledge a mailbox envelope.
    MessageAck(&'a str),
    /// Delivery ledger, dead targets and loop limits under `/v1/messages/`.
    Deliveries(misc_routes::DeliveryRoute<'a>),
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
    /// `POST /v1/prs/{id}/ci-heal/verify` & `POST /v1/prs/{id}/ci-heal/record-failure`.
    PrCiHealVerify(&'a str), PrCiHealRecordFailure(&'a str),
    /// `POST /v1/merge-train/plan`.
    MergeTrainPlan,
    /// `POST /v1/merge-train/build`.
    MergeTrainBuild,
}

/// Keep the socket path, in-process router and status readback on one sentinel.
#[derive(Clone, Copy)]
pub(super) struct EstopStore<'a> {
    dir: Option<&'a std::path::Path>,
    live_clarify: bool,
    sessions: Option<&'a SessionService>,
    live: Option<&'a crate::live_routes::LiveServices>,
    web_host: Option<&'a WebHostConfig>,
}

impl<'a> RouteServices<'a> {
    pub(super) fn estop_store(&self, rw: Option<&'a RwOptions>) -> EstopStore<'a> {
        let dir = rw.map(|r| r.daemon_dir.as_path())
            .or_else(|| self.web_host?.core_dir.as_deref())
            .or_else(|| self.live_services?.daemon_dir.as_deref())
            .or_else(|| self.wake_router.map(|router| router.state_dir()))
            .or_else(|| self.clarify_backend.and_then(|backend| backend.state_dir()))
            .or_else(|| self.rag_policy.map(RagPolicyStore::state_dir))
            .or_else(|| self.modular_choices.map(|s| s.state_dir()))
            .or_else(|| self.toggles.map(ToggleStore::state_dir))
            .or_else(|| self.auto_policy.map(|s| s.state_dir()))
            .or_else(|| self.schedules?.state_dir())
            .or_else(|| self.custom_scripts.map(CustomScriptsStore::state_dir))
            .or_else(|| self.ad_hoc.map(AdHocStore::state_dir))
            .or_else(|| self.colab?.state_dir())
            .or_else(|| self.custom_providers.map(CustomProviderStore::state_dir))
            .or_else(|| self.provider_eval.map(ProviderEvalStore::state_dir))
            .or_else(|| self.hook_timers?.service()?.store().state_dir())
            .or_else(|| self.web_host?.task_routing_toggles.as_ref().map(ToggleStore::state_dir));
        EstopStore {
            dir,
            live_clarify: self.clarify_backend.is_some(),
            sessions: self.sessions,
            live: self.live_services,
            web_host: self.web_host,
        }
    }
}

impl EstopStore<'_> {
    pub(super) fn dir(&self) -> Result<Option<std::borrow::Cow<'_, std::path::Path>>, Response> {
        if let Some(dir) = self.dir {
            return Ok(Some(dir.into()));
        }
        // Resolve the session fallback only for requests that need the sentinel.
        if self.sessions.is_none() && let Some(host) = self.web_host {
            return host.prompt_state_dir()
                .map(|dir| dir.map(Into::into))
                .map_err(|_| error(503, "estop_unavailable"));
        }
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
    pub(super) fn estop_response<'a>(
        self,
        head: &Head<'_>,
        store: EstopStore<'_>,
        events: Option<&crate::sse::EventBus>,
        now: DateTime<Utc>,
        signer: impl FnOnce() -> Result<&'a crate::peer_identity::VerifiedPeerRequest, Response>,
    ) -> Option<Response> {
        use crate::estop;
        let live_clarify = self == Self::Clarify && store.live_clarify;
        let admission = head.method == "POST" && (live_clarify || matches!(
            self,
            Self::DispatchEvaluate | Self::Delegates | Self::WakePoll
                | Self::ScheduleRun(_) | Self::HookTimerRun(_) | Self::WebPrompt
                | Self::HarnessPrompt | Self::T3Threads | Self::T3Send(_) | Self::ApprovalRespond(_)
                | Self::CoachTick | Self::CustomScriptRun(_) | Self::ColabStart
                | Self::AdHocThreads | Self::Transcribe | Self::ModelRefresh | Self::RegistryProbe
                | Self::LocalLlmStart | Self::Verify | Self::CoreVerify
                | Self::DeviceAction(_) | Self::DeviceScreenshot(_) | Self::PreviewScreenshot
                | Self::PreviewSnapshot | Self::PreviewFetch
                | Self::SecretsRequest | Self::SecretsSubmit(_) | Self::SecretsConsume(_)
                | Self::RagSync | Self::RagRebuild
                | Self::ProviderIngest | Self::ProviderEval
                | Self::ProvidersScript | Self::ProvidersTest | Self::PrCiRerun(_) | Self::PrCiHealVerify(_) | Self::PrCiHealRecordFailure(_)
                | Self::MergeTrainPlan | Self::MergeTrainBuild
        ) || (self == Self::PromptSteer && !estop_input::steer_ack(head.body)));
        if !matches!(self, Self::Estop | Self::PeerEstop) && !admission {
            return None;
        }
        let resolved = match store.dir() {
            Ok(Some(dir)) => dir,
            Ok(None) => return Some(error(503, "estop_unavailable")),
            Err(response) => return Some(response),
        };
        let dir = resolved.as_ref();
        if admission {
            return estop::active(dir).then(|| error(503, estop::BLOCKED));
        }
        let estop_input::EstopInput { reason, expected } = match estop_input::parse(self, head) {
            Ok(input) => input,
            Err(response) => return Some(response),
        };
        let mutation = matches!(head.method, "POST" | "DELETE");
        let result = if self == Self::PeerEstop {
            if head.method != "POST" { return Some(error(405, "method_not_allowed")); }
            let peer = match signer() {
                Ok(peer) => peer,
                Err(response) => return Some(response),
            };
            estop::audit::engage_peer(dir, peer, reason, now)
        } else if let Some((at, by)) = expected {
            match estop::audit::clear_if_current(dir, &at, &by, now) {
                Err(err) if err.kind() == std::io::ErrorKind::InvalidInput => {
                    return Some(error(409, "estop_changed"));
                }
                result => result,
            }
        } else if mutation {
            estop::audit::mutate(dir, head.method == "POST", reason, now)
        } else {
            Ok(estop::status(dir))
        };

        if mutation && let Some(live) = store.live {
            live.invalidate_live_cache();
        }
        if mutation && let Some(bus) = events {
            estop::notify(bus, result.as_ref().map_or_else(|_| estop::active(dir), |s| s.active));
        }
        Some(match result {
            Ok(status) => json_response(200, &json!(status)),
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
    fn estop_delete_missing_directory_returns_store_error() {
        let tmp = crate::storage::tests::TempDir::new("estop-delete-missing");
        let mut live = crate::live_routes::LiveServices::new();
        live.daemon_dir = Some(tmp.path().join("missing"));
        let store = RouteServices { live_services: Some(&live), ..Default::default() }.estop_store(None);
        let head = parse_head(b"DELETE /v1/estop HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").unwrap();
        let response = Resource::Estop.estop_response(&head, store, None, Utc::now(), || unreachable!()).unwrap();
        assert_error(response, 503, "estop_store_error");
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
            let response = Resource::Estop.estop_response(&head, store, Some(&bus), Utc::now(), || unreachable!()).unwrap();
            assert_eq!(response.status, 200);
            let Some(RecvOutcome::Event(event)) = stream.try_recv() else { panic!("missing update") };
            let LiveEvent::LocalReadingUpdated { snapshot, .. } = &event.event else { panic!("wrong event") };
            assert_eq!(snapshot["estop"]["active"], active);
            let mut recovery = SseStatusRecovery::default();
            assert_eq!(recovery.on_event(event.event), Some("/v1/status"));
            let fetched = json_response(200, &json!({
                "schema_version": SCHEMA_VERSION,
                "status": {"updated_at": "2020-01-01T00:00:00Z"},
                "estop": {"active": store.active().unwrap()}
            }));
            assert_eq!(recovery.finish_fetch(Some(&fetched)), None);
            let reading = recovery.reading().unwrap();
            assert!(!reading.stale);
            assert_eq!(reading.snapshot["estop"]["active"], active);
            assert_eq!(recovery.finish_fetch(Some(&fetched)), None);
        }
    }

    #[test]
    fn estop_refuses_ad_hoc_detached_before_any_record_or_execution() {
        let dir = crate::storage::tests::TempDir::new("adhoc-estop");
        let store = AdHocStore::new(dir.path());
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
        let req = serde_json::from_value(json!({"prompt": "go"})).unwrap();
        crate::estop::engage(dir.path(), None, Utc::now()).unwrap();
        let result = store.spawn_detached(req, &snap, None, None, None, Utc::now());
        assert!(matches!(result, Err(crate::ad_hoc::AdHocError::ManagedPolicy(503, crate::estop::BLOCKED))));
        assert_eq!(store.active_workers(), 0);
        assert!(!store.store_path().exists());
        crate::estop::clear(dir.path()).unwrap();
    }

    #[test]
    fn estop_standalone_wake_router_uses_its_own_directory() {
        let state = crate::storage::tests::TempDir::new("wake-estop");
        let dir = state.path();
        let config = crate::wake_router::WakeConfig::from_config(&json!({"daemon_wake_router": {
            "enabled": true, "channels": {"team": "channel.md"}, "subscribers": {"review": {}}
        }}), dir).unwrap();
        let router = crate::wake_router::WakeRouter::open(config, dir).unwrap();
        let services = RouteServices { wake_router: router.as_ref(), ..Default::default() };
        let store = services.estop_store(None);
        let head = parse_head(b"POST /v1/wake/poll HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\n\r\n").unwrap();
        let poll = || Resource::WakePoll.estop_response(&head, store, None, Utc::now(), || unreachable!());
        assert!(poll().is_none());
        crate::estop::engage(dir, None, Utc::now()).unwrap();
        assert_error(poll().unwrap(), 503, crate::estop::BLOCKED);
        crate::estop::clear(dir).unwrap();
        assert!(poll().is_none());
    }

    #[test]
    fn estop_resolves_standalone_executable_services() {
        let tmp = crate::storage::tests::TempDir::new("estop-services");
        let scripts = CustomScriptsStore::new(tmp.path());
        let colab: Arc<dyn ColabController> = Arc::new(crate::colab_routes::LocalColabController::new(
            tmp.path(), tmp.path().join("toggles.json"), Arc::new(crate::colab_routes::StdColabProcessRunner),
        ));
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
        let request = |path: &str| format!(
            "POST {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: 0\r\n\r\n"
        );
        let now = Utc::now();
        crate::estop::engage(tmp.path(), None, now).unwrap();
        let run = request("/v1/custom-scripts/echo_one/run");
        assert_error(route_with_custom_scripts(run.as_bytes(), &snap, Some(&scripts), Some(&token), now),
            503, crate::estop::BLOCKED);
        let hooks = HookTimerAccess::open(tmp.path());
        let timer = request("/v1/hook-timers/ht-test/run");
        assert_error(route_with_hook_timers(timer.as_bytes(), &snap, Some(&hooks), Some(&token), now),
            503, crate::estop::BLOCKED);
        let threads = crate::threads::ThreadStore::open(tmp.path()).unwrap();
        let host = WebHostConfig::new().with_prompt_threads(Arc::new(std::sync::Mutex::new(threads)));
        let mut toggles = WebHostConfig::new();
        toggles.task_routing_toggles = Some(ToggleStore::new(tmp.path()));
        let prompt = request("/v1/prompt");
        for web in [&host, &toggles] {
            assert_error(route_with_web_host(prompt.as_bytes(), &snap, web, Some(&token), now),
                503, crate::estop::BLOCKED);
        }
        assert_error(route_with_web_host(prompt.as_bytes(), &snap, &WebHostConfig::new(), Some(&token), now),
            503, "estop_unavailable");
        let start = request("/v1/colab/start");
        assert_error(route_with_colab(start.as_bytes(), &snap, Some(&colab), Some(&token), now),
            503, crate::estop::BLOCKED);
        crate::estop::clear(tmp.path()).unwrap();
    }

    #[test]
    fn estop_provider_eval_never_invokes_probe_runner() {
        use crate::provider_eval::{ProbeOutcome, ProbeRequest, ProbeRunner};
        struct NoProbe;
        impl ProbeRunner for NoProbe {
            fn run_probe(&self, _: &ProbeRequest) -> ProbeOutcome {
                panic!("ESTOP must prevent probe execution")
            }
        }
        let dir = crate::storage::tests::TempDir::new("estop-eval");
        let store = ProviderEvalStore::with_runner(dir.path(), Arc::new(NoProbe));
        let now = Utc::now();
        crate::estop::engage(dir.path(), None, now).unwrap();
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
        let body = r#"{"provider":"anthropic","model":"claude-sonnet-4","skip":false}"#;
        let raw = format!("POST /v1/providers/eval HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        assert_error(route_with_provider_eval(raw.as_bytes(), &snap, Some(&store), Some(&token), now),
            503, crate::estop::BLOCKED);
        crate::estop::clear(dir.path()).unwrap();
    }

    #[test]
    fn estop_store_error_invalidates_live_cache() {
        let tmp = crate::storage::tests::TempDir::new("estop-cache");
        let live = crate::live_routes::LiveServices::new().with_daemon_dir(tmp.path())
            .with_snapshot_cache_ttl(std::time::Duration::from_secs(60));
        let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
        let snap = Snapshot { status: &json!({}).into(), providers: &json!({}) };
        let request = |method: &str, path: &str| {
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\nContent-Length: 0\r\n\r\n"
            );
            route_with_live_services(raw.as_bytes(), &snap, Some(&live), Some(&token), Utc::now())
        };
        assert_eq!(request("GET", "/v1/live").status, 200);
        assert_eq!(request("GET", "/v1/live").status, 200);
        assert_eq!(live.snapshot_cache_stats(), (1, 1));
        std::fs::create_dir(tmp.path().join("ESTOP")).unwrap();
        assert_error(request("POST", "/v1/estop"), 503, "estop_store_error");
        assert!(crate::estop::active(tmp.path()));
        assert_eq!(request("GET", "/v1/live").status, 200);
        assert_eq!(live.snapshot_cache_stats(), (1, 2));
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
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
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
            "/v1/delegates", "/v1/dispatch/evaluate", "/v1/adhoc", "/v1/transcribe",
            "/v1/models/refresh", "/v1/models/probe", "/v1/models/registry/probe",
            "/v1/local-llm/start", "/v1/verify", "/v1/cores/verify",
            "/v1/providers/script", "/v1/providers/test", "/v1/prs/one/ci-rerun", "/v1/prs/one/ci-heal/verify", "/v1/prs/one/ci-heal/record-failure",
            "/v1/merge-train/plan", "/v1/merge-train/build",
            "/v1/devices/demo/action", "/v1/devices/demo/screenshot", "/v1/preview/screenshot",
            "/v1/preview/snapshot", "/v1/preview/fetch",
            "/v1/rag/sync", "/v1/rag/rebuild",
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
            assert!(res.estop_response(&head, store, None, Utc::now(), || unreachable!()).is_none(), "{path}");
        }
    }

    #[test]
    fn estop_audit_trail_survives_clear_and_records_failures() {
        let tmp = crate::storage::tests::TempDir::new("estop-http-audit");
        let dir = tmp.path().join("daemon");
        let live = crate::live_routes::LiveServices::new().with_daemon_dir(&dir);
        let token = "0123456789abcdef0123456789abcdef";
        let send = |method: &str, body: &str| {
            let raw = format!(
                "{method} /v1/estop HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            route_with_live_services(
                raw.as_bytes(),
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
                Some(&live),
                Some(&BearerToken::new(token).unwrap()),
                Utc::now(),
            )
        };
        assert_eq!(send("POST", r#"{"reason":"incident\n42"}"#).status, 200);
        assert_eq!(send("DELETE", "").status, 200);
        // Simulate a failed engage when ESTOP is replaced by a directory.
        std::fs::create_dir(dir.join("ESTOP")).unwrap();
        assert_error(send("POST", r#"{"reason":"blocked"}"#), 503, "estop_store_error");

        let raw_log = std::fs::read_to_string(dir.join(crate::estop::audit::AUDIT_FILE)).unwrap();
        let rows: Vec<Value> = raw_log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 4, "{rows:?}");
        assert_eq!((rows[0]["action"].as_str(), rows[0]["outcome"].as_str(), rows[0]["reason"].as_str()),
            (Some("engage"), Some("ok"), Some("incident 42")));
        assert_eq!(rows[1]["outcome"], "intent");
        assert_eq!((rows[2]["action"].as_str(), rows[2]["outcome"].as_str(), rows[2]["active"].as_bool()),
            (Some("clear"), Some("ok"), Some(false)));
        assert_eq!(rows[2]["reason"].as_str(), Some("incident 42"));
        assert_eq!(rows[2]["prior_activated_by"].as_str(), Some("local_api"));
        assert!(rows[2]["prior_activated_at"].is_string());
        assert_eq!((rows[3]["action"].as_str(), rows[3]["outcome"].as_str(), rows[3]["error"].as_str()),
            (Some("engage"), Some("error"), Some("estop_store_error")));

        std::fs::remove_dir(dir.join("ESTOP")).unwrap();
        assert_eq!(send("POST", "").status, 200);
        crate::estop::audit::FAIL_APPEND.set(true);
        assert_error(send("DELETE", ""), 503, "estop_store_error");
        assert!(crate::estop::active(&dir));
        assert!(!crate::estop::audit::FAIL_APPEND.get());

        // Audit write errors must not be silently swallowed: POST still engages fail-closed
        // while surfacing 503, and DELETE refuses to unpause while audit path is redirected.
        std::fs::remove_file(dir.join(crate::estop::audit::AUDIT_FILE)).unwrap();
        std::fs::create_dir(dir.join(crate::estop::audit::AUDIT_FILE)).unwrap();
        assert_error(send("POST", r#"{"reason":"audit-blocked"}"#), 503, "estop_store_error");
        assert!(crate::estop::active(&dir), "POST must still engage fail-closed on audit error");
        assert_error(send("DELETE", ""), 503, "estop_store_error");
        assert!(crate::estop::active(&dir), "DELETE must stay fail-closed when audit path is invalid");
        std::fs::remove_dir(dir.join(crate::estop::audit::AUDIT_FILE)).unwrap();
        assert_eq!(send("DELETE", "").status, 200);
        assert!(!crate::estop::active(&dir));
    }
}
