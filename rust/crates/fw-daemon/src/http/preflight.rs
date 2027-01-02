//! HTTP preflight (extracted from `http.rs`).

use super::*;
use fw_contract::capabilities::{INSUFFICIENT_SCOPE, SCOPED_TOKEN_PREFIX, TokenScope};

pub(super) fn scoped_credential<'a>(head: &Head<'a>) -> Option<&'a str> {
    bearer::bearer_credential(head.authorization)
        .filter(|credential| credential.starts_with(SCOPED_TOKEN_PREFIX))
}

/// `/v1/auth/*` never accepts a scoped token, whatever it holds: signing in and creating the
/// login need the person or the primary bearer.
pub(super) fn deny_scoped_credential(head: &Head<'_>) -> Result<(), Response> {
    scoped_credential(head).map_or(Ok(()), |_| Err(error(403, INSUFFICIENT_SCOPE)))
}

/// The scopes that open a route; any one is enough. Routes not listed need `admin:control`, so
/// a new route starts closed. An empty list means only the primary bearer works.
fn accepted_scopes(res: Resource<'_>, method: &str) -> &'static [TokenScope] {
    use TokenScope::{AdminControl, AdminDeploy, AdminEstop, HookIngest, McpTool, UiRead, WorkerDelegate};
    let read = matches!(method, "GET" | "HEAD");
    match res {
        Resource::HygieneStatus | Resource::HygieneRun | Resource::HygieneConfig => &[],
        Resource::PushRegister | Resource::PushUnregister => &[],
        Resource::Estop => &[AdminEstop],
        Resource::UpdaterStatus | Resource::UpdaterCheck | Resource::UpdaterRemove
        | Resource::UpdaterRestore | Resource::UpdaterRestart(_) => &[AdminDeploy],
        // These handlers check the primary bearer again themselves.
        Resource::Reviews | Resource::Review(_) | Resource::EventsStream | Resource::SyncStream | Resource::HarnessPrompt => &[],
        Resource::RagProbe | Resource::RagThreadsSearch => &[McpTool, HookIngest],
        // Each of these can start, stop or place agent work.
        Resource::Delegates | Resource::Delegate(_) | Resource::DelegateCancel(_)
        | Resource::DelegateLogs(_) | Resource::DispatchT3 | Resource::WebPrompt
        | Resource::ThreadInterrupt(_) => &[WorkerDelegate],
        Resource::Threads | Resource::Schedules | Resource::Schedule(_)
        | Resource::Worktrees | Resource::Worktree(_) if !read => &[WorkerDelegate],
        Resource::Blackboard | Resource::BlackboardAck => &[McpTool],
        Resource::DispatchEvaluate | Resource::BacklogLease => &[McpTool, WorkerDelegate],
        Resource::Backlog | Resource::BacklogSummary | Resource::Pacing | Resource::Projects
        | Resource::Providers | Resource::Status | Resource::UiTheme if read => &[UiRead, McpTool],
        Resource::Capabilities | Resource::DashboardSnapshot | Resource::Doctor
        | Resource::HooksHealth | Resource::Live | Resource::LocalMedia | Resource::MediaProbe | Resource::Ready
        | Resource::RegressionSummary | Resource::T3Attachment(_) | Resource::T3Quota
        | Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
        | Resource::TelemetryResources | Resource::TokenEconomics if read => &[UiRead],
        Resource::ProviderAuth | Resource::RagEngine | Resource::Schedules | Resource::Schedule(_)
        | Resource::Thread(_) | Resource::Threads | Resource::ThreadTail(_)
        | Resource::Worktrees if read => &[McpTool],
        Resource::Devices | Resource::DeviceAction(_) | Resource::DeviceScreenshot(_)
        | Resource::Messages | Resource::MessageAck(_)
        | Resource::PreviewFetch | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare | Resource::PreviewOpen
        | Resource::PreviewScreenshot | Resource::PreviewSnapshot | Resource::PreviewStatus
        | Resource::PrCiLogs(_) | Resource::PrCiRerun(_) | Resource::PrLinkCreate
        | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_)
        | Resource::PrUnlink(_) | Resource::PrUnwatch(_) | Resource::PrWatchCreate
        | Resource::PrWatches
        | Resource::ProjectMemories(_) | Resource::ProjectMemory(..) | Resource::ProjectRules(_)
        | Resource::RagDocument | Resource::ScheduleNotepad(_) | Resource::SecretsRequest
        | Resource::UiTheme => &[McpTool],
        _ => &[AdminControl],
    }
}

