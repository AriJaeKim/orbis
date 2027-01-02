mod heartbeat;
mod startup;
mod wiring;
mod workers;

use self::{
    heartbeat::{Heartbeat, Reading},
    startup::{Controls, Site},
    wiring::{ExecutorInputs, LiveInputs, LiveWiring, OptionalServices, WebInputs},
    workers::{EarlyWorkers, WorkerInputs},
};
use super::{
    LicenseConfig, Options, RunOutcome,
    admission::{AdmissionGate, Permit, WorkKind},
    paths::default_runtime_fw_dir,
    resolve_skill_dir_for_state_dir,
    restart::RestartControl,
    shutdown,
    signals::{StopProbe, estop_poll_due, stop_check_due},
    status::{empty_status, schedule_cloud_snapshot},
};
use crate::{
    api::Api,
    db_maintenance::DbMaintenanceTicker,
    feature_requests::{FeatureRequestDispatcher, FeatureRequestStore},
    harness_api::HarnessService,
    http::{LoopbackServer, Snapshot, schedule_dispatch},
    live_routes::LiveServices,
    resource_telemetry::Background,
    runner::{AgentRunner, SessionService},
    schedules::{ScheduleAccess, SchedulerWorker},
    service::notify::LoopHeartbeat,
    slot_refill_publisher::{
        self,
        live::{MeterUpdates, SlotRefillRuntime},
    },
    storage::{atomic, ensure_dir_no_reparse, invalid, lock, read, regular_exists_no_follow},
    t3_chat::StuckTurnWatchdog,
    threads::ThreadStore,
    toggles::ToggleStore,
    web_host_routes::{
        AgySessions, HarnessPromptExecutor, PromptExecutor, PromptExecutorFeatureRequestSink,
        PromptExecutorScheduleDispatcher, WebHostConfig, durable_turn::Journal,
    },
    workload_balancer::WorkloadBalancer,
    worktrees::{VerifyBackend, WorktreeService},
    x_watch::{AccountWatchDrainer, XWatcher},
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
    verify_backend: Option<Arc<dyn VerifyBackend>>,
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
    let heartbeat = LoopHeartbeat::start();
    if options.harness.enabled && !options.http.enabled {
        return Err(invalid("native_harness.enabled requires daemon_http.enabled"));
    }
    prepare_state_dir(dir)?;
    let stopped = dir.join("stopped.json");
    if regular_exists_no_follow(&stopped)? {
        return Ok(RunOutcome::Finished);
    }
    let (lock_name, descriptor, log) = state_names(options);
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
    let (api, http, phone_pwa) = startup::bind_api(dir, descriptor, log, options)?;
    let skill_dir = resolve_skill_dir_for_state_dir(dir).unwrap_or_else(|| PathBuf::from("."));
    let startup_skill_dir = skill_dir.clone();
    let fw_dir = default_runtime_fw_dir().unwrap_or_else(|| skill_dir.clone());
    let mut mailbox_live = None;
    let site = Site { dir, options, skill_dir: &startup_skill_dir, fw_dir: &fw_dir };
    let x_watcher = XWatcher::new(fw_dir.clone(), Arc::new(crate::x_watch::CurlFetch));
    let account_watch_drainer = AccountWatchDrainer::new();
    let (rag_path, rag_root) = crate::rag_admin::profile_rag_index(dir, &skill_dir, &fw_dir);
    let rules = crate::project_rules::Source(dir.to_path_buf(), options.workspace_roots.clone());
    let frozen = crate::frozen_context::Store::new(rules.clone());
    let harness_service = http.as_ref().and_then(|server| harness_service(site, server, &frozen));
    let colab = startup::colab_controller(site);
    let shared_local_concurrency = Arc::new(crate::auto_router::LocalConcurrencyTracker::default());
    let agy_sessions = AgySessions::stopped_by(http.as_ref().map(|s| s.event_bus()));
    let refill_meters = MeterUpdates::default();
    let shared_harness = harness_service.as_ref().map(|service| {
        let (rules, local_concurrency) = (&rules, &shared_local_concurrency);
        wiring::harness_executor(service, &ExecutorInputs {
            site, rules, colab: &colab, local_concurrency,
            refill_meters: &refill_meters, agy_sessions: &agy_sessions,
        })
    });
    let shared_prompt_executor =
        shared_harness.clone().map(|executor| executor as Arc<dyn PromptExecutor>);
    let schedule_routes = schedule_dispatch::Routes::default();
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
    let hook_timer_access = startup::hook_timer_access(site, http.is_some());
    let web_host_config = startup::web_host_config(options, http.is_some())?;
    let feature_requests_store = http.as_ref().map(|_| Arc::new(FeatureRequestStore::new(dir)));
    let fr_dispatcher = feature_request_dispatcher(
        dir, feature_requests_store.as_ref(), shared_prompt_executor.as_ref(), &schedule_routes,
    );
    let coach = startup::coach_runner(site);
    let mut rag_auto_sync_plan = None;
    let mut refill_web = None;
    let has_runner = runner.is_some();
    let mut schedule_web = None;
    let pr_snapshot: Arc<dyn crate::live_routes::PrSnapshotBackend> =
        Arc::new(crate::live_routes::LocalPrSnapshotBackend::with_gh());
    let journal = http.as_ref().map(|_| Journal::open(dir))
        .transpose().map_err(io::Error::other)?.map(Arc::new);
    let http = http.map(|server| {
        let license = options.license.clone()
            .unwrap_or_else(|| LicenseConfig::for_skill_dir(&skill_dir));
        let live = wiring::live_wiring(&LiveInputs {
            site, pr_snapshot: &pr_snapshot, colab: &colab, coach: coach.as_ref(),
            rag_path: rag_path.as_deref(), rag_root: &rag_root,
        });
        let LiveWiring { services: live_services, mailbox, rag_auto_sync_plan: plan, rag_stage } = live;
        mailbox_live = Some(mailbox);
        rag_auto_sync_plan = plan;
        let (web_host, for_schedules) = wiring::web_hosts(&WebInputs {
            site, journal: journal.as_ref(), frozen: &frozen,
            executor: shared_prompt_executor.as_ref(), rag_stage: &rag_stage,
        }, web_host_config);
        schedule_web = for_schedules;
        refill_web = web_host.clone();
        let wake_router = wiring::open_wake_router(site);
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
        wiring::attach_optional(server, site, OptionalServices {
            feature_requests: feature_requests_store.as_ref(), fr_dispatcher: fr_dispatcher.as_ref(),
            web_host, harness: harness_service,
        })
    });
    let Controls { mut refill, failover, background, restart } =
        startup::bind_controls(site, http.as_ref(), pr_snapshot, &schedule_access);
    let gate = restart.gate();
    let early_workers = workers::spawn(WorkerInputs {
        site, http: http.as_ref(), phone_pwa, hook_timer_access: &hook_timer_access,
        rag_auto_sync_plan, rag_root, fr_dispatcher: fr_dispatcher.as_ref(),
        background: &background, gate,
    })?;
    let worktrees = startup::worktree_service(options, http.is_some())?;
    crate::execution_journal::reconcile(dir)?;
    let sessions = if let Some(server) = &http {
        Some(open_sessions(SessionInputs {
            site, server, runner, rules, shared_harness, gate, journal: journal.as_ref(),
            refill_web: refill_web.as_ref(), mailbox_live: mailbox_live.as_ref(),
            worktrees: worktrees.as_ref(), background: &background,
            schedule_routes: &schedule_routes, schedule_web,
        }, &mut refill)?)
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
    serve(Launch {
        site, interval, stop, stopped: &stopped, log, start_time_s, heartbeat: &heartbeat, api: &api,
        restart: &restart, journal: journal.as_ref(), schedule_access: &schedule_access,
        schedules_execute, has_runner, x_watcher: &x_watcher,
        account_watch_drainer: &account_watch_drainer, mailbox_live: mailbox_live.as_ref(),
        refill_web: refill_web.as_ref(), refill_meters: &refill_meters,
        verify_backend, coach, agy_sessions, http, refill, failover, background, early_workers,
        worktrees, sessions, scheduler,
    }, start_poll)
}

fn prepare_state_dir(dir: &Path) -> io::Result<()> {
    crate::auth_store::repair_acl_if_present(dir);
    ensure_dir_no_reparse(dir)?;
    // Pin a manually paused directory before startup writers can replace it,
    // including when HTTP (and therefore SSE polling) is disabled.
    let _ = crate::estop::active(dir);
    Ok(())
}

/// Lock, API descriptor and log file names. A staging daemon shares the directory.
fn state_names(options: &Options) -> (&'static str, &'static str, &'static str) {
    if options.shared_state {
        (
            "daemon.staging.lock",
            "local-api.staging.json",
            "daemon.staging.log",
        )
    } else {
        ("daemon.lock", "local-api.json", "daemon.log")
    }
}

fn harness_service(
    site: Site<'_>,
    server: &LoopbackServer,
    frozen: &Arc<crate::frozen_context::Store>,
) -> Option<Arc<HarnessService>> {
    let Site { dir, options, skill_dir, .. } = site;
    if options.harness.enabled {
        Some(Arc::new(
            HarnessService::from_config(options.harness.clone())
                .with_hermes_policy(dir, skill_dir, &options.providers)
                .with_frozen_context(Arc::clone(frozen))
                .with_events(server.event_bus().clone()),
        ))
    } else {
        None
    }
}

fn feature_request_dispatcher(
    dir: &Path,
    store: Option<&Arc<FeatureRequestStore>>,
    executor: Option<&Arc<dyn PromptExecutor>>,
    schedule_routes: &schedule_dispatch::Routes,
) -> Option<Arc<FeatureRequestDispatcher>> {
    let (store, executor) = store.zip(executor)?;
    Some(Arc::new(FeatureRequestDispatcher::new(
        Arc::clone(store),
        Some(ToggleStore::new(dir)),
        Arc::new(
            PromptExecutorFeatureRequestSink::new(Arc::clone(executor))
                .with_routes(schedule_routes.clone()),
        ),
    )))
}

struct SessionInputs<'a> {
    site: Site<'a>,
    server: &'a LoopbackServer,
    runner: Option<Arc<dyn AgentRunner>>,
    rules: crate::project_rules::Source,
    shared_harness: Option<Arc<HarnessPromptExecutor>>,
    gate: &'a AdmissionGate,
    journal: Option<&'a Arc<Journal>>,
    refill_web: Option<&'a WebHostConfig>,
    mailbox_live: Option<&'a LiveServices>,
    worktrees: Option<&'a Arc<WorktreeService>>,
    background: &'a Background,
    schedule_routes: &'a schedule_dispatch::Routes,
    schedule_web: Option<WebHostConfig>,
}

