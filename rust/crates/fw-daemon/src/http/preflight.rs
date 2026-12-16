//! HTTP preflight (extracted from `http.rs`).

use super::*;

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
    // Configuration and control routes require the private local API bearer even when
    // this listener also accepts browser cookies.
    if matches!(
        res,
        Resource::WorktreePrune
            | Resource::Experiments(_)
            | Resource::ModelDrift(crate::model_drift::routes::DriftRoute::Config)
            | Resource::CustomHarnesses
            | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
            | Resource::ReviewProcess(_)
            | Resource::WakeStatus
            | Resource::WakePoll
            | Resource::WakeDelivery
            | Resource::McpConfigs
            | Resource::McpServers
            | Resource::McpServer(_)
    ) && !token.is_some_and(|token| token.authorizes(head.authorization))
    {
        return Err(error(401, "unauthorized"));
    }
    // Authentication precedes method and body handling so an unauthenticated
    // client cannot force body buffering or probe protected routes.
    if matches!(
        res,
        Resource::FilePolicy | Resource::FileCheck | Resource::FileSession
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
                | Resource::DelegationBalance
                | Resource::DelegationBalancePolicy
                | Resource::TailscaleStatus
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
                | Resource::CodexApiSettings
                | Resource::ProviderPacingMode
                | Resource::CustomHarnesses
                | Resource::Packs | Resource::Pack(_) | Resource::PackExport(_)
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
                | Resource::Backlog | Resource::BacklogSummary | Resource::BacklogClose | Resource::FeatureRequests
                | Resource::FeatureRequest(_)
                | Resource::Projects
                | Resource::Project(_) | Resource::ProjectRules(_)
                | Resource::ProjectMemories(_) | Resource::ProjectMemory(_, _)
                | Resource::ProjectDesignDoc(_)
                | Resource::MemoryFiles
                | Resource::MemoryFile(_)
                | Resource::WorkspaceTree
                | Resource::LocalMedia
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
                | Resource::LegacyThreadDetail
                | Resource::ThreadInterrupt(_)
                | Resource::ExportConfigsMd
                | Resource::ExportInfo
                | Resource::ImportService
                | Resource::DiagnosticsExport
                | Resource::Schedules
                | Resource::Schedule(_)
                | Resource::ScheduleRun(_)
                | Resource::ScheduleArtifact(..)
                | Resource::HookTimers
                | Resource::HookTimer(_)
                | Resource::HookTimerRun(_)
                | Resource::ModelDrift(_)
                | Resource::HookTimerLogs(_)
                | Resource::UpdaterStatus
                | Resource::UpdaterCheck
                | Resource::UpdaterRemove
                | Resource::UpdaterRestore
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
                | Resource::PrWatchCreate
                | Resource::PrUnwatch(_)
                | Resource::PrCiLogs(_)
                | Resource::PrCiRerun(_)
                | Resource::Approvals
                | Resource::ApprovalDecide(_)
                | Resource::Bookmarks | Resource::Skills
                | Resource::RagTelemetry
                | Resource::TeamRoster
                | Resource::TeamInvite
                | Resource::TeamRole
                | Resource::GlassesHud
        ) && token.is_none()
            || token.is_some_and(|token| !authorized(head, token, web_host_cookie_auth)))
    {
        return Err(error(401, "unauthorized"));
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
