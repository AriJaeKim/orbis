//! Builds the services that the HTTP server exposes: prompt executor, live data,
//! retrieval, and the web host.
#![forbid(unsafe_code)]

use super::startup::Site;
use crate::{
    auto_router::LocalConcurrencyTracker,
    colab_routes::LocalColabController,
    dynamic_rag::{CompositeLocalRagRetriever, DynamicRagStage, RagPolicyStore},
    feature_requests::{FeatureRequestDispatcher, FeatureRequestStore},
    harness_api::HarnessService,
    http::LoopbackServer,
    live_routes::{
        LiveServices, LocalRagBackend, PrSnapshotBackend, RagBackend, TailscalePeersBackend,
    },
    rag_indexer::SyncJob,
    rag_vector_provider::{
        CompactCollectionVectorProvider, EMBED_MODEL_ENV, EMBED_URL_ENV, UnavailableEmbedder,
        VECTORS_SUBDIR, local_embedder_from_config,
    },
    runtime::{coach, paths::default_skills_dirs},
    slot_refill_publisher::live::MeterUpdates,
    toggles::ToggleStore,
    wake_router::WakeRouter,
    web_host_routes::{
        AgySessions, HarnessPromptExecutor, PromptExecutor, PromptSteerQueue, StdCliPromptRunner,
        WebHostConfig, durable_turn::Journal,
    },
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

/// State that the shared prompt executor has in common with other services.
pub(super) struct ExecutorInputs<'a> {
    pub(super) site: Site<'a>,
    pub(super) rules: &'a crate::project_rules::Source,
    pub(super) colab: &'a Arc<LocalColabController>,
    pub(super) local_concurrency: &'a Arc<LocalConcurrencyTracker>,
    pub(super) refill_meters: &'a MeterUpdates,
    pub(super) agy_sessions: &'a AgySessions,
}

pub(super) fn harness_executor(
    service: &Arc<HarnessService>,
    inputs: &ExecutorInputs<'_>,
) -> Arc<HarnessPromptExecutor> {
    let Site { dir, skill_dir, fw_dir, .. } = inputs.site;
    let mut executor = HarnessPromptExecutor::from_service(Arc::clone(service))
        .with_cli_runner(Arc::new(
            StdCliPromptRunner::new()
                .with_media_state(dir.to_path_buf())
                .with_effort_meters(inputs.refill_meters.clone())
                .with_agy_sessions(inputs.agy_sessions.clone())
                .with_codex_api_dir(skill_dir.to_path_buf()),
        ))
        .with_fw_dir(fw_dir)
        .with_colab_controller(inputs.colab.clone())
        .with_local_concurrency(Arc::clone(inputs.local_concurrency));
    executor.project_rules = Some(inputs.rules.clone());
    Arc::new(executor)
}

pub(super) struct LiveInputs<'a> {
    pub(super) site: Site<'a>,
    pub(super) pr_snapshot: &'a Arc<dyn PrSnapshotBackend>,
    pub(super) colab: &'a Arc<LocalColabController>,
    pub(super) coach: Option<&'a Arc<coach::Runner>>,
    pub(super) rag_path: Option<&'a Path>,
    pub(super) rag_root: &'a Path,
}

pub(super) struct LiveWiring {
    pub(super) services: LiveServices,
    /// The services as they were before a RAG backend was attached.
    pub(super) mailbox: LiveServices,
    pub(super) rag_auto_sync_plan: Option<(Arc<SyncJob>, PathBuf)>,
    pub(super) rag_stage: Arc<DynamicRagStage>,
}

pub(super) fn live_wiring(inputs: &LiveInputs<'_>) -> LiveWiring {
    let Site { dir, options, skill_dir, fw_dir } = inputs.site;
    let mut services = LiveServices::new()
        .with_hardware_prober(Arc::new(crate::live_routes::LocalHardwareProber))
        .with_daemon_dir(dir.to_path_buf())
        .with_skill_dir(skill_dir.to_path_buf())
        .with_skills_dirs(default_skills_dirs(skill_dir))
        .with_pr_snapshot(Arc::clone(inputs.pr_snapshot))
        .with_fleet_peers(Arc::new(TailscalePeersBackend::new_warmed_with_toggles(
            ToggleStore::new(dir),
        )));
    services.skill_repo = options.worktrees.default_repo.as_ref().map(|p| skill_dir.join(p));
    services.colab = Some(inputs.colab.clone());
    services.coach = inputs.coach.cloned();
    services.bridge_userdata.clone_from(&options.bridge_userdata);
    services = services.with_fw_dir(fw_dir);
    services.rag_root = Some(inputs.rag_root.to_path_buf());
    let mailbox = services.clone();
    let backend: Option<Arc<dyn RagBackend>> = inputs.rag_path.map(|rag_index| {
        let roots = [dir, skill_dir, fw_dir].map(|p| p.join("index"));
        Arc::new(LocalRagBackend::for_profile(rag_index.to_path_buf(), roots)) as Arc<dyn RagBackend>
    });
    if let Some(backend) = &backend {
        services = services.with_rag(Arc::clone(backend));
    }
    // The owner runs a worker (idle while off) so `POST /v1/rag/sync/config` can retune it live.
    let sync_path = backend.as_deref().and_then(RagBackend::sync_path).map(Path::to_owned);
    let rag_auto_sync_plan = sync_path.map(|path| {
        services.sync.set_auto_interval(options.rag_auto_sync);
        if std::env::var_os(crate::rag_indexer::AUTO_SYNC_ENV).is_some() {
            services.sync.lock_auto_interval_to_env();
        }
        (Arc::clone(&services.sync), path)
    });
    let rag_stage = rag_stage(dir, backend.as_ref(), inputs.rag_path, inputs.rag_root);
    LiveWiring { services, mailbox, rag_auto_sync_plan, rag_stage }
}

