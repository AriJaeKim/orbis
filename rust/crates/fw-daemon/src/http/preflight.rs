//! HTTP preflight (extracted from `http.rs`).

use super::*;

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
    if matches!(res, Resource::Estop | Resource::HooksRepair | Resource::EfficiencyStatus
        | Resource::EfficiencyApply | Resource::EfficiencyRollback
        | Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke)
        && (auth::peer_id(head).is_some()
            || matches!(token.map(|t| &t.browser), Some(auth::Browser::Peer(..))))
    {
        return Err(error(403, "local_session_required"));
    }
    // Configuration and control routes require the private local API bearer even when
    // this listener also accepts browser cookies. Selected dashboard GETs are allowed
    // over authenticated browser sessions; writes remain strictly bearer-only.
    let bearer_only = matches!(
        res,
        Resource::WorktreePrune
            | Resource::ModelDrift(crate::model_drift::routes::DriftRoute::Config)
            | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
            | Resource::PackWaivers(_) | Resource::PackRemovals | Resource::PackRemoval(_)
            | Resource::ReviewProcess(_)
            | Resource::Estop
            | Resource::WakePoll
            | Resource::WakeDelivery
            | Resource::McpConfigs
            | Resource::McpServers
            | Resource::McpServer(_)
    ) || (head.method != "GET"
        && matches!(res, Resource::PeerIdentityHost | Resource::PeerIdentityPin
            | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke | Resource::CustomHarnesses | Resource::WakeStatus | Resource::Experiments(_)));
    // Only signed-in, non-worker console sessions can use cookie auth here.
    // The general cookie and mutation Origin checks below still apply.
    let mailbox_bearer = mailbox && !(web_host_cookie_auth && prompt_routes::user_input(head, token));
    if (bearer_only || mailbox_bearer) && !token.is_some_and(|token| token.authorizes(head.authorization)) {
        return Err(error(401, "unauthorized"));
    }
    // Authentication precedes method and body handling so an unauthenticated
    // client cannot force body buffering or probe protected routes.
    if matches!(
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
    } else if !matches!(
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
        && (matches!(
            res,
            Resource::T3Threads | Resource::T3Read(_) | Resource::T3Send(_) | Resource::IntegrationStatus
                | Resource::TokenEconomics
                | Resource::TelemetryResources
                | Resource::Peers
                | Resource::PeerIdentity | Resource::PeerIdentityHost | Resource::PeerIdentityPin | Resource::PeerIdentityRotate | Resource::PeerIdentityRevoke
                | Resource::DelegationBalance
                | Resource::SlotRefillPools
                | Resource::DelegationBalancePolicy
                | Resource::TailscaleStatus
                | Resource::Doctor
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
                | Resource::Backlog | Resource::BacklogSummary | Resource::BacklogClose | Resource::BacklogLease | Resource::FeatureRequests
                | Resource::FeatureRequest(_)
                | Resource::Projects
                | Resource::Project(_) | Resource::ProjectRules(_)
                | Resource::ProjectMemories(_) | Resource::ProjectMemory(_, _)
                | Resource::ProjectDesignDoc(_)
                | Resource::MemoryFiles
                | Resource::MemoryFile(_)
                | Resource::WorkspaceTree
                | Resource::LocalMedia
                | Resource::T3Attachment(_)
                | Resource::WorkspaceFile
                | Resource::WorkspaceGit
                | Resource::Live
                | Resource::FleetPeers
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
                | Resource::ModelDrift(_)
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
                | Resource::PreviewHtmlValidate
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
                | Resource::Approvals
                | Resource::ApprovalDecide(_)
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
    if res == Resource::Peers && head.query.is_some() && !peers::local_transfer(head)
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
        let max_body = max_body_bytes_for(res, web_host_uploads) as u64;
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