fn open_sessions(
    inputs: SessionInputs<'_>,
    refill: &mut SlotRefillRuntime,
) -> io::Result<Arc<SessionService>> {
    let SessionInputs {
        site: Site { dir, options, .. }, server, runner, rules, shared_harness, gate, journal,
        refill_web, mailbox_live, worktrees, background, schedule_routes, schedule_web,
    } = inputs;
    let store = ThreadStore::open(dir).map_err(|e| invalid(e.to_string()))?;
    // A second process starting does not imply that the primary's runs ended.
    if !options.shared_state
        && let Err(error) = store.reconcile_interrupted_runs(Utc::now())
    {
        eprintln!("warning: interrupted run recovery failed: {error}");
    }
    // Child dependencies are delivered when their completion reaches the inbox,
    // including completions recovered while the service starts.
    let delivered = journal.map(|journal| {
        crate::web_host_routes::durable_turn::child_delivery_recorder(Arc::clone(journal))
    });
    let mut sessions =
        SessionService::for_daemon(store, runner, options.shared_state, delivered);
    sessions.project_rules = Some(rules);
    sessions.admission = gate.clone();
    sessions.loopback_executor = shared_harness;
    sessions.outages = refill_web.and_then(|web| web.outages.clone());
    sessions.delegate_logs_enabled = options.delegate_logs_enabled;
    sessions.verify_endpoint_enabled = options.verify_endpoint_enabled;
    // `isolation: "worktree"` delegates reuse the configured worktree manager.
    sessions.set_worktree_provisioner(
        worktrees
            .cloned()
            .map(|service| service as Arc<dyn crate::runner::DelegateWorktrees>),
    );
    if !options.shared_state && !options.demo_mode {
        sessions.pr_watch_config = options.pr_watch_config.clone();
    }
    if options.pr_watch_enabled {
        sessions.prepare_pr_watcher()?;
        *sessions.pr_watch_enabled.get_mut() = true;
    }
    if let Some(journal) = journal {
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
    sessions.set_relaunch_context(options.providers.clone(), mailbox_live.cloned(), telemetry);
    crate::wake_inbox::delivery_adapter::dispatch(&sessions, mailbox_live);
    if let Some(service) = worktrees {
        if !options.shared_state {
            refill.worktrees = Some(service.clone());
        }
        service.start_cleanup_with_budget(
            dir, &sessions, options.shared_state, background.clone(),
        )?;
    }
    // Live subagent cards refresh on these events. Polling stays as the fallback.
    sessions.subscribe(Arc::new(crate::delegate_events::DelegateEventSink::new(
        server.event_bus().clone(), dir,
    )));
    server.attach_schedule_routes(schedule_routes, sessions.clone(), schedule_web);
    Ok(sessions)
}

/// Everything startup hands to the serving phase.
struct Launch<'a> {
    site: Site<'a>,
    interval: Duration,
    stop: &'a AtomicBool,
    stopped: &'a Path,
    log: &'a str,
    start_time_s: Option<u64>,
    heartbeat: &'a LoopHeartbeat,
    api: &'a Api,
    restart: &'a RestartControl,
    journal: Option<&'a Arc<Journal>>,
    schedule_access: &'a ScheduleAccess,
    schedules_execute: bool,
    has_runner: bool,
    x_watcher: &'a Arc<XWatcher>,
    account_watch_drainer: &'a Arc<AccountWatchDrainer>,
    mailbox_live: Option<&'a LiveServices>,
    refill_web: Option<&'a WebHostConfig>,
    refill_meters: &'a MeterUpdates,
    verify_backend: Option<Arc<dyn VerifyBackend>>,
    coach: Option<Arc<super::coach::Runner>>,
    agy_sessions: AgySessions,
    http: Option<LoopbackServer>,
    refill: SlotRefillRuntime,
    failover: Option<Arc<WorkloadBalancer>>,
    background: Background,
    early_workers: EarlyWorkers,
    worktrees: Option<Arc<WorktreeService>>,
    sessions: Option<Arc<SessionService>>,
    scheduler: Option<SchedulerWorker>,
}

