//! HTTP route builders (extracted from `http.rs`).

use super::*;

pub fn route(raw: &[u8], snap: &Snapshot) -> Response {
    route_with_auth(raw, snap, None)
}

/// Route one complete request head. With `token`, every route except `/v1/health`
/// answers 401 unless the request carries `Authorization: Bearer <token>`. The 401
/// body is fixed and never echoes the presented header. Token economics also
/// answers 401 without a configured token. Reads only the wall clock.
pub fn route_with_auth(raw: &[u8], snap: &Snapshot, token: Option<&BearerToken>) -> Response {
    route_at(raw, snap, token, Utc::now())
}

/// [`route_with_auth`] at a given time. Pure: no sockets, files, clocks or environment.
pub fn route_at(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_with_sessions(raw, snap, None, token, now)
}

/// Route one complete request with an explicit [`RuntimeEnvironment`] reported by
/// `/v1/health` and `/v1/status`.
pub fn route_with_environment(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    environment: RuntimeEnvironment,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            environment,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[derive(Default, Clone, Copy)]
pub(super) struct RouteServices<'a> {
    pub(super) host_memory: Option<MemorySnapshot>,
    pub(super) resource_telemetry: Option<&'a crate::resource_telemetry::ResourceTelemetry>,
    pub(super) workload_balancer: Option<&'a crate::workload_balancer::WorkloadBalancer>,
    pub(super) environment: RuntimeEnvironment,
    pub(super) sessions: Option<&'a SessionService>,
    pub(super) worktrees: Option<&'a WorktreeService>,
    pub(super) harness: Option<&'a Arc<HarnessService>>,
    pub(super) colab: Option<&'a Arc<dyn ColabController>>,
    pub(super) toggles: Option<&'a ToggleStore>,
    pub(super) dispatch_ledger: Option<&'a DispatchLedgerStore>,
    pub(super) modular_choices: Option<&'a ModularChoicesStore>,
    pub(super) rag_policy: Option<&'a RagPolicyStore>,
    pub(super) auto_policy: Option<&'a AutoPolicyStore>,
    pub(super) ad_hoc: Option<&'a AdHocStore>,
    pub(super) custom_scripts: Option<&'a CustomScriptsStore>,
    pub(super) web_host: Option<&'a WebHostConfig>,
    pub(super) feature_requests: Option<&'a FeatureRequestStore>,
    pub(super) feature_request_dispatcher: Option<&'a FeatureRequestDispatcher>,
    pub(super) design_docs: Option<&'a DesignDocStore>,
    pub(super) coach_lessons_path: Option<&'a std::path::Path>,
    pub(super) clarify_backend: Option<&'a Arc<dyn crate::clarify::ClarifyBackend>>,
    pub(super) workspace_roots: Option<&'a crate::workspace_routes::WorkspaceRoots>,
    pub(super) live_services: Option<&'a crate::live_routes::LiveServices>,
    pub(super) tailscale_probe: Option<&'a dyn crate::tailscale::TailscaleProbe>,
    pub(super) standalone_cutover_paths: Option<&'a crate::standalone_cutover_route::StandaloneCutoverPaths>,
    pub(super) schedules: Option<&'a ScheduleAccess>,
    pub(super) wake_router: Option<&'a Arc<crate::wake_router::WakeRouter>>,
    pub(super) hook_timers: Option<&'a HookTimerAccess>,
    pub(super) custom_providers: Option<&'a CustomProviderStore>,
    pub(super) provider_eval: Option<&'a ProviderEvalStore>,
    pub(super) provider_ingest_transport: Option<&'a Arc<dyn ProviderIngestTransport>>,
    pub(super) provider_secret_lookup: Option<&'a Arc<dyn SecretLookup>>,
    pub(super) repo_updater: Option<&'a Arc<RepoUpdater>>,
    pub(super) secrets_prompt: Option<&'a SecretPromptStore>,
    pub(super) preview_sessions: Option<&'a PreviewSessionStore>,
    pub(super) event_bus: Option<&'a crate::sse::EventBus>,
    /// A verified connection and T3 fixture. Real in-process requests have neither, so they can
    /// never act as the owner.
    #[cfg(test)]
    pub(super) owner: Option<(&'a transport::VerifiedTransport, &'a crate::t3_pending::T3Pending)>,
    /// The broker's own tests call the secret handlers without an owner.
    #[cfg(test)]
    pub(super) ungated_secrets: bool,
}

