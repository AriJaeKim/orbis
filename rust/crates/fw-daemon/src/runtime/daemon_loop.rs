use super::{
    LicenseConfig, Options, RunOutcome, WORKTREES_CONFIG_KEY,
    admission::WorkKind,
    paths::{default_runtime_fw_dir, default_skills_dirs},
    phone_pwa::PhonePwaWorker,
    resolve_skill_dir_for_state_dir,
    shutdown,
    signals::{estop_poll_due, stop_check_due},
    status::{empty_status, schedule_cloud_snapshot},
};
use crate::{
    api::Api,
    colab_keepwarm::ColabKeepWarmWorker,
    colab_routes::{LocalColabController, StdColabProcessRunner},
    feature_requests::{
        DEFAULT_FR_DISPATCH_INTERVAL, FeatureRequestDispatcher, FeatureRequestDispatcherWorker,
        FeatureRequestStore,
    },
    harness_api::HarnessService,
    hook_timers::{HookTimerAccess, HookTimerWorker},
    http::Snapshot,
    live_routes::{LiveServices, LocalRagBackend, RagBackend, TailscalePeersBackend},
    runner::{AgentRunner, SessionService},
    schedules::{ScheduleAccess, SchedulerWorker},
    slot_refill_publisher,
    storage::{atomic, ensure_dir_no_reparse, invalid, lock, read, regular_exists_no_follow},
    threads::ThreadStore,
    toggles::ToggleStore,
    web_host_routes::{
        HarnessPromptExecutor, PromptExecutorFeatureRequestSink, PromptExecutorScheduleDispatcher,
        WebHostConfig,
    },
};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

// The PreToolUse hook rejects observations older than 60 seconds. Heartbeats
// can be configured up to five minutes apart, so refill needs its own deadline.
const SLOT_REFILL_INTERVAL: Duration = Duration::from_secs(15);
// How soon a lease owner sees a cancel that a peer daemon recorded for its child.
const CANCEL_INTENT_POLL_INTERVAL: Duration = Duration::from_secs(15);