/// True when a scoped token opens this request. An invalid or expired one gets 401 and one
/// without a matching scope gets 403. Every other credential returns false, and the primary
/// bearer and cookie rules decide.
pub(super) fn scoped_grant(
    head: &Head<'_>,
    token: Option<&BearerToken>,
    res: Resource<'_>,
) -> Result<bool, Response> {
    let (Some(token), Some(credential)) = (token, scoped_credential(head)) else {
        return Ok(false);
    };
    if is_auth_exempt(res) || token.matches(credential) {
        return Ok(false);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(u64::MAX, |elapsed| elapsed.as_secs());
    let scopes = token
        .verify_scoped(credential, now)
        .ok_or_else(|| error(401, "unauthorized"))?;
    if scopes.allows_any(accepted_scopes(res, head.method)) {
        Ok(true)
    } else {
        Err(error(403, INSUFFICIENT_SCOPE))
    }
}

/// Resources reachable without API bearer, browser cookie, or peer authentication.
pub(super) fn is_auth_exempt(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::Health
            | Resource::WebUiIndex
            | Resource::WebUiSpaFallback
            | Resource::WebUiAsset(_)
            | Resource::WebUiVendorThree(_)
            | Resource::ApkDownload
            | Resource::ApkDownloadNamed(_)
            | Resource::ApkManifest
            | Resource::Healthz
    )
}