/// Opens the HTTP dispatch pool, then runs the heartbeat loop until a stop or restart.
fn serve<P>(launch: Launch<'_>, start_poll: impl FnOnce() -> P) -> io::Result<RunOutcome>
where
    P: FnMut() -> io::Result<Value>,
{
    // Bindings drop in reverse order. On an error the scheduler stops first, then the
    // sessions are released, then the early workers stop.
    let Launch {
        site, interval, stop, stopped, log, start_time_s, heartbeat, api, restart, journal,
        schedule_access, schedules_execute, has_runner, x_watcher, account_watch_drainer,
        mailbox_live, refill_web, refill_meters, verify_backend, coach, agy_sessions, mut http,
        mut refill, failover, background, early_workers, worktrees, sessions, scheduler,
    } = launch;
    let Site { dir, options, .. } = site;
    let gate = restart.gate();
    let path = dir.join("status.json");
    let mut status = load_status(&path, options);
    let startup_prec = super::status::record_startup_context_precedence(dir, site.skill_dir, log, &mut status).to_status_json();
    // Request threads and workers share this document instead of copying it.
    let mut status = Arc::new(status);
    if let Some(server) = &mut http {
        let workers = crate::runtime_capabilities::RuntimeWiring {
            runner_attached: has_runner,
            refill_web_attached: refill_web.is_some(),
            pr_watcher_attached: sessions
                .as_ref()
                .is_some_and(|svc| svc.pr_watcher().is_some()),
            hook_timer_worker_running: early_workers.hook_timers.is_some(),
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
                .map(|service| service.clone() as Arc<dyn VerifyBackend>)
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
        colab_keepwarm: early_workers.colab_keepwarm,
        rag_auto_sync: early_workers.rag_auto_sync,
        feature_requests: early_workers.feature_requests,
        hook_timers: early_workers.hook_timers,
        scheduler,
        phone_pwa: early_workers.phone_pwa,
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
            gate.clone(), refill, refill_web.cloned(), sessions.clone().filter(|_| has_runner),
        )
    }).transpose()?;
    let mut due = Deadlines::all_at(Instant::now());
    let ticks = WatchTicks {
        db_maintenance: DbMaintenanceTicker::new(dir.to_path_buf()).with_background(background),
        stuck_turn_watchdog: StuckTurnWatchdog::from_env(),
        x_watcher, account_watch_drainer, mailbox_live,
    };
    let mut status_observed_at = None;
    let mut estop_poller = crate::estop::Poller::new(dir);
    let mut stop_probe = StopProbe::new(dir, stopped, Instant::now());
    let mut restarting = false;
    let mut probe_ready = true;
    let _hygiene = (!options.shared_state).then(|| {
        let activity = http.as_ref().map(|server| server.worktree_activity.clone()).unwrap_or_default();
        crate::build_hygiene::Worker::start(dir, activity, crate::runtime::HYGIENE_SIGNALS)
    }).transpose()?;
    let beat = Heartbeat {
        site, interval, start_time_s, startup_prec: &startup_prec, refill_web,
        meters: (refill_worker.is_some() || schedules_execute).then_some(refill_meters),
        http: http.as_ref(), sessions: sessions.as_ref(), gate,
    };
    heartbeat.ready();
    while !stop.load(Ordering::Relaxed) {
        heartbeat.tick();
        if stop_check_due(&mut due.stop_check, Instant::now()) && stop_probe.stopped(Instant::now())? { break; }
        let slow_tick = estop_poll_due(&mut due.estop_check, Instant::now());
        if slow_tick && let Some(server) = &http {
            estop_poller.poll(server.event_bus());
        }
        if restart.poll(dir, || {
            shutdown::census(restart, http.as_ref(), sessions.as_ref(), journal)
        }) {
            restarting = !shutdown::stop_requested(stop, dir);
            break;
        }
        if !options.shared_state && Instant::now() >= due.lease_poll {
            if let Some(b) = &failover { b.poll_lease(); b.poll_config_sync(); }
            due.lease_poll = Instant::now() + Duration::from_secs(10);
        }
        if Instant::now() >= due.poll {
            let reading = beat.sample(&mut poll, &mut status);
            status_observed_at = reading.observed_at;
            save_status(site, &path, &status, &reading)?;
            beat.publish(&reading, &status, telemetry.as_mut(), |status| {
                if let Some(dispatch) = &dispatch {
                    dispatch.publish(status);
                }
            });
            due.poll = Instant::now() + interval;
        }
        // Only the primary dispatches. Re-read settings even when disabled at startup.
        if let Some(worker) = &mut refill_worker && Instant::now() >= due.refill {
            worker.submit(&status, status_observed_at)?;
            due.refill = Instant::now() + SLOT_REFILL_INTERVAL;
        }
        // Every daemon, primary or peer, honors cancels recorded for children it owns.
        if Instant::now() >= due.cancel_poll {
            if let Some(sessions) = &sessions {
                sessions.honor_cancel_intents(Utc::now());
            }
            due.cancel_poll = Instant::now() + CANCEL_INTENT_POLL_INTERVAL;
        }
        if probe_ready { api.serve_one(&status)?; }
        if slow_tick && !options.shared_state && let Ok(permit) = gate.try_enter(WorkKind::Watch) {
            ticks.spawn_due(&status, options, sessions.as_ref(), http.as_ref(), &permit);
        }
        if let Some(dispatch) = &mut dispatch {
            dispatch.check()?;
        }
        probe_ready = api.wait_until(due.earliest(options.shared_state));
    }
    let handoff = failover.filter(|_| !options.shared_state);
    let exit = shutdown::Exit { dir, stop, restarting, gate, sessions: sessions.as_ref(), http: http.as_ref(), handoff };
    Ok(shutdown::finish(exit, (refill_worker, coach_worker, dispatch), workers))
}