/// Route one complete HTTP/1.1 request with optional [`SessionService`] backing the
/// `/v1/threads*` and `/v1/delegates*` endpoints under the same bearer-auth middleware.
pub fn route_with_sessions(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// [`route_at`] with explicit [`T3QuotaConfig`] overrides for `GET /v1/integrations/t3/quota-source`.
pub fn route_at_with_t3_config(
    raw: &[u8],
    snap: &Snapshot,
    token: Option<&BearerToken>,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    route_full(raw, snap, RouteServices::default(), token, t3_quota, now)
}

/// Route one complete HTTP/1.1 request with optional [`SessionService`] and opt-in
/// [`WorktreeService`] backing `/v1/worktrees*` under the same bearer-auth middleware.
pub fn route_with_services(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            worktrees,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`WebHostConfig`] backing `/`, `/healthz`,
/// `POST /v1/prompt`, and `GET /v1/thread-output`.
pub fn route_with_web_host(
    raw: &[u8],
    snap: &Snapshot,
    web_host: &WebHostConfig,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            web_host: Some(web_host),
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`WebHostConfig`] plus optional
/// [`AutoPolicyStore`] and [`ProviderEvalStore`] backing policy- and capability-aware
/// `"auto"` routing on `POST /v1/prompt`.
pub fn route_with_web_host_and_auto_stores(
    raw: &[u8],
    snap: &Snapshot,
    web_host: &WebHostConfig,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            web_host: Some(web_host),
            auto_policy,
            provider_eval,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional native harness service. When attached,
/// this synchronous helper may perform I/O to the configured loopback inference target.
pub fn route_with_harness(
    raw: &[u8],
    snap: &Snapshot,
    sessions: Option<&SessionService>,
    harness: Option<&Arc<HarnessService>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            sessions,
            harness,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route one complete HTTP/1.1 request with a [`CustomScriptsStore`] backing `/v1/custom-scripts*`.
pub fn route_with_custom_scripts(
    raw: &[u8],
    snap: &Snapshot,
    custom_scripts: Option<&CustomScriptsStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            custom_scripts,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ColabController`] backing `/v1/colab/*`.
pub fn route_with_colab(
    raw: &[u8],
    snap: &Snapshot,
    colab: Option<&Arc<dyn ColabController>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            colab,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`FeatureRequestStore`] backing
/// `/v1/feature-requests*` under the same bearer-auth-first middleware.
pub fn route_with_feature_requests(
    raw: &[u8],
    snap: &Snapshot,
    feature_requests: Option<&FeatureRequestStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            feature_requests,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`HookTimerAccess`] backing `/v1/hook-timers*`.
pub fn route_with_hook_timers(
    raw: &[u8],
    snap: &Snapshot,
    hook_timers: Option<&HookTimerAccess>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            hook_timers,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ToggleStore`] backing `/v1/toggles`.
pub fn route_with_toggles(
    raw: &[u8],
    snap: &Snapshot,
    toggles: Option<&ToggleStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            toggles,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`DispatchLedgerStore`] backing `/v1/dispatch/ledger`.
pub fn route_with_dispatch_ledger(
    raw: &[u8],
    snap: &Snapshot,
    dispatch_ledger: Option<&DispatchLedgerStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            dispatch_ledger,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ProviderEvalStore`] backing
/// `/v1/providers/capabilities`, `/v1/providers/eval`, and `/v1/providers/outcome`.
pub fn route_with_provider_eval(
    raw: &[u8],
    snap: &Snapshot,
    provider_eval: Option<&ProviderEvalStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            provider_eval,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`ModularChoicesStore`] backing
/// `/v1/rag/engine`, `/v1/loops/catalog`, and `/v1/loops/toggle`.
pub fn route_with_modular_choices(
    raw: &[u8],
    snap: &Snapshot,
    modular_choices: Option<&ModularChoicesStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            modular_choices,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`AutoPolicyStore`] backing
/// `/v1/auto/policy` and `/v1/auto/classify`.
pub fn route_with_auto_policy(
    raw: &[u8],
    snap: &Snapshot,
    auto_policy: Option<&AutoPolicyStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            auto_policy,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`DesignDocStore`] backing
/// `/v1/projects/{id}/design-doc`.
pub fn route_with_design_docs(
    raw: &[u8],
    snap: &Snapshot,
    design_docs: Option<&DesignDocStore>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            design_docs,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional Coach lessons snapshot path backing
/// `GET`/`HEAD /v1/coach/lessons`.
pub fn route_with_coach_lessons(
    raw: &[u8],
    snap: &Snapshot,
    coach_lessons_path: Option<&std::path::Path>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            coach_lessons_path,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`crate::clarify::ClarifyBackend`]
/// backing `POST /v1/clarify`.
pub fn route_with_clarify_backend(
    raw: &[u8],
    snap: &Snapshot,
    clarify_backend: Option<&Arc<dyn crate::clarify::ClarifyBackend>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            clarify_backend,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with optional [`crate::workspace_routes::WorkspaceRoots`]
/// backing `/v1/workspace/{tree,file,git}`.
pub fn route_with_workspace_roots(
    raw: &[u8],
    snap: &Snapshot,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            workspace_roots,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[cfg(test)]
pub(crate) fn route_with_workspace_roots_and_web_host(
    raw: &[u8],
    snap: &Snapshot,
    workspace_roots: Option<&crate::workspace_routes::WorkspaceRoots>,
    web_host: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            workspace_roots,
            web_host,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an explicit [`crate::tailscale::TailscaleProbe`]
/// backing `GET`/`HEAD /v1/tailscale/status`.
pub fn route_with_tailscale_probe(
    raw: &[u8],
    snap: &Snapshot,
    tailscale_probe: Option<&dyn crate::tailscale::TailscaleProbe>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            tailscale_probe,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

#[cfg(test)]
pub(crate) fn route_with_toggles_and_live(
    raw: &[u8],
    snap: &Snapshot,
    toggles: Option<&ToggleStore>,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            toggles,
            live_services,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with explicit [`crate::standalone_cutover_route::StandaloneCutoverPaths`]
/// backing `GET`/`HEAD /v1/standalone/cutover`.
pub fn route_with_standalone_cutover_paths(
    raw: &[u8],
    snap: &Snapshot,
    standalone_cutover_paths: Option<&crate::standalone_cutover_route::StandaloneCutoverPaths>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            standalone_cutover_paths,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with optional [`crate::live_routes::LiveServices`]
/// backing `/v1/live`, `/v1/providers/test`, `/v1/rag/contents`, `/v1/rag/probe`.
pub fn route_with_live_services(
    raw: &[u8],
    snap: &Snapshot,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            live_services,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`CustomProviderStore`] and optional
/// injectable [`ProviderIngestTransport`] / [`SecretLookup`] backing
/// `/v1/providers/custom`, `/v1/providers/custom/:id`, and `/v1/providers/ingest`.
pub fn route_with_custom_providers(
    raw: &[u8],
    snap: &Snapshot,
    custom_providers: Option<&CustomProviderStore>,
    provider_ingest_transport: Option<&Arc<dyn ProviderIngestTransport>>,
    provider_secret_lookup: Option<&Arc<dyn SecretLookup>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            custom_providers,
            provider_ingest_transport,
            provider_secret_lookup,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with an optional [`RepoUpdater`] backing `/v1/updater/*`.
pub fn route_with_repo_updater(
    raw: &[u8],
    snap: &Snapshot,
    repo_updater: Option<&Arc<RepoUpdater>>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_with_repo_updater_and_schedules(raw, snap, repo_updater, None, token, now)
}

/// Route a complete request with an optional [`RepoUpdater`] and [`ScheduleAccess`]
/// backing `/v1/updater/*` (including schedule cleanup on `POST /v1/updater/remove`).
pub fn route_with_repo_updater_and_schedules(
    raw: &[u8],
    snap: &Snapshot,
    repo_updater: Option<&Arc<RepoUpdater>>,
    schedules: Option<&ScheduleAccess>,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            repo_updater,
            schedules,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

/// Route a complete request with a [`SecretPromptStore`] backing `/v1/secrets/*`, without the
/// owner check that every shipped path makes first.
#[cfg(test)]
pub fn route_with_secrets_prompt(
    raw: &[u8],
    snap: &Snapshot,
    secrets_prompt: &SecretPromptStore,
    token: Option<&BearerToken>,
    now: DateTime<Utc>,
) -> Response {
    route_full(
        raw,
        snap,
        RouteServices {
            secrets_prompt: Some(secrets_prompt),
            ungated_secrets: true,
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        now,
    )
}

pub(super) fn is_secrets_prompt_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::SecretsRequest
            | Resource::SecretsPending
            | Resource::SecretsSubmit(_)
            | Resource::SecretsCancel(_)
            | Resource::SecretsConsume(_)
    )
}

/// The caller has already passed [`approval_routes::Caller::admit`]. `owner` repeats the login
/// check under the store's lock, so ending the login also stops an answer in progress. `stopped`
/// reads ESTOP, which blocks delivery of a value but never cancelling the request.
pub(super) fn respond_secrets_prompt(
    res: Resource<'_>,
    head: &Head<'_>,
    store: Option<&SecretPromptStore>,
    shutdown: Option<&Arc<AtomicBool>>,
    now: DateTime<Utc>,
    owner: &dyn Fn() -> bool,
    stopped: &dyn Fn() -> bool,
) -> Response {
    let Some(store) = store else {
        return error(503, "secrets_prompt_unavailable");
    };
    match res {
        Resource::SecretsRequest => {
            let flag = shutdown.cloned();
            respond_secret_request(head, store, shutdown.map(Arc::as_ref), now, SecretRequestContext {
                // No request proves which T3 thread it came from, so a prompt names none.
                verified_run: None,
                active: Arc::new(move || !flag.as_ref().is_some_and(|f| f.load(std::sync::atomic::Ordering::Acquire))),
            })
        }
        Resource::SecretsPending => respond_secret_pending(head, store),
        Resource::SecretsSubmit(id) => respond_secret_submit(head, id, store, &|| owner() && !stopped()),
        Resource::SecretsCancel(id) => respond_secret_cancel(head, id, store, owner),
        Resource::SecretsConsume(id) => respond_secret_consume(head, id, store),
        _ => error(404, "not_found"),
    }
}