/// Validates route existence, Bearer/cookie authentication, allowed HTTP method, and
/// route-specific body size cap from the parsed headers BEFORE reading any POST
/// body bytes from the socket.
pub(super) fn preflight_head<'a>(
    head: &Head<'a>,
    token: Option<&BearerToken>,
    harness_attached: bool,
    web_host_uploads: bool,
    web_host_cookie_auth: bool,
    web_host_spa_fallback: bool,
) -> Result<Resource<'a>, Response> {
    let res = match worktree_routes::request_resource(head) {
        Some(Resource::ImportHandoff) if head.method != "POST" => Resource::Thread("import-handoff"),
        Some(res) => res,
        None if web_host_spa_fallback && is_spa_fallback_path(head.path) => {
            Resource::WebUiSpaFallback
        }
        None => return Err(error(404, "not_found")),
    };
    // A paired browser token is confined to its allowlist before any other auth rule.
    pairing_routes::check_paired_route(token, res, head.method)?;
    let mailbox = matches!(res, Resource::Messages | Resource::MessageAck(_) | Resource::Deliveries(_));
    if mailbox && (auth::peer_id(head).is_some()
        || matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..))))
    {
        return Err(error(403, "bearer_required"));
    }
    // Hook repair rewrites this machine's client configs: a peer session gets an
    // explicit 403 before any other auth rule, never a generic 401.
    if matches!(res, Resource::PushRegister | Resource::PushUnregister
        | Resource::Estop | Resource::HooksRepair | Resource::EfficiencyStatus
        | Resource::HygieneStatus | Resource::HygieneRun | Resource::HygieneConfig
        | Resource::EfficiencyApply | Resource::EfficiencyRollback | Resource::Onboarding(_)
        | Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke)
        && (auth::peer_id(head).is_some()
            || matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..))))
    {
        return Err(error(403, "local_session_required"));
    }
    if res == Resource::SyncStream && token.is_none() {
        return Err(error(401, "unauthorized"));
    }
    let scoped = scoped_grant(head, token, res)?;
    // Configuration and control routes require the private local API bearer even when
    // this listener also accepts browser cookies. Selected dashboard GETs are allowed
    // over authenticated browser sessions; writes remain strictly bearer-only.
    let bearer_only = matches!(
        res,
        Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
            | Resource::HygieneStatus | Resource::HygieneRun | Resource::HygieneConfig
            | Resource::WorktreePrune
            | Resource::ModelDrift(crate::model_drift::routes::DriftRoute::Config)
            | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
            | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_)
            | Resource::ReviewProcess(_)
            | Resource::PushRegister | Resource::PushUnregister
            | Resource::Estop
            | Resource::WakePoll
            | Resource::WakeDelivery
            | Resource::McpConfigs
            | Resource::McpServers
            | Resource::McpServer(_)
            | Resource::CustomScriptRun(_)
            | Resource::HookTimerRun(_)
    ) || (head.method != "GET"
        && matches!(res, Resource::PeerIdentityHost | Resource::PeerIdentityPin
            | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke | Resource::CustomHarnesses
            | Resource::CustomScripts | Resource::CustomScriptsConfig | Resource::CustomScript(_)
            | Resource::HookTimers | Resource::HookTimer(_)
            | Resource::WakeStatus | Resource::Experiments(_)));
    // Only signed-in, non-worker console sessions can use cookie auth here.
    // The general cookie and mutation Origin checks below still apply.
    let mailbox_bearer = mailbox && !(web_host_cookie_auth && prompt_routes::user_input(head, token));
    if !scoped && (bearer_only || mailbox_bearer) && !token.is_some_and(|token| token.authorizes(head.authorization)) {
        return Err(error(401, "unauthorized"));
    }
    // Authentication precedes method and body handling so an unauthenticated
    // client cannot force body buffering or probe protected routes.
    if scoped {
        // The signature, lifetime and scope were checked above.
    } else if matches!(
        res,
        Resource::FilePolicy | Resource::FileCheck | Resource::FileSession | Resource::AgentRules
    ) {
        if !token.is_some_and(|t| {
            t.authorizes(head.authorization)
                || (web_host_cookie_auth
                    && t.authorizes_cookie(head.cookie)
                    && (res == Resource::FileSession
                        || BearerToken::new(&file_session(t))
                            .is_ok_and(|b| b.authorizes(head.authorization))))
        }) {
            return Err(error(401, "unauthorized"));
        }
    } else if let Some(action) = res.local_llm_action() {
        let valid = token.is_some_and(|token| {
            if action == crate::local_llm::Action::Status {
                return authorized(head, token, web_host_cookie_auth);
            }
            token.authorizes(head.authorization)
                || (web_host_cookie_auth
                    && head.authorization.is_some()
                    && token.authorizes_cookie(head.cookie)
                    && BearerToken::new(&local_llm_browser_bearer(token))
                        .is_ok_and(|scoped| scoped.authorizes(head.authorization)))
        });
        if !valid {
            return Err(error(401, "unauthorized"));
        }
    } else if !is_auth_exempt(res)
        && (matches!(
            res,
            Resource::T3Threads | Resource::T3Read(_) | Resource::T3Send(_) | Resource::ThreadContext(_)
                | Resource::IntegrationStatus
                | Resource::AnalyticsScorecard | Resource::AnalyticsExport | Resource::AnalyticsWeeklyDigest
                | Resource::TokenEconomics
                | Resource::TelemetryResources
                | Resource::Peers | Resource::PeerEstop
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
                | Resource::DispatchLedger
                | Resource::LicenseImport
                | Resource::Toggles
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
                | Resource::CodexApiSettings
                | Resource::ProviderPacingMode
                | Resource::WakeStatus | Resource::Experiments(_)
                | Resource::CustomHarnesses
                | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
                | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_)
                | Resource::ReviewProcess(_)
                | Resource::ModelRegistry | Resource::RegistryItem | Resource::RegistryProbe
                | Resource::CustomProviders
                | Resource::CustomProvider(_)
                | Resource::ProviderIngest
                | Resource::CutoverReadiness
                | Resource::SafeConsoleCheck
                | Resource::ProviderAuth
                | Resource::ColabStart
                | Resource::ColabStop
                | Resource::ColabClearLock
                | Resource::ColabSettings
                | Resource::RegressionSummary
                | Resource::Blackboard | Resource::BlackboardAck | Resource::Backlog | Resource::BacklogSummary | Resource::BacklogClose | Resource::BacklogLease | Resource::FeatureRequests
                | Resource::FeatureRequest(_)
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
                | Resource::FleetPeers | Resource::FleetThreads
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
                | Resource::RagPolicy
                | Resource::Cores
                | Resource::Grants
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
                | Resource::ThreadInterrupt(_)
                | Resource::ExportConfigsMd
                | Resource::ExportInfo
                | Resource::ImportService
                | Resource::DiagnosticsExport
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
                | Resource::HookTimers
                | Resource::HookTimer(_)
                | Resource::HookTimerRun(_)
                | Resource::ModelDrift(_) | Resource::Onboarding(_)
                | Resource::HookTimerLogs(_)
                | Resource::UpdaterStatus
                | Resource::UpdaterCheck
                | Resource::UpdaterRemove
                | Resource::UpdaterRestore
                | Resource::UpdaterRestart(_)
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
                | Resource::PreviewHtmlValidate | Resource::PreviewHtmlPrepare
                | Resource::WakeInbox
                | Resource::PrWatches
                | Resource::PrWatchSettings
                | Resource::XWatch
                | Resource::PrWatchCreate
                | Resource::PrUnwatch(_)
                | Resource::PrLinkCreate
                | Resource::PrUnlink(_)
                | Resource::PrCiLogs(_)
                | Resource::PrCiRerun(_)
                | Resource::PrCiHealVerify(_) | Resource::PrCiHealRecordFailure(_)
                | Resource::MergeTrainPlan | Resource::MergeTrainBuild
                | Resource::Approvals
                | Resource::ApprovalDecide(_) | Resource::ApprovalRespond(_) | Resource::ApprovalCheck(_)
                | Resource::RuntimeRequests
                | Resource::RuntimeRequestCancel(_)
                | Resource::RuntimeRequestConsume(_)
                | Resource::Bookmarks | Resource::Skills | Resource::UiTheme
                | Resource::Traces | Resource::Trace(_) | Resource::TracePolicy
                | Resource::RagTelemetry
                | Resource::TeamRoster
                | Resource::TeamInvite
                | Resource::TeamRole
                | Resource::GlassesHud
                | Resource::Attachments
        ) && token.is_none()
            || token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth)))
    {
        return Err(error(401, "unauthorized"));
    }
    if res == Resource::Peers && peers::local_transfer(head)
        && (auth::peer_id(head).is_some() || matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..))))
    {
        return Err(error(403, "local_session_required"));
    }
    if (res == Resource::PeerEstop || (res == Resource::Peers && head.query.is_some() && !peers::local_transfer(head)))
        && !matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..)))
    {
        return Err(error(403, "peer_session_required"));
    }
    // Scoped browser bearers also rely on the session cookie. Only the
    // primary API bearer can authorize a mutation independently of Origin.
    if web_host_cookie_auth
        && matches!(head.method, "POST" | "PATCH" | "PUT" | "DELETE")
        && token.is_some_and(|t| !t.authorizes(head.authorization) && t.authorizes_cookie(head.cookie))
    {
        auth::check_origin(head)?;
    }
    if !method_allowed(res, head.method) {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(res)),
        ));
    }
    if res == Resource::HarnessPrompt {
        if !harness_attached {
            return Err(error(503, "harness_disabled"));
        }
        if token.is_none() {
            return Err(error(503, "harness_requires_auth"));
        }
    }
    if method_carries_body(head.method) {
        let max_body = if res == Resource::Attachments && head.query.is_none()
            && head.content_type.is_none_or(|v| v.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case("application/json"))
        {
            MAX_PROMPT_WITH_IMAGES_BODY_BYTES
        } else {
            max_body_bytes_for(res, web_host_uploads)
        } as u64;
        if let Some(n) = head.content_length {
            if n > max_body {
                return Err(error(413, "payload_too_large"));
            }
            if head.body.len() as u64 > n {
                return Err(error(400, "malformed_request"));
            }
        } else if !head.body.is_empty() {
            return Err(error(400, "missing_content_length"));
        }
    } else if head.content_length.is_some_and(|n| n > 0) || !head.body.is_empty() {
        // GET, HEAD, and other bodyless methods carry no body; bytes after the head
        // are a body or a pipelined request.
        return Err(error(413, "request_body_not_allowed"));
    }
    Ok(res)
}