/// When each periodic step of the loop runs next.
struct Deadlines {
    poll: Instant,
    lease_poll: Instant,
    refill: Instant,
    cancel_poll: Instant,
    stop_check: Instant,
    estop_check: Instant,
}

impl Deadlines {
    fn all_at(now: Instant) -> Self {
        Self {
            poll: now, lease_poll: now, refill: now, cancel_poll: now, stop_check: now, estop_check: now,
        }
    }

    /// Only the primary refills and renews the lease, so a peer ignores those deadlines.
    fn earliest(&self, shared_state: bool) -> Instant {
        let deadline =
            self.poll.min(self.stop_check).min(self.estop_check).min(self.cancel_poll);
        if shared_state { deadline } else { deadline.min(self.refill).min(self.lease_poll) }
    }
}

/// Reads the last saved status, or starts with an empty one.
fn load_status(path: &Path, options: &Options) -> Value {
    let mut status = match read(path, 192 * 1024)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    {
        Some(s) if s.is_object() => s,
        _ => empty_status(),
    };
    // HTTP serves this snapshot before the first poll. The runtime environment
    // is already known, even though the cached readings have no fresh evidence.
    status["environment"] = json!(options.environment.as_str());
    status
}

/// Serializes the status and, in the primary, saves it for other processes.
fn save_status(
    site: Site<'_>,
    path: &Path,
    status: &Value,
    reading: &Reading,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(status)?;
    if bytes.len() > 192 * 1024 {
        return Err(invalid("oversized heartbeat"));
    }
    // Only the primary publishes its PID and heartbeat to the shared file.
    if !site.options.shared_state {
        atomic(path, &bytes, None)?;
        let _ = crate::balance_input::publish(site.dir, status, reading.valid);
    }
    Ok(())
}