pub(super) fn run_loop<P>(
    dir: &Path,
    interval: Duration,
    stop: &AtomicBool,
    start_poll: impl FnOnce() -> P,
    options: &Options,
    runner: Option<Arc<dyn AgentRunner>>,
    verify_backend: Option<Arc<dyn crate::worktrees::VerifyBackend>>,
) -> io::Result<RunOutcome>
where
    P: FnMut() -> io::Result<Value>,
{
    if interval.is_zero() || interval > Duration::from_secs(300) {
        return Err(invalid("poll interval must be in (0, 300] seconds"));
    }
    if options.demo_mode {
        return crate::demo::run(interval, stop, options);
    }
    let heartbeat = crate::service::notify::LoopHeartbeat::start();
    if options.harness.enabled && !options.http.enabled {
        return Err(invalid(
            "native_harness.enabled requires daemon_http.enabled",
        ));
    }
    crate::auth_store::repair_acl_if_present(dir);
    ensure_dir_no_reparse(dir)?;
    // Pin a manually paused directory before startup writers can replace it,
    // including when HTTP (and therefore SSE polling) is disabled.
    let _ = crate::estop::active(dir);
    let stopped = dir.join("stopped.json");
    if regular_exists_no_follow(&stopped)? {
        return Ok(RunOutcome::Finished);
    }
    let (lock_name, descriptor, log) = if options.shared_state {
        (
            "daemon.staging.lock",
            "local-api.staging.json",
            "daemon.staging.log",
        )
    } else {
        ("daemon.lock", "local-api.json", "daemon.log")
    };
    let Some(_owner) = lock(&dir.join(lock_name))? else {
        return Ok(RunOutcome::AlreadyRunning);
    };
    if !options.shared_state { crate::service::relaunch::finalize(dir); }
    if regular_exists_no_follow(&stopped)? {
        return Ok(RunOutcome::Finished);
    }
    // Size SQLite memory for this device tier before any RAG index is opened.
    crate::rag_sqlite::memory_profile::install_from_state_dir(dir);
    let _analytics = crate::analytics_sqlite::AnalyticsWorker::start_global(dir);
    // PID and start time distinguish PID reuse when the host reports both.
    let start_time_s = fw_core::storage::own_start_time_s();
    // Prime the non-blocking CPU delta baseline once at startup so the first
    // `/v1/live` request can compute a real delta without blocking.
    let _ = crate::host::sample_cpu_pct();
    crate::api::adopt_previous_bearer(dir, descriptor, options.environment);
    let (api, http, phone_pwa) = Api::bind_with_listeners(
        dir,
        descriptor,
        true,
        options.http.enabled.then_some(options.http.port),
        options
            .phone_pwa
            .phone_pwa_enabled
            .then_some(&options.phone_pwa),
        || {
            // Finish the launch record before the descriptor advertises readiness.
            let message = format!("started pid={}", std::process::id());
            let _ = super::status::append_daemon_log(dir, log, &message);
        },
    )?;
    let skill_dir = resolve_skill_dir_for_state_dir(dir).unwrap_or_else(|| PathBuf::from("."));
    let startup_skill_dir = skill_dir.clone();
    let fw_dir = default_runtime_fw_dir().unwrap_or_else(|| skill_dir.clone());
    let mut mailbox_live = None;
    let x_watcher = crate::x_watch::XWatcher::new(fw_dir.clone(), Arc::new(crate::x_watch::CurlFetch));
    let account_watch_drainer = crate::x_watch::AccountWatchDrainer::new();
    let (rag_path, rag_root) = crate::rag_admin::profile_rag_index(dir, &skill_dir, &fw_dir);
    let rules = crate::project_rules::Source(dir.to_path_buf(), options.workspace_roots.clone());
    let frozen = crate::frozen_context::Store::new(rules.clone());
    let harness_service = http.as_ref().and_then(|server| {
        if options.harness.enabled {
            Some(Arc::new(
                HarnessService::from_config(options.harness.clone())
                    .with_hermes_policy(dir, &skill_dir, &options.providers)
                    .with_frozen_context(Arc::clone(&frozen))
                    .with_events(server.event_bus().clone()),
            ))
        } else {
            None
        }
    });
    let colab_fw_dir = options
        .colab_fw_dir
        .clone()
        .unwrap_or_else(|| skill_dir.clone());
    let colab = Arc::new(LocalColabController::new(
        colab_fw_dir,
        dir.join("toggles.json"),
        Arc::new(StdColabProcessRunner),
    ));
    let shared_local_concurrency = Arc::new(crate::auto_router::LocalConcurrencyTracker::default());
    let agy_sessions = crate::web_host_routes::AgySessions::stopped_by(http.as_ref().map(|s| s.event_bus()));
    let refill_meters = slot_refill_publisher::live::MeterUpdates::default();
    let shared_harness = harness_service.as_ref().map(|service| {
        let mut executor = HarnessPromptExecutor::from_service(Arc::clone(service))
            .with_cli_runner(Arc::new(
                crate::web_host_routes::StdCliPromptRunner::new()
                    .with_media_state(dir.to_path_buf())
                    .with_effort_meters(refill_meters.clone())
                    .with_agy_sessions(agy_sessions.clone())
                    .with_codex_api_dir(skill_dir.clone()),
            ))
            .with_fw_dir(&fw_dir)
            .with_colab_controller(colab.clone())
            .with_local_concurrency(Arc::clone(&shared_local_concurrency));
        executor.project_rules = Some(rules.clone());
        Arc::new(executor)
    });
    let shared_prompt_executor = shared_harness
        .clone()
        .map(|executor| executor as Arc<dyn crate::web_host_routes::PromptExecutor>);
    let schedule_routes = crate::http::schedule_dispatch::Routes::default();
    let open_schedules = || {
        let dispatcher: Box<dyn crate::schedules::ScheduleDispatcher> =
            if let Some(ref service) = harness_service {
                let mut dispatcher =
                    PromptExecutorScheduleDispatcher::for_harness(Arc::clone(service), &fw_dir)
                        .with_colab_controller(colab.clone())
                        .with_local_concurrency(Arc::clone(&shared_local_concurrency))
                        .with_toggle_store(ToggleStore::new(dir))
                        .with_cloud_fallback_snapshot(schedule_cloud_snapshot(
                            dir,
                            options.providers.clone(),
                        ));
                dispatcher.routes = schedule_routes.clone();
                Box::new(dispatcher)
            } else {
                Box::new(crate::schedules::RecordOnlyDispatcher)
            };
        ScheduleAccess::open_with_limits(
            dir,
            dispatcher,
            options.schedule_limits,
            Some(Arc::new(crate::host::ram_percent)),
        )
    };
    let schedule_access = if options.shared_state && http.is_some() {
        open_schedules().into_edit_only()
    } else if options.schedules.enabled && http.is_some() {
        open_schedules()
    } else {
        ScheduleAccess::Disabled
    };
    let schedules_execute = harness_service.is_some();
    let hook_timer_access = if options.hook_timers.enabled && http.is_some() {
        HookTimerAccess::open(dir)
    } else {
        HookTimerAccess::Disabled
    };
    let web_host_config = if options.web_host.enabled && http.is_some() {
        options.web_host.build_web_host_config()?
    } else {
        None
    };
    let feature_requests_store = http
        .as_ref()
        .map(|_| Arc::new(FeatureRequestStore::new(dir)));
    let fr_dispatcher = feature_requests_store.as_ref().and_then(|store| {
        shared_prompt_executor.as_ref().map(|executor| {
            Arc::new(FeatureRequestDispatcher::new(
                Arc::clone(store),
                Some(ToggleStore::new(dir)),
                Arc::new(
                    PromptExecutorFeatureRequestSink::new(Arc::clone(executor))
                        .with_routes(schedule_routes.clone()),
                ),
            ))
        })
    });
    // Registered services can retain the staging state path but lose --staging.
    // Both manual and automatic intake must use the primary daemon's lock.
    let coach = (options
        .coach_daemon_dir
        .as_deref()
        .is_some_and(|primary| super::coach::same_path(primary, dir))
        && !options.shared_state
        && options.environment == super::RuntimeEnvironment::Production)
        .then(|| Arc::new(super::coach::Runner::new(dir, &skill_dir)));
    let mut rag_auto_sync_plan = None;
    let mut refill_web = None;
    let has_runner = runner.is_some();
    let mut schedule_web = None;
    let pr_snapshot: Arc<dyn crate::live_routes::PrSnapshotBackend> =
        Arc::new(crate::live_routes::LocalPrSnapshotBackend::with_gh());
    let journal = http.as_ref().map(|_| crate::web_host_routes::durable_turn::Journal::open(dir))
        .transpose().map_err(io::Error::other)?.map(Arc::new);
    let mut http = http.map(|server| {
        let license = options
            .license
            .clone()
            .unwrap_or_else(|| LicenseConfig::for_skill_dir(&skill_dir));
        let mut live_services = LiveServices::new()
            .with_hardware_prober(Arc::new(crate::live_routes::LocalHardwareProber))
            .with_daemon_dir(dir.to_path_buf())
            .with_skill_dir(skill_dir.clone())
            .with_skills_dirs(default_skills_dirs(&skill_dir))
            .with_pr_snapshot(Arc::clone(&pr_snapshot))
            .with_fleet_peers(Arc::new(TailscalePeersBackend::new_warmed_with_toggles(
                crate::toggles::ToggleStore::new(dir),
            )));
        live_services.skill_repo = options.worktrees.default_repo.as_ref().map(|p| skill_dir.join(p));
        live_services.colab = Some(colab.clone());
        live_services.coach = coach.clone();
        live_services.bridge_userdata.clone_from(&options.bridge_userdata);
        live_services = live_services.with_fw_dir(&fw_dir);
        live_services.rag_root = Some(rag_root.clone());
        mailbox_live = Some(live_services.clone());
        let local_rag_backend: Option<Arc<dyn RagBackend>> =
            rag_path.clone().map(|rag_index| {
                let roots = [dir, skill_dir.as_path(), fw_dir.as_path()].map(|p| p.join("index"));
                Arc::new(LocalRagBackend::for_profile(rag_index, roots)) as Arc<dyn RagBackend>
            });
        if let Some(ref backend) = local_rag_backend {
            live_services = live_services.with_rag(Arc::clone(backend));
        }
        // The owner runs a worker (idle while off) so `POST /v1/rag/sync/config` can retune it live.
        if let Some(path) = local_rag_backend
            .as_deref()
            .and_then(RagBackend::sync_path)
            .map(Path::to_owned)
        {
            live_services.sync.set_auto_interval(options.rag_auto_sync);
            if std::env::var_os(crate::rag_indexer::AUTO_SYNC_ENV).is_some() {
                live_services.sync.lock_auto_interval_to_env();
            }
            rag_auto_sync_plan = Some((Arc::clone(&live_services.sync), path));
        }
        let mut composite_rag =
            crate::dynamic_rag::CompositeLocalRagRetriever::new().with_thread_state_dir(dir);
        if let Some(ref backend) = local_rag_backend {
            composite_rag = composite_rag.with_rag_backend(Arc::clone(backend));
        }
        // Without `FW_RAG_EMBED_URL` (or when it is not a loopback http URL) the provider
        // reports `embedder_unavailable` and retrieval stays lexical-only, with no network use.
        let query_embedder = crate::rag_vector_provider::local_embedder_from_config(
            std::env::var(crate::rag_vector_provider::EMBED_URL_ENV)
                .ok()
                .as_deref(),
            std::env::var(crate::rag_vector_provider::EMBED_MODEL_ENV)
                .ok()
                .as_deref(),
        )
        .unwrap_or_else(|rejected| {
            // Fixed label only: the configured URL may carry credentials.
            eprintln!(
                "fw-daemon: {} refused ({}); vector retrieval disabled",
                crate::rag_vector_provider::EMBED_URL_ENV,
                rejected.0
            );
            Arc::new(crate::rag_vector_provider::UnavailableEmbedder)
        });
        let vectors = rag_root.join(crate::rag_vector_provider::VECTORS_SUBDIR);
        if crate::storage::verify_dir_no_reparse(&vectors).is_ok()
            && let Some(provider) = crate::rag_vector_provider::CompactCollectionVectorProvider::for_fw_dir(
                &rag_root, query_embedder, rag_path.as_deref(),
            )
        {
            composite_rag = composite_rag.with_vectors(Arc::new(provider));
        }
        let mut stage = crate::dynamic_rag::DynamicRagStage::with_policy_store(
            crate::dynamic_rag::RagPolicyStore::new(dir),
            Some(Arc::new(composite_rag)),
        );
        stage.rag_root = Some(rag_root.clone());
        let dynamic_rag_stage = Arc::new(stage);
        // One durable steer queue for every web host config: they share the file.
        let steer_queue = Arc::new(crate::web_host_routes::PromptSteerQueue::durable(dir));
        if !options.shared_state
            && let Some(journal) = &journal
        {
            let moved = steer_queue.reconcile_finished(journal);
            if moved > 0 {
                eprintln!("[web-host] carried {moved} steer(s) from finished prompts to their threads");
            }
        }
        let configure = |mut web_host: WebHostConfig| {
            web_host.journal = journal.clone();
            web_host.prompt_steer_queue = Arc::clone(&steer_queue);
            web_host.frozen_context = Some(Arc::clone(&frozen));
            web_host.task_routing_toggles = Some(ToggleStore::new(dir));
            let web_host = if let Some(ref executor) = shared_prompt_executor {
                web_host.with_prompt_executor(Arc::clone(executor))
            } else {
                web_host
            };
            web_host.with_dynamic_rag(Arc::clone(&dynamic_rag_stage)).with_trace_history(dir)
        };
        if web_host_config.is_none() && shared_prompt_executor.is_some() {
            schedule_web = Some(configure(WebHostConfig::default()));
        }
        let web_host_config = web_host_config.map(configure).map(|web| {
            if options.usage_limit_recovery {
                let web = web.with_usage_limit_recovery();
                // Only the primary sweeps held prompts, so only it may own the saved ones.
                if options.shared_state { web } else { web.with_outage_recovery(dir) }
            } else {
                web
            }
        });
        refill_web = web_host_config.clone();
        let wake_router =
            match crate::wake_router::WakeRouter::open(options.wake_router.clone(), dir) {
                Ok(router) => router,
                Err(_) => {
                    eprintln!("fw-daemon: wake router store unavailable");
                    None
                }
            };
        let server = server
            .with_environment(options.environment)
            .with_t3_quota_config(options.t3_quota.clone())
            .with_token_economics_summary(
                options.token_economics_summary.clone(),
                options.token_economics_rates.clone(),
            )
            .with_workload_balancer(dir.to_path_buf())
            .with_license_config(license)
            .with_rw_options(dir.to_path_buf(), skill_dir)
            .with_resource_telemetry()
            .with_live_services(live_services)
            .with_schedules(schedule_access.clone())
            .with_wake_router(wake_router)
            .with_hook_timers(hook_timer_access.clone())
            .with_colab_controller(colab);
        let server = if let Some(ref store) = feature_requests_store {
            server.with_feature_requests(Arc::clone(store))
        } else {
            server
        };
        let server = if let Some(ref dispatcher) = fr_dispatcher {
            server.with_feature_request_dispatcher(Arc::clone(dispatcher))
        } else {
            server
        };
        let server = if let Some(web_host) = web_host_config {
            server.with_web_host(web_host)
        } else {
            server
        };
        let server = if !options.workspace_roots.is_empty() {
            server.with_workspace_roots(options.workspace_roots.clone())
        } else {
            server
        };
        if let Some(service) = harness_service {
            server.with_harness(service)
        } else {
            server
        }
    });
    let mut refill = slot_refill_publisher::live::SlotRefillRuntime::with_providers(
        http.as_ref().and_then(|server| server.auto_policy_store()).cloned()
            .unwrap_or_else(|| crate::auto_policy::AutoPolicyStore::new(dir)),
        options.providers.clone(),
    );
    let failover = http.as_ref().and_then(|server| server.lease_balancer());
    if let Some(b) = &failover {
        refill.failover = Some(b.clone());
        schedule_access.bind_failover(b.clone());
    }
    refill.queue.root = Some(fw_dir.clone());
    refill.pr_snapshot = Some(pr_snapshot);
    refill.telemetry = http.as_ref().and_then(|server| server.resource_telemetry());
    let pressure = refill.telemetry.as_ref().map(|t| t.pressure.clone()).unwrap_or_default();
    if let Some(service) = schedule_access.service() {
        service.bind_pressure(&pressure);
    }
    let background = crate::resource_telemetry::Background::new(pressure);
    let restart = http.as_ref().and_then(|server| server.restart_control()).unwrap_or_default();
    restart.arm(shutdown::restart_plan(options));
    let gate = restart.gate();
    let phone_pwa = phone_pwa.map(|server| server.with_devices(dir, options.environment));
    let phone_pwa_worker = phone_pwa.map(PhonePwaWorker::spawn).transpose()?;
    let hook_timer_worker = hook_timer_access
        .service()
        .filter(|_| !options.shared_state)
        .map(|service| {
            HookTimerWorker::spawn_gated(
                Arc::clone(service),
                options.hook_timers.tick_interval,
                gate.clone(),
            )
        })
        .transpose()?;
    let rag_auto_sync_worker = rag_auto_sync_plan
        .filter(|(state, _)| state.prepare_worker(options.shared_state, &background))
        .map(|(state, path)| {
            crate::rag_indexer::AutoSyncWorker::spawn(
                state,
                path,
                rag_root,
                crate::dynamic_rag::RagPolicyStore::new(dir),
                crate::host::ram_percent,
            )
        })
        .transpose()?;
    let fr_worker = fr_dispatcher
        .as_ref()
        .filter(|_| !options.shared_state)
        .map(|dispatcher| {
            FeatureRequestDispatcherWorker::spawn_gated(
                Arc::clone(dispatcher),
                DEFAULT_FR_DISPATCH_INTERVAL,
                gate.clone(),
            )
        })
        .transpose()?;
    let colab_keepwarm = if !options.shared_state && options.colab_keepwarm.enabled {
        http.as_ref()
            .and_then(|server| server.colab_controller().cloned())
            .map(|controller| {
                ColabKeepWarmWorker::spawn_for_dir(
                    controller,
                    options.colab_keepwarm.clone(),
                    dir.to_path_buf(),
                )
            })
            .transpose()?
    } else {
        None
    };
    // Validated once at startup: a configured but invalid worktree service fails the run
    // instead of silently serving 503s; an unconfigured one stays off (503).
    let worktrees = if http.is_some() {
        options
            .worktrees
            .build_service()
            .map_err(|e| invalid(format!("{WORKTREES_CONFIG_KEY}: {e}")))?
            .map(|mut service| {
                service.bridge_db = crate::t3_integration::state_path();
                Arc::new(service)
            })
    } else {
        None
    };
    crate::execution_journal::reconcile(dir)?;
    let sessions = if http.is_some() {
        let store = ThreadStore::open(dir).map_err(|e| invalid(e.to_string()))?;
        // A second process starting does not imply that the primary's runs ended.
        if !options.shared_state
            && let Err(error) = store.reconcile_interrupted_runs(Utc::now())
        {
            eprintln!("warning: interrupted run recovery failed: {error}");
        }
        // Child dependencies are delivered when their completion reaches the inbox,
        // including completions recovered while the service starts.
        let delivered = journal.as_ref().map(|journal| {
            crate::web_host_routes::durable_turn::child_delivery_recorder(Arc::clone(journal))
        });
        let mut sessions =
            SessionService::for_daemon(store, runner, options.shared_state, delivered);
        sessions.project_rules = Some(rules);
        sessions.admission = gate.clone();
        sessions.loopback_executor = shared_harness;
        sessions.outages = refill_web.as_ref().and_then(|web| web.outages.clone());
        sessions.delegate_logs_enabled = options.delegate_logs_enabled;
        sessions.verify_endpoint_enabled = options.verify_endpoint_enabled;
        // `isolation: "worktree"` delegates reuse the configured worktree manager.
        sessions.set_worktree_provisioner(
            worktrees
                .clone()
                .map(|service| service as Arc<dyn crate::runner::DelegateWorktrees>),
        );
        if !options.shared_state && !options.demo_mode {
            sessions.pr_watch_config = options.pr_watch_config.clone();
        }
        if options.pr_watch_enabled {
            sessions.prepare_pr_watcher()?;
            *sessions.pr_watch_enabled.get_mut() = true;
        }
        if let Some(journal) = &journal {
            // A child run that ended without delivery, or disappeared, is lost.
            journal.set_child_probe(crate::web_host_routes::durable_turn::delegate_store_probe(
                sessions.thread_store(),
            ));
            // A second process starting does not imply that the primary's child runs ended.
            if !options.shared_state {
                match journal.reconcile_dependencies() {
                    Ok(0) => {}
                    Ok(lost) => eprintln!("[web-host] {lost} child dependenc(ies) marked lost"),
                    Err(err) => eprintln!("warning: dependency reconciliation failed: {err:?}"),
                }
            }
        }
        let sessions = sessions.into_shared();
        let telemetry = refill.telemetry.clone();
        sessions.set_relaunch_context(options.providers.clone(), mailbox_live.clone(), telemetry);
        crate::wake_inbox::delivery_adapter::dispatch(&sessions, mailbox_live.as_ref());
        if let Some(service) = &worktrees {
            if !options.shared_state {
                refill.worktrees = Some(service.clone());
            }
            service.start_cleanup_with_budget(
                dir, &sessions, options.shared_state, background.clone(),
            )?;
        }
        if let Some(server) = &http {
            // Live subagent cards refresh on these events. Polling stays as the fallback.
            sessions.subscribe(Arc::new(crate::delegate_events::DelegateEventSink::new(
                server.event_bus().clone(), dir,
            )));
            server.attach_schedule_routes(&schedule_routes, sessions.clone(), schedule_web);
        }
        Some(sessions)
    } else {
        None
    };
    let scheduler = if let Some(service) = schedule_access.service() {
        Some(SchedulerWorker::spawn_gated(
            Arc::clone(service),
            options.schedules.tick_interval,
            gate.clone(),
        )?)
    } else if let Some(service) = schedule_access.manual_run_service() {
        Some(SchedulerWorker::spawn_manual_gated(Arc::clone(service), gate.clone())?)
    } else {
        None
    };
    let path = dir.join("status.json");
    let mut status = match read(&path, 192 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        Some(s) if s.is_object() => s,
        _ => empty_status(),
    };
    // HTTP serves this snapshot before the first poll. The runtime environment
    // is already known, even though the cached readings have no fresh evidence.
    status["environment"] = json!(options.environment.as_str());
    let startup_prec = super::status::record_startup_context_precedence(dir, &startup_skill_dir, log, &mut status).to_status_json();
    if let Some(server) = &mut http {
        let workers = crate::runtime_capabilities::RuntimeWiring {
            runner_attached: has_runner,
            refill_web_attached: refill_web.is_some(),
            pr_watcher_attached: sessions
                .as_ref()
                .is_some_and(|svc| svc.pr_watcher().is_some()),
            hook_timer_worker_running: hook_timer_worker.is_some(),
            schedule_executor_attached: schedules_execute,
            scheduler_running: scheduler.is_some() && schedule_access.service().is_some(),
            ..Default::default()
        };
        server.capture_runtime(options, workers);
    }
    let http = http.map(Arc::new);
    // Publish immutable snapshots to HTTP workers. Start accepting before
    // even the first provider poll, which may block on external tools.
    let mut dispatch = if let Some(server) = &http {
        let verifier = verify_backend.or_else(|| {
            worktrees
                .as_ref()
                .map(|service| service.clone() as Arc<dyn crate::worktrees::VerifyBackend>)
        });
        Some(server.start_dispatch(
            &Snapshot { status: &status, providers: &options.providers },
            sessions.clone(),
            worktrees,
            verifier,
        )?)
    } else {
        None
    };
    let coach_worker = coach
        .filter(|_| !stop.load(Ordering::Acquire))
        .map(|runner| runner.spawn(gate.clone()))
        .transpose()?;
    let workers = shutdown::Workers {
        colab_keepwarm,
        rag_auto_sync: rag_auto_sync_worker,
        feature_requests: fr_worker,
        hook_timers: hook_timer_worker,
        scheduler,
        phone_pwa: phone_pwa_worker,
        agy_sessions,
    };
    let mut poll = start_poll();
    let mut telemetry = crate::telemetry_sqlite::Store::from_env(dir);
    if !options.shared_state && !slot_refill_publisher::live::enabled(dir) {
        // Feature off: never leave an old observation for the hook to read.
        let _ = slot_refill_publisher::clear(dir);
    }
    refill.meters = refill_meters.clone();
    let mut refill_worker = (!options.shared_state).then(|| {
        super::slot_refill_worker::Worker::start(
            gate.clone(), refill, refill_web.clone(), sessions.clone().filter(|_| has_runner),
        )
    }).transpose()?;
    let mut next = Instant::now();
    let mut next_lease_poll = next;
    let mut next_refill = next;
    let mut next_cancel_poll = next;
    let db_maintenance = crate::db_maintenance::DbMaintenanceTicker::new(dir.to_path_buf())
        .with_background(background);
    let stuck_turn_watchdog = crate::t3_chat::StuckTurnWatchdog::from_env();
    let mut status_observed_at = None;
    let (mut stop_check, mut estop_check, mut estop_poller) = (next, next, crate::estop::Poller::new(dir));
    let mut restarting = false;
    let mut probe_ready = true;
    let _hygiene = (!options.shared_state).then(|| {
        let activity = http.as_ref().map(|server| server.worktree_activity.clone()).unwrap_or_default();
        crate::build_hygiene::Worker::start(dir, activity, crate::runtime::HYGIENE_SIGNALS)
    }).transpose()?;
    heartbeat.ready();
    while !stop.load(Ordering::Relaxed) {
        heartbeat.tick();
        if stop_check_due(&mut stop_check, Instant::now()) && regular_exists_no_follow(&stopped)? { break; }
        let slow_tick = estop_poll_due(&mut estop_check, Instant::now());
        if slow_tick && let Some(server) = &http {
            estop_poller.poll(server.event_bus());
        }
        if restart.poll(dir, || {
            shutdown::census(&restart, http.as_ref(), sessions.as_ref(), journal.as_ref())
        }) {
            restarting = !shutdown::stop_requested(stop, dir);
            break;
        }
        if !options.shared_state && Instant::now() >= next_lease_poll {
            if let Some(b) = &failover { b.poll_lease(); b.poll_config_sync(); }
            next_lease_poll = Instant::now() + Duration::from_secs(10);
        }
        if Instant::now() >= next {
            let started = Instant::now();
            let observed_at = crate::clock::epoch_now();
            let sample = poll();
            let valid = matches!(sample, Ok(Value::Object(_)));
            match sample {
                Ok(Value::Object(mut s)) => {
                    s.entry("error").or_insert(Value::Null);
                    status = Value::Object(s);
                }
                Ok(_) => status["error"] = json!("invalid poll snapshot"),
                Err(e) => status["error"] = json!(e.to_string()),
            }
            // Heartbeat updated_at also advances on errors. Never renew refill
            // evidence from a failed poll or from the previous on-disk status.
            status_observed_at = slot_refill_publisher::live::poll_observation(&status, valid, observed_at);
            if refill_worker.is_some() || schedules_execute {
                refill_meters.publish(&status, status_observed_at);
            }
            let poll_duration = started.elapsed();
            if let Some(snapshot) = status.as_object_mut() {
                snapshot.remove("cache_warming");
                if !options.shared_state && valid && snapshot["error"].is_null()
                    && let Some(web) = &refill_web
                    && let Some(advice) = web.cache_monitor.tick(Instant::now(), || {
                        web.task_routing_toggles.as_ref()?.load().ok()
                    })
                {
                    snapshot.insert("cache_warming".into(), advice);
                }
            }
            status["pid"] = json!(std::process::id());
            status["start_time_s"] = json!(start_time_s);
            status["interval_s"] = json!(interval.as_secs_f64());
            status["updated_at"] = json!(Utc::now().to_rfc3339());
            status["environment"] = json!(options.environment.as_str());
            status["context_precedence"] = startup_prec.clone();
            let bytes = serde_json::to_vec(&status)?;
            if bytes.len() > 192 * 1024 {
                return Err(invalid("oversized heartbeat"));
            }
            // Only the primary publishes its PID and heartbeat to the shared file.
            if !options.shared_state {
                atomic(&path, &bytes, None)?;
                let _ = crate::balance_input::publish(dir, &status, valid);
            }
            if let Some(store) = &mut telemetry {
                store.record_heartbeat(
                    started.elapsed(),
                    poll_duration,
                    !status["error"].is_null(),
                );
            }
            if let Some(dispatch) = &dispatch {
                dispatch.publish(&status);
            }
            if let Some(server) = &http {
                crate::estop::publish_reading(dir, server.event_bus(), status.clone());
                if !options.shared_state
                    && options.usage_limit_recovery
                    && let Some(sessions) = &sessions
                    && let Ok(_permit) = gate.try_enter(WorkKind::Prompt)
                {
                    server.tick_usage_limit_recovery(
                        &Snapshot { status: &status, providers: &options.providers },
                        sessions,
                        Utc::now(),
                    );
                }
                server.refresh_token_economics();
            }
            next = Instant::now() + interval;
        }
        // Only the primary dispatches. Re-read settings even when disabled at startup.
        if let Some(worker) = &mut refill_worker && Instant::now() >= next_refill {
            worker.submit(&status, status_observed_at)?;
            next_refill = Instant::now() + SLOT_REFILL_INTERVAL;
        }
        // Every daemon, primary or peer, honors cancels recorded for children it owns.
        if Instant::now() >= next_cancel_poll {
            if let Some(sessions) = &sessions {
                sessions.honor_cancel_intents(Utc::now());
            }
            next_cancel_poll = Instant::now() + CANCEL_INTENT_POLL_INTERVAL;
        }
        if probe_ready { api.serve_one(&status)?; }
        if slow_tick && !options.shared_state && let Ok(permit) = gate.try_enter(WorkKind::Watch) {
            // Each started thread keeps its own permit until it ends.
            db_maintenance.spawn_tick_if_due(permit.clone());
            if let Some(watcher) = sessions.as_ref().and_then(|svc| svc.pr_watcher()) {
                watcher.spawn_tick_if_due(crate::pr_watch::DEFAULT_TICK_INTERVAL, permit.clone());
            }
            if let Some(svc) = sessions.as_ref() {
                x_watcher.spawn_tick_if_due(&svc.wake_inbox(), permit.clone());
                if let Some(live) = &mailbox_live {
                    stuck_turn_watchdog.spawn_tick_if_due(live, svc.thread_store(), permit.clone());
                }
                if let Some(server) = &http {
                    let snap = Snapshot { status: &status, providers: &options.providers };
                    server.tick_account_watch_drain(&account_watch_drainer, &snap, svc, Some(x_watcher.fw_dir()), Utc::now());
                }
            }
        }
        if let Some(dispatch) = &mut dispatch {
            dispatch.check()?;
        }
        let mut deadline = next.min(stop_check).min(estop_check).min(next_cancel_poll);
        if !options.shared_state { deadline = deadline.min(next_refill).min(next_lease_poll); }
        probe_ready = api.wait_until(deadline);
    }
    let handoff = failover.filter(|_| !options.shared_state);
    let exit = shutdown::Exit { dir, stop, restarting, gate, sessions: sessions.as_ref(), http: http.as_ref(), handoff };
    Ok(shutdown::finish(exit, (refill_worker, coach_worker, dispatch), workers))
}