/// Validate a harness prompt after its bounded body has been read. The socket path
/// performs the service and token gates before reading the body as well.
pub(super) fn harness_preflight<'h>(
    head: &Head<'_>,
    harness: Option<&'h Arc<HarnessService>>,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    cookie_auth_enabled: bool,
) -> Result<(&'h Arc<HarnessService>, PreparedPrompt), Response> {
    if let Some(token) = token
        && !authorized(head, token, cookie_auth_enabled)
    {
        return Err(error(401, "unauthorized"));
    }
    if head.method != "POST" {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::HarnessPrompt)),
        ));
    }
    let Some(service) = harness else {
        return Err(error(503, "harness_disabled"));
    };
    // This endpoint can spend local compute and call an inference server, so it always
    // requires bearer authentication even when an embedded listener has no global token.
    if token.is_none() {
        return Err(error(503, "harness_requires_auth"));
    }
    let prepared = service.prepare_with_sessions(head.body, sessions)?;
    Ok((service, prepared))
}

/// Keep demo traffic away from all real-store handlers, including auth and SSE.
pub(super) fn demo_read(head: &Head<'_>) -> bool {
    matches!(head.method, "GET" | "HEAD")
        && matches!(
            resource(head.path),
            Some(
                Resource::WebUiIndex | Resource::WebUiAsset(_) | Resource::WebUiVendorThree(_) | Resource::Health
                | Resource::Healthz | Resource::Ready | Resource::Live | Resource::Status
                | Resource::Pacing | Resource::Providers | Resource::DashboardSnapshot
            )
        )
}

