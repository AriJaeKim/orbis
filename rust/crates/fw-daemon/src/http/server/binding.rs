impl LoopbackServer {
    /// Bind `127.0.0.1:port`; port 0 selects an ephemeral port. `token: None` serves
    /// read routes unauthenticated and is meant for tests and embedding callers that
    /// add their own gate; the daemon runtime always passes a token.
    pub fn bind(port: u16, token: Option<BearerToken>) -> io::Result<Self> {
        Self::bind_with_events(
            port,
            token,
            crate::sse::EventBus::new(),
            crate::sse::StreamConfig::default(),
        )
    }
    /// Bind `127.0.0.1:port` with a caller-supplied bounded [`crate::sse::EventBus`]
    /// and [`crate::sse::StreamConfig`] for `GET /v1/events/stream`.
    pub fn bind_with_events(
        port: u16,
        token: Option<BearerToken>,
        events: crate::sse::EventBus,
        sse_config: crate::sse::StreamConfig,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            tls: None,
            token,
            environment: RuntimeEnvironment::Production,
            events,
            sse_config,
            t3_quota: T3QuotaConfig::default(),
            token_economics: Arc::new(crate::token_economics::TokenEconomicsCache::spawn(None, None)),
            resource_telemetry: None,
            workload_balancer: None,
            colab_budget_paths: None,
            coach_lessons_path: None,
            license: None,
            rw_options: None,
            toggles: None,
            modular_choices: None,
            rag_policy: None,
            auto_policy: None,
            ad_hoc: None,
            custom_scripts: None,
            harness: None,
            colab: None,
            web_host: WebHostConfig::default(),
            feature_requests: None,
            feature_request_dispatcher: None,
            design_docs: None,
            workspace_roots: None,
            live_services: None,
            custom_providers: None,
            provider_eval: None,
            provider_ingest_transport: None,
            provider_secret_lookup: None,
            schedules: ScheduleAccess::Disabled,
            wake_router: None,
            hook_timers: HookTimerAccess::Disabled,
            repo_updater: None,
            dispatch_ledger: None,
            secrets_prompt: Arc::new(SecretPromptStore::new()),
            owner_gate: Arc::new(crate::auth_store::owner::LocalOwnerGate::new()?),
            t3_pending: Arc::new(crate::t3_pending::T3Pending::new()),
            open_requests: Default::default(),
            preview_sessions: PreviewSessionStore::new(),
            shutdown: Arc::new(AtomicBool::new(false)),
            #[cfg(test)]
            dispatch_test: Default::default(),
            worktree_activity: Arc::default(),
            active_connections: Arc::new(AtomicUsize::new(0)),
            max_active_connections: MAX_ACTIVE_CONNECTIONS,
            active_estops: Arc::default(),
            active_web_prompts: Arc::new(AtomicUsize::new(0)),
            active_local_llm: Arc::default(),
            active_peer_dispatches: Arc::default(),
            active_peer_polls: Arc::default(),
            active_backlog_claims: Arc::default(),
            active_script_runs: Arc::new(AtomicUsize::new(0)),
            active_trace_sse: Arc::new(AtomicUsize::new(0)),
            active_secret_waits: Arc::new(AtomicUsize::new(0)),
            active_device_ops: Arc::new(AtomicUsize::new(0)),
            active_prunes: Arc::default(),
            active_preview_ops: Arc::new(AtomicUsize::new(0)),
        })
    }
    /// Set the total HTTP connection limit. Above one, a slot is reserved for
    /// authenticated local emergency stops. Health probes retain bounded overflow.
    pub fn with_max_active_connections(mut self, max: usize) -> Self {
        self.max_active_connections = max.max(1);
        self
    }
    /// Current number of active HTTP connections (including open SSE and async worker sockets).
    pub fn active_connections(&self) -> usize {
        self.active_connections.load(Ordering::Acquire) + self.active_estops.load(Ordering::Acquire)
    }
    /// Set the runtime environment reported by `/v1/health` and `/v1/status`.
    pub fn with_environment(mut self, environment: RuntimeEnvironment) -> Self {
        self.environment = environment;
        if let Some(token) = &mut self.token {
            token.environment = environment;
        }
        self
    }
    /// Configure T3 instances for quota, model discovery and prompt routing.
    pub fn with_t3_quota_config(mut self, t3_quota: T3QuotaConfig) -> Self {
        self.web_host.t3_quota = t3_quota.clone();
        self.t3_quota = t3_quota;
        self
    }
    /// Set the local T3 UsageSummary JSON file served by authenticated token economics requests.
    pub(crate) fn with_token_economics_summary(
        mut self,
        path: Option<PathBuf>,
        rates: Option<PathBuf>,
    ) -> Self {
        self.token_economics = Arc::new(crate::token_economics::TokenEconomicsCache::spawn(
            path, rates,
        ));
        self
    }

    pub(crate) fn with_workload_balancer(mut self, dir: PathBuf) -> Self {
        self.token_economics.set_pr_dir(&dir, crate::live_routes::cached_merged_prs);
        let balancer = crate::workload_balancer::WorkloadBalancer::new(dir);
        if self.token.is_some() && balancer.linked() {
            balancer.refresh_links();
        }
        if let Some(telemetry) = &self.resource_telemetry {
            balancer.bind_pressure(telemetry.pressure.clone());
        }
        self.workload_balancer = Some(Arc::new(balancer));
        self
    }

    pub(crate) fn lease_balancer(&self) -> Option<Arc<crate::workload_balancer::WorkloadBalancer>> {
        self.workload_balancer.clone()
    }

    pub(crate) fn resource_telemetry(&self) -> Option<Arc<crate::resource_telemetry::ResourceTelemetry>> {
        self.resource_telemetry.clone()
    }

    pub(crate) fn with_resource_telemetry(mut self) -> Self {
        if self.token.is_some() {
            let telemetry = Arc::new(crate::resource_telemetry::ResourceTelemetry::spawn(self.events.push.clone()));
            if let Some(balancer) = &self.workload_balancer {
                balancer.bind_pressure(telemetry.pressure.clone());
            }
            if let Some(live) = &self.live_services {
                telemetry.pressure.bind_live(live.live_trim());
            }
            self.resource_telemetry = Some(telemetry);
        }
        self
    }
    /// Trigger an asynchronous background refresh of the token economics cache.
    pub(crate) fn refresh_token_economics(&self) {
        self.token_economics.trigger_refresh();
    }
    #[cfg(test)]
    pub(crate) fn with_token_economics_cache(
        mut self,
        cache: Arc<crate::token_economics::TokenEconomicsCache>,
    ) -> Self {
        self.token_economics = cache;
        self
    }
    #[cfg(test)]
    pub(crate) fn token_economics_cache(&self) -> &crate::token_economics::TokenEconomicsCache {
        &self.token_economics
    }
    /// Override the local Colab `budget.json` paths served by `GET /v1/colab/pacing`.
    #[cfg(test)]
    pub(crate) fn with_colab_budget_paths(mut self, paths: Option<Vec<PathBuf>>) -> Self {
        self.colab_budget_paths = paths;
        self
    }
    /// Override the local Coach lessons snapshot path served by `GET`/`HEAD /v1/coach/lessons`.
    pub fn with_coach_lessons_path(mut self, path: PathBuf) -> Self {
        self.coach_lessons_path = Some(path);
        self
    }
    pub fn with_license_config(mut self, license: LicenseConfig) -> Self {
        self.license = Some(license);
        self
    }
    pub(super) fn bind_push(&mut self, sender: &Arc<crate::push_notify::PushSender>) {
        self.events.push = Arc::downgrade(sender);
        if let Some(policy) = &mut self.auto_policy {
            policy.approvals.push = Arc::downgrade(sender);
        }
    }

    pub(crate) fn with_rw_options(mut self, daemon_dir: PathBuf, skill_dir: PathBuf) -> Self {
        if self.feature_requests.is_none() {
            self.feature_requests = Some(Arc::new(FeatureRequestStore::new(&daemon_dir)));
        }
        if self.toggles.is_none() {
            self.toggles = Some(ToggleStore::new(&daemon_dir));
        }
        if self.modular_choices.is_none() {
            self.modular_choices = Some(ModularChoicesStore::new(&daemon_dir));
        }
        if self.rag_policy.is_none() {
            self.rag_policy = Some(RagPolicyStore::new(&daemon_dir));
        }
        if self.auto_policy.is_none() {
            self.auto_policy = Some(AutoPolicyStore::new(&daemon_dir));
        }
        if self.ad_hoc.is_none() {
            self.ad_hoc = Some(AdHocStore::new(&daemon_dir));
        }
        if self.custom_scripts.is_none() {
            self.custom_scripts = Some(CustomScriptsStore::new(&daemon_dir));
        }
        if self.design_docs.is_none() {
            self.design_docs = Some(DesignDocStore::new(&daemon_dir));
        }
        if self.custom_providers.is_none() {
            self.custom_providers = Some(CustomProviderStore::new(&daemon_dir));
        }
        if self.provider_eval.is_none() {
            self.provider_eval = Some(ProviderEvalStore::new(&daemon_dir));
        }
        if self.repo_updater.is_none() {
            let skill_bin = skill_dir.join("bin");
            let install_dir = if skill_bin.is_dir() {
                skill_bin
            } else {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
                    .unwrap_or(skill_bin)
            };
            self.repo_updater = Some(Arc::new(
                RepoUpdater::new(&daemon_dir).with_install_dir(install_dir),
            ));
        }
        if self.dispatch_ledger.is_none() {
            self.dispatch_ledger =
                Some(DispatchLedgerStore::new(&daemon_dir).with_skill_dir(skill_dir.clone()));
        }
        let push = self.token.as_ref().and_then(|_| {
            crate::push_notify::PushSender::for_daemon(&daemon_dir, self.environment)
                .map_err(|_| eprintln!("fw-daemon: push registrations unavailable"))
                .ok().map(Arc::new)
        });
        if let Some(sender) = &push {
            self.bind_push(sender);
        }
        self.rw_options = Some(RwOptions {
            push,
            daemon_dir,
            skill_dir,
            restart: Arc::default(),
        });
        self
    }
    /// Attach a [`ToggleStore`] backing `GET`/`HEAD`/`POST`/`PATCH /v1/toggles`.
    pub fn with_toggle_store(mut self, store: ToggleStore) -> Self {
        self.toggles = Some(store);
        self
    }
    /// Attach a [`DispatchLedgerStore`] backing `GET`/`HEAD`/`POST`/`PATCH /v1/dispatch/ledger`.
    pub fn with_dispatch_ledger(mut self, store: DispatchLedgerStore) -> Self {
        self.dispatch_ledger = Some(store);
        self
    }
    /// Attach an explicit [`SecretPromptStore`] backing `/v1/secrets/*`.
    pub fn with_secrets_prompt(mut self, store: Arc<SecretPromptStore>) -> Self {
        self.secrets_prompt = store;
        self
    }
    /// Attach a [`CustomProviderStore`] backing `/v1/providers/custom*` and `/v1/providers/ingest`.
    pub fn with_custom_providers(mut self, store: CustomProviderStore) -> Self {
        self.custom_providers = Some(store);
        self
    }
    /// Attach a [`CustomScriptsStore`] backing `/v1/custom-scripts*`.
    pub fn with_custom_scripts(mut self, store: CustomScriptsStore) -> Self {
        self.custom_scripts = Some(store);
        self
    }
    /// Attach a [`ProviderEvalStore`] backing `/v1/providers/capabilities`, `/v1/providers/eval`, and `/v1/providers/outcome`.
    pub fn with_provider_eval(mut self, store: ProviderEvalStore) -> Self {
        self.provider_eval = Some(store);
        self
    }
    /// Attach an injectable [`ProviderIngestTransport`] for `POST /v1/providers/ingest`.
    pub fn with_provider_ingest_transport(
        mut self,
        transport: Arc<dyn ProviderIngestTransport>,
    ) -> Self {
        self.provider_ingest_transport = Some(transport);
        self
    }
    /// Attach an injectable [`SecretLookup`] for custom provider key status and ingestion.
    pub fn with_provider_secret_lookup(mut self, secrets: Arc<dyn SecretLookup>) -> Self {
        self.provider_secret_lookup = Some(secrets);
        self
    }
    /// Attach a [`ModularChoicesStore`] backing `/v1/rag/engine`, `/v1/loops/catalog`, and `/v1/loops/toggle`.
    pub fn with_modular_choices(mut self, store: ModularChoicesStore) -> Self {
        self.modular_choices = Some(store);
        self
    }
    /// Attach a [`RagPolicyStore`] backing `GET`/`HEAD`/`PUT`/`POST /v1/rag/policy`.
    pub fn with_rag_policy(mut self, store: RagPolicyStore) -> Self {
        self.rag_policy = Some(store);
        self
    }
    pub(crate) fn auto_policy_store(&self) -> Option<&AutoPolicyStore> {
        self.auto_policy.as_ref()
    }

    /// Attach an [`AutoPolicyStore`] backing `/v1/auto/policy` and `/v1/auto/classify`.
    pub fn with_auto_policy(mut self, store: AutoPolicyStore) -> Self {
        self.auto_policy = Some(store);
        self
    }
    /// Attach an explicit [`FeatureRequestStore`] backing `/v1/feature-requests*`.
    pub fn with_feature_requests(mut self, store: Arc<FeatureRequestStore>) -> Self {
        self.feature_requests = Some(store);
        self
    }
    /// Attach an explicit [`FeatureRequestDispatcher`] exposing live dispatcher status on `GET /v1/feature-requests`.
    pub fn with_feature_request_dispatcher(
        mut self,
        dispatcher: Arc<FeatureRequestDispatcher>,
    ) -> Self {
        self.feature_request_dispatcher = Some(dispatcher);
        self
    }
    /// Configure the [`DesignDocStore`] backing `/v1/projects/{id}/design-doc`.
    pub fn with_design_docs(mut self, store: DesignDocStore) -> Self {
        self.design_docs = Some(store);
        self
    }
    /// Configure allowlisted read-only workspace roots for `/v1/workspace/*`.
    pub fn with_workspace_roots(
        mut self,
        roots: crate::workspace_routes::WorkspaceRoots,
    ) -> Self {
        self.workspace_roots = Some(roots);
        self
    }
    /// Configure live/RAG/provider-test backends for `/v1/live`, `/v1/providers/test`, and `/v1/rag/*`.
    pub fn with_live_services(mut self, services: crate::live_routes::LiveServices) -> Self {
        if self.token.is_some() && let Some(b) = &self.workload_balancer {
            crate::t3_handoff::start(Arc::downgrade(b), services.clone());
        }
        if let Some(telemetry) = &self.resource_telemetry {
            telemetry.pressure.bind_live(services.live_trim());
        }
        self.worktree_activity = services.worktree_activity.clone();
        self.live_services = Some(services);
        self
    }
    /// Attach the opt-in harness behind `POST /v1/harness/prompt`.
    pub fn with_harness(mut self, harness: Arc<HarnessService>) -> Self {
        self.harness = Some(harness);
        self
    }
    /// Configure the Stage-1 web host routes (`/`, `/healthz`, `/v1/prompt`, `/v1/thread-output`).
    pub fn with_web_host(mut self, mut web_host: WebHostConfig) -> Self {
        web_host.t3_quota = self.t3_quota.clone();
        self.web_host = web_host;
        self
    }
    pub(crate) fn enable_demo_mode(&mut self) {
        self.web_host.demo_mode = true;
        if let Some(token) = &mut self.token {
            token.demo_mode = true;
        }
    }

    /// Set the single-file web UI `index.html` path served by `GET /`.
    pub fn with_web_ui_index_path(mut self, path: PathBuf) -> Self {
        self.web_host.web_ui_index_path = Some(path);
        self
    }
    /// Set the built Vite/Tauri web UI bundle directory (`desktop/dist/`) served by `GET /` and `/assets/*`.
    pub fn with_web_ui_dir(mut self, path: PathBuf) -> Self {
        self.web_host.ui_dir = Some(path);
        self
    }
    /// Set the injectable [`PromptExecutor`] backing `POST /v1/prompt`.
    pub fn with_prompt_executor(mut self, executor: Arc<dyn PromptExecutor>) -> Self {
        self.web_host.prompt_executor = Some(executor);
        self
    }
    /// Set the uploads directory for base64 image attachments on `POST /v1/prompt`.
    pub fn with_uploads_dir(mut self, path: PathBuf) -> Self {
        self.web_host.uploads_dir = Some(path);
        self
    }
    /// Set the injectable [`ThreadOutputReader`] backing `GET /v1/thread-output`.
    pub fn with_thread_output_reader(mut self, reader: Arc<dyn ThreadOutputReader>) -> Self {
        self.web_host.thread_output_reader = Some(reader);
        self
    }
    /// Serve stored schedules on `/v1/schedules*`. Without this call the routes
    /// answer `503 endpoint_unavailable`.
    pub(crate) fn with_wake_router(mut self, router: Option<Arc<crate::wake_router::WakeRouter>>) -> Self {
        self.wake_router = router;
        self
    }

    pub fn with_schedules(mut self, schedules: ScheduleAccess) -> Self {
        self.schedules = schedules;
        self
    }
    /// Serve configurable hook timers on `/v1/hook-timers*`.
    pub fn with_hook_timers(mut self, hook_timers: HookTimerAccess) -> Self {
        self.hook_timers = hook_timers;
        self
    }
    /// The attached native harness, if enabled.
    pub fn harness(&self) -> Option<&Arc<HarnessService>> {
        self.harness.as_ref()
    }
    /// Attach an injectable [`ColabController`] behind `/v1/colab/*`.
    pub fn with_colab_controller(mut self, colab: Arc<dyn ColabController>) -> Self {
        self.colab = Some(colab);
        self
    }
    pub(super) fn estop_store<'a>(
        &'a self,
        sessions: Option<&'a SessionService>,
    ) -> resource::EstopStore<'a> {
        RouteServices {
            wake_router: self.wake_router.as_ref(),
            web_host: Some(&self.web_host),
            live_services: self.live_services.as_ref(),
            rag_policy: self.rag_policy.as_ref(),
            modular_choices: self.modular_choices.as_ref(),
            toggles: self.toggles.as_ref(),
            auto_policy: self.auto_policy.as_ref(),
            schedules: Some(&self.schedules),
            custom_providers: self.custom_providers.as_ref(),
            provider_eval: self.provider_eval.as_ref(),
            hook_timers: Some(&self.hook_timers),
            custom_scripts: self.custom_scripts.as_ref(),
            ad_hoc: self.ad_hoc.as_ref(),
            colab: self.colab.as_ref(),
            sessions,
            ..Default::default()
        }
        .estop_store(self.rw_options.as_ref())
    }

    /// The attached Colab controller, if configured.
    pub fn colab_controller(&self) -> Option<&Arc<dyn ColabController>> {
        self.colab.as_ref()
    }
    /// Attach an explicit [`RepoUpdater`] backing `/v1/updater/*`.
    pub fn with_repo_updater(mut self, updater: Arc<RepoUpdater>) -> Self {
        self.repo_updater = Some(updater);
        self
    }
    /// The attached GitHub repo auto-updater, if configured.
    pub fn repo_updater(&self) -> Option<&Arc<RepoUpdater>> {
        self.repo_updater.as_ref()
    }
    /// Access the bounded SSE event bus backing `GET /v1/events/stream`.
    pub fn event_bus(&self) -> &crate::sse::EventBus {
        &self.events
    }
    /// Open approval and secret references for one new event stream.
    pub(super) fn open_request_feed(&self) -> crate::sse::OpenRequestFeed {
        let hub = self.open_requests.get_or_init(|| {
            let dir = panels::state_dir(
                self.rw_options.as_ref(), self.live_services.as_ref(),
                self.modular_choices.as_ref(), self.rag_policy.as_ref(),
            );
            Arc::new(crate::sse::OpenRequestHub::new(
                dir.map(std::path::Path::to_owned), Arc::clone(&self.secrets_prompt),
            ))
        });
        crate::sse::OpenRequestFeed::new(Arc::clone(hub))
    }
    pub fn requires_token(&self) -> bool {
        self.token.is_some()
    }
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }
    /// Serve at most one pending connection. Returns `Ok(false)` when none was waiting.
    /// A broken client only loses its own connection.
    pub(crate) fn tick_usage_limit_recovery(
        &self, snap: &Snapshot<'_>, sessions: &SessionService, now: DateTime<Utc>,
    ) {
        if sessions.check_estop().is_err() {
            return;
        }
        let Ok(limit) = web_prompt_limit(self.toggles.as_ref()) else {
            return;
        };
        let Some(slot) = try_acquire_slot(&self.active_web_prompts, limit) else {
            return;
        };
        let store = sessions.thread_store();
        let Ok(shared_slot) = store
            .lock()
            .map_err(|_| ())
            .and_then(|guard| guard.try_lock_console_slot(limit).map_err(|_| ()))
            .and_then(|opt| opt.ok_or(()))
        else {
            return;
        };
        let Some((held, prompt_lock)) = self.web_host.take_due_prompt(&store, snap.status, now) else {
            return;
        };
        let config = self.web_host.clone()
            .with_prompt_threads(store)
            .with_prompt_wake_inbox(sessions.wake_inbox());
        let status = snap.status.clone();
        let providers = snap.providers.clone();
        let recovery = held.clone();
        let restart = self.restart_control();
        if std::thread::Builder::new()
            .name("fw-usage-limit-recovery".into())
            .spawn(move || {
                let _slot = slot;
                let _shared_slot = shared_slot;
                if let Some(restart) = &restart {
                    crate::runtime::interrupt::install(restart.gate());
                }
                recovery.resume_with_lock(
                    &Snapshot { status: &status, providers: &providers },
                    &config,
                    now,
                    Some(prompt_lock),
                );
            })
            .is_err()
        {
            let _ = self.web_host.restore_held_prompt(held);
        }
    }
}