/// Background checks that share the loop's slow tick.
struct WatchTicks<'a> {
    db_maintenance: DbMaintenanceTicker,
    stuck_turn_watchdog: StuckTurnWatchdog,
    x_watcher: &'a Arc<XWatcher>,
    account_watch_drainer: &'a Arc<AccountWatchDrainer>,
    mailbox_live: Option<&'a LiveServices>,
}

impl WatchTicks<'_> {
    /// Each started thread keeps its own permit until it ends. The caller holds `permit`
    /// for the whole call, which also covers the account watch drain.
    fn spawn_due(
        &self,
        status: &Arc<Value>,
        options: &Options,
        sessions: Option<&Arc<SessionService>>,
        http: Option<&Arc<LoopbackServer>>,
        permit: &Permit,
    ) {
        let x_watcher = self.x_watcher;
        self.db_maintenance.spawn_tick_if_due(permit.clone());
        let Some(svc) = sessions else { return };
        if let Some(watcher) = svc.pr_watcher() {
            watcher.spawn_tick_if_due(crate::pr_watch::DEFAULT_TICK_INTERVAL, permit.clone());
        }
        x_watcher.spawn_tick_if_due(&svc.wake_inbox(), permit.clone());
        if let Some(live) = self.mailbox_live {
            self.stuck_turn_watchdog.spawn_tick_if_due(live, svc.thread_store(), permit.clone());
        }
        if let Some(server) = http {
            let snap = Snapshot { status, providers: &options.providers };
            server.tick_account_watch_drain(
                self.account_watch_drainer, &snap, svc, Some(x_watcher.fw_dir()), Utc::now(),
            );
        }
    }
}