fn rag_stage(
    dir: &Path,
    backend: Option<&Arc<dyn RagBackend>>,
    rag_path: Option<&Path>,
    rag_root: &Path,
) -> Arc<DynamicRagStage> {
    let mut composite_rag = CompositeLocalRagRetriever::new().with_thread_state_dir(dir);
    if let Some(backend) = backend {
        composite_rag = composite_rag.with_rag_backend(Arc::clone(backend));
    }
    // Without `FW_RAG_EMBED_URL` (or when it is not a loopback http URL) the provider
    // reports `embedder_unavailable` and retrieval stays lexical-only, with no network use.
    let query_embedder = local_embedder_from_config(
        std::env::var(EMBED_URL_ENV).ok().as_deref(),
        std::env::var(EMBED_MODEL_ENV).ok().as_deref(),
    )
    .unwrap_or_else(|rejected| {
        // Fixed label only: the configured URL may carry credentials.
        eprintln!(
            "fw-daemon: {} refused ({}); vector retrieval disabled",
            EMBED_URL_ENV, rejected.0
        );
        Arc::new(UnavailableEmbedder)
    });
    let vectors = rag_root.join(VECTORS_SUBDIR);
    if crate::storage::verify_dir_no_reparse(&vectors).is_ok()
        && let Some(provider) =
            CompactCollectionVectorProvider::for_fw_dir(rag_root, query_embedder, rag_path)
    {
        composite_rag = composite_rag.with_vectors(Arc::new(provider));
    }
    let mut stage = DynamicRagStage::with_policy_store(
        RagPolicyStore::new(dir),
        Some(Arc::new(composite_rag)),
    );
    stage.rag_root = Some(rag_root.to_path_buf());
    Arc::new(stage)
}

pub(super) struct WebInputs<'a> {
    pub(super) site: Site<'a>,
    pub(super) journal: Option<&'a Arc<Journal>>,
    pub(super) frozen: &'a Arc<crate::frozen_context::Store>,
    pub(super) executor: Option<&'a Arc<dyn PromptExecutor>>,
    pub(super) rag_stage: &'a Arc<DynamicRagStage>,
}

/// Completes the configured web host. Without one, a prompt executor still gets a
/// configuration for schedules, returned second.
pub(super) fn web_hosts(
    inputs: &WebInputs<'_>,
    configured: Option<WebHostConfig>,
) -> (Option<WebHostConfig>, Option<WebHostConfig>) {
    let Site { dir, options, .. } = inputs.site;
    // One durable steer queue for every web host config: they share the file.
    let steer_queue = Arc::new(PromptSteerQueue::durable(dir));
    if !options.shared_state
        && let Some(journal) = inputs.journal
    {
        let moved = steer_queue.reconcile_finished(journal);
        if moved > 0 {
            eprintln!("[web-host] carried {moved} steer(s) from finished prompts to their threads");
        }
    }
    let configure = |mut web_host: WebHostConfig| {
        web_host.journal = inputs.journal.cloned();
        web_host.prompt_steer_queue = Arc::clone(&steer_queue);
        web_host.frozen_context = Some(Arc::clone(inputs.frozen));
        web_host.task_routing_toggles = Some(ToggleStore::new(dir));
        let web_host = if let Some(executor) = inputs.executor {
            web_host.with_prompt_executor(Arc::clone(executor))
        } else {
            web_host
        };
        web_host.with_dynamic_rag(Arc::clone(inputs.rag_stage)).with_trace_history(dir)
    };
    let schedule_web = (configured.is_none() && inputs.executor.is_some())
        .then(|| configure(WebHostConfig::default()));
    let web_host_config = configured.map(configure).map(|web| {
        if options.usage_limit_recovery {
            let web = web.with_usage_limit_recovery();
            // Only the primary sweeps held prompts, so only it may own the saved ones.
            if options.shared_state { web } else { web.with_outage_recovery(dir) }
        } else {
            web
        }
    });
    (web_host_config, schedule_web)
}

pub(super) fn open_wake_router(site: Site<'_>) -> Option<Arc<WakeRouter>> {
    match WakeRouter::open(site.options.wake_router.clone(), site.dir) {
        Ok(router) => router,
        Err(_) => {
            eprintln!("fw-daemon: wake router store unavailable");
            None
        }
    }
}

/// Services that the server exposes only when they are configured.
pub(super) struct OptionalServices<'a> {
    pub(super) feature_requests: Option<&'a Arc<FeatureRequestStore>>,
    pub(super) fr_dispatcher: Option<&'a Arc<FeatureRequestDispatcher>>,
    pub(super) web_host: Option<WebHostConfig>,
    pub(super) harness: Option<Arc<HarnessService>>,
}

pub(super) fn attach_optional(
    mut server: LoopbackServer,
    site: Site<'_>,
    services: OptionalServices<'_>,
) -> LoopbackServer {
    if let Some(store) = services.feature_requests {
        server = server.with_feature_requests(Arc::clone(store));
    }
    if let Some(dispatcher) = services.fr_dispatcher {
        server = server.with_feature_request_dispatcher(Arc::clone(dispatcher));
    }
    if let Some(web_host) = services.web_host {
        server = server.with_web_host(web_host);
    }
    if !site.options.workspace_roots.is_empty() {
        server = server.with_workspace_roots(site.options.workspace_roots.clone());
    }
    if let Some(service) = services.harness {
        server = server.with_harness(service);
    }
    server
}