/// Add setup instructions only after the normal access checks have rejected
/// an unauthenticated browser. API bearer errors retain the generic response.
pub(super) fn browser_rejection(
    rejection: Response,
    head: &Head<'_>,
    token: Option<&BearerToken>,
    cookie_ui: bool,
) -> Response {
    if rejection.status != 401 || !cookie_ui || head.authorization.is_some()
        || !token.is_some_and(|t| t.browser == auth::Browser::RemoteLoginDisabled)
    {
        return rejection;
    }
    let mut response = json_response(401, &json!({
        "schema_version": SCHEMA_VERSION,
        "error": { "code": "unauthorized", "message": auth::REMOTE_LOGIN_HELP },
    }));
    response.headers.push(("WWW-Authenticate", WWW_AUTHENTICATE.into()));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOK: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn mailbox_peer_denied_before_bearer_validation() {
        let mut peer = BearerToken::new(TOK).unwrap();
        peer.browser = auth::Browser::Peer([0; 32], None);
        let local = BearerToken::new(TOK).unwrap();
        for route in ["GET /v1/messages", "POST /v1/messages", "POST /v1/messages/msg-1/ack", "GET /v1/messages/deliveries", "PUT /v1/messages/loop-guard"] {
            for (token, header, status) in [
                (&peer, "Peer synthetic", 403),
                (&peer, "Bearer invalid", 403),
                (&local, "Peer synthetic", 403),
                (&local, "Bearer invalid", 401),
            ] {
                let raw = format!("{route} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: {header}\r\nContent-Length: 0\r\n\r\n");
                let head = parse_head(raw.as_bytes()).unwrap();
                let denied = preflight_head(&head, Some(token), false, false, true, false).err().unwrap();
                assert_eq!(denied.status, status, "{route}");
            }
        }
    }

    /// Status and error code of one request, or `(200, "")` when preflight lets it through.
    fn send(token: Option<&BearerToken>, method: &str, path: &str, credential: &str) -> (u16, String) {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {credential}\r\nContent-Length: 0\r\n\r\n");
        let head = parse_head(raw.as_bytes()).unwrap();
        let result = if auth::is_route(head.path) {
            auth::preflight(&head).map(|_| ())
        } else {
            preflight_head(&head, token, false, false, true, false).map(|_| ())
        };
        result.map_or_else(
            |denied| {
                let body: Value = serde_json::from_slice(&denied.body).unwrap();
                (denied.status, body["error"]["code"].as_str().unwrap().to_owned())
            },
            |()| (200, String::new()),
        )
    }

    fn mint(token: &BearerToken, scopes: &[TokenScope]) -> String {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
        token.mint_scoped(scopes, 60, now).unwrap().to_string()
    }

    #[test]
    fn worker_and_tool_tokens_cannot_reach_control_routes() {
        let token = BearerToken::new(TOK).unwrap();
        let denied = (403, INSUFFICIENT_SCOPE.to_owned());
        for scopes in [&[TokenScope::McpTool][..], &[TokenScope::WorkerDelegate], &[TokenScope::McpTool, TokenScope::WorkerDelegate]] {
            let credential = mint(&token, scopes);
            for (method, path) in [
                ("GET", "/v1/estop"), ("POST", "/v1/estop"), ("DELETE", "/v1/estop"),
                ("GET", "/v1/auth/status"), ("POST", "/v1/auth/init"), ("POST", "/v1/auth/login"),
                ("POST", "/v1/auth/logout"), ("POST", "/v1/auth/reset"), ("POST", "/v1/peers/pairing-code"),
                ("POST", "/v1/mcp/servers"), ("PATCH", "/v1/mcp/servers/docs"), ("DELETE", "/v1/mcp/servers/docs"),
                ("GET", "/v1/packs"), ("POST", "/v1/packs"), ("DELETE", "/v1/packs/one"),
                ("POST", "/v1/updater/check"), ("POST", "/v1/toggles"), ("POST", "/v1/providers/ingest"),
            ] {
                assert_eq!(send(Some(&token), method, path, &credential), denied, "{scopes:?} {method} {path}");
            }
        }
    }

    #[test]
    fn each_scope_opens_its_own_routes_only() {
        use TokenScope::{AdminControl, AdminDeploy, AdminEstop, HookIngest, McpTool, UiRead, WorkerDelegate};
        let token = BearerToken::new(TOK).unwrap();
        for (method, path, accepted) in [
            ("GET", "/v1/status", &[UiRead, McpTool][..]),
            ("GET", "/v1/dashboard/snapshot", &[UiRead]),
            ("GET", "/v1/threads", &[McpTool]),
            ("POST", "/v1/threads", &[WorkerDelegate]),
            ("POST", "/v1/delegates", &[WorkerDelegate]),
            ("POST", "/v1/prompt", &[WorkerDelegate]),
            ("POST", "/v1/messages", &[McpTool]),
            ("POST", "/v1/dispatch/evaluate", &[McpTool, WorkerDelegate]),
            ("GET", "/v1/rag/probe", &[McpTool, HookIngest]),
            ("GET", "/v1/packs", &[AdminControl]),
            ("GET", "/v1/mcp", &[AdminControl]),
            ("GET", "/v1/file-policy", &[AdminControl]),
            ("POST", "/v1/estop", &[AdminEstop]),
            ("POST", "/v1/updater/check", &[AdminDeploy]),
            ("POST", "/v1/reviews", &[]),
            ("GET", "/v1/reviews/abc", &[]),
            ("DELETE", "/v1/worktrees/wt_1", &[WorkerDelegate]),
            ("GET", "/v1/worktrees/wt_1/diff", &[AdminControl]),
            ("POST", "/v1/worktrees/prune", &[AdminControl]),
        ] {
            for scope in TokenScope::ALL {
                let expected = if accepted.contains(&scope) {
                    (200, String::new())
                } else {
                    (403, INSUFFICIENT_SCOPE.to_owned())
                };
                assert_eq!(send(Some(&token), method, path, &mint(&token, &[scope])), expected, "{scope:?} {method} {path}");
            }
        }
    }

    #[test]
    fn scoped_tokens_keep_method_rules_and_fail_closed() {
        let token = BearerToken::new(TOK).unwrap();
        let good = mint(&token, &[TokenScope::UiRead]);
        assert_eq!(send(Some(&token), "GET", "/v1/doctor", &good).0, 200);
        assert_eq!(send(Some(&token), "POST", "/v1/rag/probe", &mint(&token, &[TokenScope::HookIngest])).0, 405);
        let foreign = mint(&BearerToken::new(&"b".repeat(MIN_TOKEN_LEN)).unwrap(), &TokenScope::ALL);
        let expired = token.mint_scoped(&TokenScope::ALL, 60, 1_000).unwrap();
        for bad in [foreign.as_str(), expired.as_str(), &good[..good.len() - 2], SCOPED_TOKEN_PREFIX] {
            assert_eq!(send(Some(&token), "GET", "/v1/status", bad), (401, "unauthorized".into()));
            assert_eq!(send(Some(&token), "GET", "/v1/health", bad).0, 200, "health needs no credential");
        }
        assert_eq!(send(None, "GET", "/v1/doctor", &good).0, 401, "no daemon token to verify with");
        // The primary bearer keeps full access.
        for (method, path) in [("POST", "/v1/estop"), ("GET", "/v1/packs"), ("POST", "/v1/mcp/servers"), ("GET", "/v1/auth/status"), ("POST", "/v1/reviews")] {
            assert_eq!(send(Some(&token), method, path, TOK).0, 200, "{method} {path}");
        }
    }

    #[test]
    fn worktree_handler_accepts_the_scoped_tokens_preflight_admits() {
        use TokenScope::{AdminControl, McpTool, WorkerDelegate};
        let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-scoped");
        let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        svc.create("wt_1", "feat/scoped", None, None).unwrap();
        let token = BearerToken::new(TOK).unwrap();
        let send = |method: &str, path: &str, body: &str, credential: &str| {
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {credential}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            let res = worktree_routes::request_resource(&head).unwrap();
            let admitted = preflight_head(&head, Some(&token), false, false, true, false);
            let response = respond_worktree(res, &head, Some(&svc), Some(&token), true);
            if let Err(denied) = admitted {
                assert_eq!(denied.status, response.status, "{method} {path}");
            }
            response.status
        };
        let prune = r#"{"dry_run":true,"min_idle_secs":60}"#;
        let create = r#"{"id":"wt_2","branch":"feat/scoped-two"}"#;
        for (method, path, body, scope, status) in [
            ("GET", "/v1/worktrees", "", McpTool, 200),
            ("GET", "/v1/worktrees", "", WorkerDelegate, 403),
            ("GET", "/v1/worktrees/wt_1/diff", "", AdminControl, 200),
            ("GET", "/v1/worktrees/wt_1/diff", "", WorkerDelegate, 403),
            ("POST", "/v1/worktrees/prune", prune, WorkerDelegate, 403),
            ("POST", "/v1/worktrees/prune", prune, AdminControl, 200),
            ("POST", "/v1/worktrees", create, McpTool, 403),
            ("POST", "/v1/worktrees", create, WorkerDelegate, 201),
            ("DELETE", "/v1/worktrees/wt_1", "", McpTool, 403),
            ("DELETE", "/v1/worktrees/wt_1", "", WorkerDelegate, 200),
        ] {
            assert_eq!(send(method, path, body, &mint(&token, &[scope])), status, "{scope:?} {method} {path}");
        }
        let expired = token.mint_scoped(&TokenScope::ALL, 60, 1_000).unwrap();
        assert_eq!(send("GET", "/v1/worktrees", "", &expired), 401);
        assert_eq!(send("GET", "/v1/worktrees", "", TOK), 200);
    }

    #[test]
    fn remote_login_disabled_explains_setup_only_on_browser_routes() {
        let token = BearerToken::new(TOK).unwrap();
        let raw = b"GET /v1/projects HTTP/1.1\r\nHost: office.example.ts.net:8444\r\n\r\n";
        let head = parse_head(raw).unwrap();
        let denied = auth::scoped(&token, None, &head, raw, "loopback", 1).unwrap();
        let rejection = |token: &BearerToken, web| {
            let err = preflight_head(&head, Some(token), false, false, web, false).err().unwrap();
            browser_rejection(err, &head, Some(token), web)
        };
        let response = rejection(&denied, true);
        assert_eq!(response.status, 401);
        assert_eq!(response.header("WWW-Authenticate"), Some("Bearer"));
        assert_eq!(response.header("Cache-Control"), Some("no-store"));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"]["code"], "unauthorized");
        let hint = body["error"]["message"].as_str().unwrap();
        assert!(hint.contains("http://127.0.0.1:39180"));
        assert!(hint.contains("Settings") && hint.contains("Login"));
        assert!(hint.contains("fleet-watch auth init") && !hint.contains("run fleet-watch"));
        let generic = error(401, "unauthorized").body;
        assert_eq!(rejection(&denied, false).body, generic);
        let bearer = parse_head(b"GET /v1/live HTTP/1.1\r\nHost: office.example.ts.net\r\nAuthorization: Bearer wrong\r\n\r\n").unwrap();
        let response = browser_rejection(error(401, "unauthorized"), &bearer, Some(&denied), true);
        assert_eq!(response.body, generic);
        let signed_out = BearerToken { browser: auth::Browser::Denied, ..token };
        assert_eq!(rejection(&signed_out, true).body, generic);
    }

    #[test]
    fn custom_harnesses_get_allows_browser_cookie_while_writes_require_bearer() {
        let token = BearerToken::new(TOK).unwrap();
        let cookie = format!("Cookie: {}={}\r\n", token.session_cookie(), token.legacy_browser_cookie());

        let get_cookie = format!("GET /v1/harnesses HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{cookie}\r\n");
        let head = parse_head(get_cookie.as_bytes()).unwrap();
        assert!(preflight_head(&head, Some(&token), false, false, true, false).is_ok_and(|r| r == Resource::CustomHarnesses));
        assert_eq!(preflight_head(&head, Some(&token), false, false, false, false).err().unwrap().status, 401);
        assert_eq!(preflight_head(&head, None, false, false, true, false).err().unwrap().status, 401);

        // Wrong Authorization header never falls back to a valid cookie.
        let bad_auth = format!(
            "GET /v1/harnesses HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer wrong\r\n{cookie}\r\n"
        );
        let bad_head = parse_head(bad_auth.as_bytes()).unwrap();
        assert_eq!(preflight_head(&bad_head, Some(&token), false, false, true, false).err().unwrap().status, 401);

        // Writes remain strictly bearer-only even with valid cookie + matching Origin.
        for (method, path) in [("POST", "/v1/harnesses"), ("DELETE", "/v1/harnesses?id=example")] {
            let raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nOrigin: http://127.0.0.1:7777\r\n{cookie}\r\n"
            );
            let head = parse_head(raw.as_bytes()).unwrap();
            assert_eq!(preflight_head(&head, Some(&token), false, false, true, false).err().unwrap().status, 401, "{method}");

            let bearer_raw = format!(
                "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {TOK}\r\n\r\n"
            );
            let bearer_head = parse_head(bearer_raw.as_bytes()).unwrap();
            assert!(preflight_head(&bearer_head, Some(&token), false, false, true, false).is_ok_and(|r| r == Resource::CustomHarnesses), "{method}");
        }
    }

    #[test]
    fn token_efficiency_is_authenticated_local_only() {
        let token = BearerToken::new(TOK).unwrap();
        for (action, method, wrong) in [
            ("status", "GET", "POST"), ("apply", "POST", "GET"), ("rollback", "POST", "GET"),
        ] {
            let check = |verb: &str, auth: &str| {
                let raw = format!(
                    "{verb} /v1/token-efficiency/{action} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: {auth} {TOK}\r\n\r\n"
                );
                let head = parse_head(raw.as_bytes()).unwrap();
                preflight_head(&head, Some(&token), false, false, false, false)
                    .err().map(|err| err.status)
            };
            assert_eq!(check(method, "Bearer"), None);
            assert_eq!(check(wrong, "Bearer"), Some(405));
            assert_eq!(check(method, "Peer"), Some(403));
            assert_eq!(check(method, "Invalid"), Some(401));
            let raw = format!("{method} /v1/token-efficiency/{action} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n");
            let bearer = format!("{raw}Authorization: Bearer {TOK}\r\n\r\n");
            let head = parse_head(bearer.as_bytes()).unwrap();
            let paired = BearerToken { browser: auth::Browser::Paired([1; 32]), ..BearerToken::new(TOK).unwrap() };
            for (credential, status) in [(None, 401), (Some(&paired), 403)] {
                assert_eq!(preflight_head(&head, credential, false, false, true, false).err().unwrap().status, status);
            }
            if method == "POST" {
                for origin in ["", "Origin: http://127.0.0.1:7778\r\n"] {
                    let cookie = format!("{raw}{origin}Cookie: {}={}\r\n\r\n", token.session_cookie(), token.legacy_browser_cookie());
                    let head = parse_head(cookie.as_bytes()).unwrap();
                    assert_eq!(preflight_head(&head, Some(&token), false, false, true, false).err().unwrap().status, 403);
                }
            }
        }
    }

    #[test]
    fn hooks_repair_is_local_session_only_and_health_is_read_only() {
        let token = BearerToken::new(TOK).unwrap();
        let raw = |method: &str, path: &str| {
            let len = if method == "POST" { 2 } else { 0 };
            format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {TOK}\r\nContent-Length: {len}\r\n\r\n")
        };
        let repair = raw("POST", "/v1/hooks/repair");
        let head = parse_head(repair.as_bytes()).unwrap();
        assert!(preflight_head(&head, Some(&token), false, false, false, false).is_ok_and(|r| r == Resource::HooksRepair));
        let peer = repair.replace("Authorization: Bearer ", "Authorization: Peer ");
        let peer_head = parse_head(peer.as_bytes()).unwrap();
        let err = preflight_head(&peer_head, Some(&token), false, false, false, false).err().unwrap();
        assert_eq!(err.status, 403);
        assert!(String::from_utf8_lossy(&err.body).contains("local_session_required"));
        let health = raw("GET", "/v1/hooks/health");
        let head = parse_head(health.as_bytes()).unwrap();
        assert!(preflight_head(&head, Some(&token), false, false, false, false).is_ok_and(|r| r == Resource::HooksHealth));
        for (method, path) in [("POST", "/v1/hooks/health"), ("GET", "/v1/hooks/repair")] {
            let wrong = raw(method, path);
            let head = parse_head(wrong.as_bytes()).unwrap();
            assert_eq!(preflight_head(&head, Some(&token), false, false, false, false).err().unwrap().status, 405, "{method} {path}");
        }
    }
}
