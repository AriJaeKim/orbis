//! Startup steps that depend only on the configuration and the bound listeners.
#![forbid(unsafe_code)]

use crate::{
    api::Api,
    colab_routes::{LocalColabController, StdColabProcessRunner},
    hook_timers::HookTimerAccess,
    http::LoopbackServer,
    phone_pwa::PhonePwaServer,
    resource_telemetry::Background,
    runtime::{
        Options, RuntimeEnvironment, WORKTREES_CONFIG_KEY, coach, restart::RestartControl,
        shutdown, status,
    },
    schedules::ScheduleAccess,
    slot_refill_publisher::live::SlotRefillRuntime,
    storage::invalid,
    web_host_routes::WebHostConfig,
    workload_balancer::WorkloadBalancer,
    worktrees::WorktreeService,
};
use std::{io, path::Path, sync::Arc};

/// The directories and options every startup step reads.
#[derive(Clone, Copy)]
pub(super) struct Site<'a> {
    pub(super) dir: &'a Path,
    pub(super) options: &'a Options,
    pub(super) skill_dir: &'a Path,
    pub(super) fw_dir: &'a Path,
}

pub(super) fn bind_api(
    dir: &Path,
    descriptor: &str,
    log: &str,
    options: &Options,
) -> io::Result<(Api, Option<LoopbackServer>, Option<PhonePwaServer>)> {
    Api::bind_with_listeners(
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
            let _ = status::append_daemon_log(dir, log, &message);
        },
    )
}

pub(super) fn colab_controller(site: Site<'_>) -> Arc<LocalColabController> {
    let colab_fw_dir = site
        .options
        .colab_fw_dir
        .clone()
        .unwrap_or_else(|| site.skill_dir.to_path_buf());
    Arc::new(LocalColabController::new(
        colab_fw_dir,
        site.dir.join("toggles.json"),
        Arc::new(StdColabProcessRunner),
    ))
}

pub(super) fn hook_timer_access(site: Site<'_>, serving: bool) -> HookTimerAccess {
    if site.options.hook_timers.enabled && serving {
        HookTimerAccess::open(site.dir)
    } else {
        HookTimerAccess::Disabled
    }
}

pub(super) fn web_host_config(options: &Options, serving: bool) -> io::Result<Option<WebHostConfig>> {
    if options.web_host.enabled && serving {
        options.web_host.build_web_host_config()
    } else {
        Ok(None)
    }
}

pub(super) fn coach_runner(site: Site<'_>) -> Option<Arc<coach::Runner>> {
    let Site { dir, options, skill_dir, .. } = site;
    // Registered services can retain the staging state path but lose --staging.
    // Both manual and automatic intake must use the primary daemon's lock.
    (options
        .coach_daemon_dir
        .as_deref()
        .is_some_and(|primary| coach::same_path(primary, dir))
        && !options.shared_state
        && options.environment == RuntimeEnvironment::Production)
        .then(|| Arc::new(coach::Runner::new(dir, skill_dir)))
}

/// Validated once at startup: a configured but invalid worktree service fails the run
/// instead of silently serving 503s; an unconfigured one stays off (503).
pub(super) fn worktree_service(
    options: &Options,
    serving: bool,
) -> io::Result<Option<Arc<WorktreeService>>> {
    if !serving {
        return Ok(None);
    }
    let service = options
        .worktrees
        .build_service()
        .map_err(|e| invalid(format!("{WORKTREES_CONFIG_KEY}: {e}")))?;
    Ok(service.map(|mut service| {
        service.bridge_db = crate::t3_integration::state_path();
        Arc::new(service)
    }))
}

/// The refill runtime and the shared controls that the bound server exposes.
pub(super) struct Controls {
    pub(super) refill: SlotRefillRuntime,
    pub(super) failover: Option<Arc<WorkloadBalancer>>,
    pub(super) background: Background,
    pub(super) restart: Arc<RestartControl>,
}

pub(super) fn bind_controls(
    site: Site<'_>,
    http: Option<&LoopbackServer>,
    pr_snapshot: Arc<dyn crate::live_routes::PrSnapshotBackend>,
    schedule_access: &ScheduleAccess,
) -> Controls {
    let Site { dir, options, fw_dir, .. } = site;
    let mut refill = SlotRefillRuntime::with_providers(
        http.and_then(|server| server.auto_policy_store()).cloned()
            .unwrap_or_else(|| crate::auto_policy::AutoPolicyStore::new(dir)),
        options.providers.clone(),
    );
    let failover = http.and_then(|server| server.lease_balancer());
    if let Some(b) = &failover {
        refill.failover = Some(b.clone());
        schedule_access.bind_failover(b.clone());
    }
    refill.queue.root = Some(fw_dir.to_path_buf());
    refill.pr_snapshot = Some(pr_snapshot);
    refill.telemetry = http.and_then(|server| server.resource_telemetry());
    let pressure = refill.telemetry.as_ref().map(|t| t.pressure.clone()).unwrap_or_default();
    if let Some(service) = schedule_access.service() {
        service.bind_pressure(&pressure);
    }
    let background = Background::new(pressure);
    let restart = http.and_then(|server| server.restart_control()).unwrap_or_default();
    restart.arm(shutdown::restart_plan(options));
    Controls { refill, failover, background, restart }
}
