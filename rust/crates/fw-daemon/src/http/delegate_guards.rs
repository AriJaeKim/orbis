use super::{Response, error};
use crate::{
    auto_policy::{AutoDelegateMode, AutoPolicy},
    auto_router::{AutoDelegatePeer, AutoDelegateResources, evaluate_placement_resources},
    live_routes::*,
    runner::SessionService,
    web_host_routes::PromptExecutor,
};
use chrono::{DateTime, Utc};
use std::sync::Arc;

pub(super) fn delegate_requirements(required: &[String], provider: &str) -> Result<Vec<String>, Response> {
    let mut requirements = required.to_vec();
    for cap in &mut requirements {
        if matches!(cap.as_str(), "provider:gemini" | "provider:antigravity") {
            *cap = "provider:agy".into();
        }
    }
    let capability = format!("provider:{provider}");
    if !requirements.contains(&capability) {
        requirements.push(capability);
    }
    if !crate::workload_balancer::valid_capabilities(&requirements) {
        return Err(error(400, "invalid_delegate_placement"));
    }
    Ok(requirements)
}

// Keep the role check and balancer on the same peer observation.
struct Eligible(Vec<FleetPeer>);
impl FleetPeersBackend for Eligible {
    fn list_peers(&self) -> Vec<FleetPeer> {
        self.0.clone()
    }
}

pub(super) fn open_count(services: &LiveServices, now: DateTime<Utc>) -> Option<u32> {
    services.pr_snapshot.as_ref().and_then(|p| {
        let prs = p
            .pr_snapshot(services.daemon_dir.as_deref(), now, false)
            .open_prs;
        let fetched = DateTime::parse_from_rfc3339(prs.fetched_at.as_deref()?).ok()?;
        let age = now.signed_duration_since(fetched).to_std().ok()?;
        if !prs.ok || age >= PR_CACHE_TTL || prs.count? != prs.items.len() {
            return None;
        }
        u32::try_from(prs.count?).ok()
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchGateDenial {
    EngineLimitReached,
    EngineCountUnavailable,
    EngineSettingsUnavailable,
    ProviderPacingDenied,
    HardCap,
    /// This computer is at its saved CPU or RAM guard.
    HostGuard(&'static str),
}

impl LaunchGateDenial {
    pub(crate) fn into_response(self) -> Response {
        match self {
            Self::EngineLimitReached => error(409, "engine_limit_reached"),
            Self::EngineCountUnavailable => error(503, "engine_count_unavailable"),
            Self::EngineSettingsUnavailable => error(503, "engine_settings_unavailable"),
            Self::ProviderPacingDenied => error(503, "provider_pacing_denied"),
            Self::HardCap => error(503, "hard_cap"),
            Self::HostGuard(reason) => error(503, reason),
        }
    }
}

/// Explicit workers need the same saved caps as automatic candidates.
/// Without an injected store, read the session's own persisted settings.
pub(super) fn placement_settings(
    store: Option<&crate::toggles::ToggleStore>,
    svc: &SessionService,
    requires_routing: bool,
) -> Result<crate::toggles::ToggleState, Response> {
    let session_store;
    let store = match store {
        Some(store) => store,
        None => {
            let threads = svc.thread_store();
            let threads = threads.lock().map_err(|_| error(503, "threads_unavailable"))?;
            session_store = crate::toggles::ToggleStore::new(threads.state_dir());
            &session_store
        }
    };
    store.load().map_err(|_| {
        if requires_routing {
            error(503, "auto_routing_unavailable")
        } else {
            error(503, "engine_settings_unavailable")
        }
    })
}

// Hold through the service's reservation so concurrent placements cannot take the last slot twice.
#[expect(
    clippy::too_many_arguments,
    reason = "dispatch evaluation and the receipt tests pass each gate input separately"
)]
pub(super) fn reserve(
    store: Option<&crate::toggles::ToggleStore>,
    svc: &SessionService,
    live: Option<&LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    status: &serde_json::Value,
    provider: &str,
    read_only: bool,
    now: DateTime<Utc>,
) -> Result<Option<std::sync::MutexGuard<'static, ()>>, Response> {
    // Dispatch evaluation applies the host guard itself, because it may choose a peer.
    reserve_checked(store, svc, live, telemetry, status, provider, read_only, false, now)
        .map_err(LaunchGateDenial::into_response)
}

/// Shared delegate launch admission gate (provider pacing holds/slow, engine concurrency
/// and open-PR limits, host guards, and the 85% worker hard cap). Used by both HTTP
/// placement and checkpoint relaunch. Set `local` when the worker must start on this
/// computer. Otherwise the balancer applies each host's guard.
#[expect(
    clippy::too_many_arguments,
    reason = "placement and the runner checkpoint pass each store and flag separately"
)]
pub(crate) fn admit_delegate_launch(
    store: Option<&crate::toggles::ToggleStore>,
    svc: &SessionService,
    live: Option<&LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    status: &serde_json::Value,
    providers: &serde_json::Value,
    provider: &str,
    runner_provider: &str,
    read_only: bool,
    local: bool,
    now: DateTime<Utc>,
) -> Result<Option<std::sync::MutexGuard<'static, ()>>, LaunchGateDenial> {
    let guard = reserve_checked(store, svc, live, telemetry, status, provider, read_only, local, now)?;
    if crate::dispatch_eval::worker_capped(status, providers, runner_provider, now) {
        return Err(LaunchGateDenial::HardCap);
    }
    Ok(guard)
}

/// RAM and CPU percent in use on this computer.
fn host_load(
    live: Option<&LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
) -> (Option<f64>, Option<f64>) {
    let hw = live
        .and_then(|l| l.hardware_prober.as_ref())
        .map(|p| p.probe_hardware());
    let (tele_ram, tele_cpu) = telemetry.map_or((None, None), |t| t.host_load());
    (
        hw.as_ref().and_then(|h| h.ram.used_pct).or(tele_ram),
        tele_cpu.or_else(|| hw.as_ref().and_then(|h| h.cpu.used_pct.or(h.cpu_pct))),
    )
}

/// The saved host guard that stops new work on this computer, if one does.
pub(super) fn host_guard(
    toggles: &crate::toggles::ToggleState,
    live: Option<&LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
) -> Option<&'static str> {
    use fw_core::{elastic_pools::LOCAL_HOST, host_guards::{HostLimits, limits_for}};
    let guards = toggles.engine_settings.as_ref()?.slot_refill.guards();
    let limits = limits_for(guards, &[LOCAL_HOST, crate::host::name()]);
    if limits == HostLimits::default() {
        return None;
    }
    let (ram_pct, cpu_pct) = host_load(live, telemetry);
    limits.held_by(ram_pct, cpu_pct)
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards the separate gate inputs of its callers unchanged"
)]
fn reserve_checked(
    store: Option<&crate::toggles::ToggleStore>,
    svc: &SessionService,
    live: Option<&LiveServices>,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    status: &serde_json::Value,
    provider: &str,
    read_only: bool,
    local: bool,
    now: DateTime<Utc>,
) -> Result<Option<std::sync::MutexGuard<'static, ()>>, LaunchGateDenial> {
    use crate::engine_limits_gate::{Denial, admit_agent};
    use fw_core::{policy_eval::CallerRole, slot_refill::ProviderGateDecision};
    static PLACEMENT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Some(store) = store else { return Ok(None) };
    let mut state = store
        .load()
        .map_err(|_| LaunchGateDenial::EngineSettingsUnavailable)?;
    if local && let Some(reason) = host_guard(&state, live, telemetry) {
        return Err(LaunchGateDenial::HostGuard(reason));
    }
    let mut modes = serde_json::json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(
        &mut modes,
        &serde_json::Value::Null,
        Some(&state),
    );
    let mut pacing = ProviderGateDecision::Allow;
    for &key in std::iter::once(&provider).chain(crate::web_host_routes::provider_name_aliases(provider)) {
        match modes["provider_pacing_modes"][key].as_str().map(pacing_mode_gate) {
            Some(ProviderGateDecision::Hold) => {
                pacing = ProviderGateDecision::Hold;
                break;
            }
            Some(ProviderGateDecision::StepDown) => pacing = ProviderGateDecision::StepDown,
            _ => {}
        }
    }
    if pacing == ProviderGateDecision::StepDown
        && crate::web_host_routes::never_hold(&modes, Some(&state), provider)
    {
        pacing = ProviderGateDecision::Allow;
    }
    // Only alter the request-local snapshot. Worker pacing and slot limits still apply.
    if read_only && let Some(settings) = state.engine_settings.as_mut() {
        settings.limits.max_open_prs = None;
    }
    let limits = state.engine_settings.as_ref().map(|s| &s.limits);
    let prs = limits
        .and_then(|l| l.max_open_prs)
        .and_then(|_| open_count(live?, now))
        .map(|n| n as usize);
    let (ram_pct, cpu_pct) = host_load(live, telemetry);
    let policy =
        crate::slot_refill_publisher::live::effective_policy_for_state(store.state_dir(), &state);
    let constrained = crate::slot_refill_concurrency::host_constrained(&policy, ram_pct, cpu_pct);
    let slow = crate::slot_refill_concurrency::stream_concurrency(
        status, &modes, &serde_json::Value::Null, Some(&state), provider, constrained, now,
    ) == fw_core::pacing_concurrency::StreamConcurrency::Serial;
    let guard = limits
        .and_then(|l| l.max_concurrent_agents)
        .is_some() || slow;
    let guard = guard.then(|| PLACEMENT.lock().unwrap_or_else(|p| p.into_inner()));
    let active = guard.as_ref().and_then(|_| {
        let local = match &svc.loopback_executor {
            Some(exec) => exec.provider_slot_snapshot()?.local_in_flight,
            None => 0,
        };
        let t3 = crate::execution_journal::worker::active_count(store.state_dir()).ok()?;
        svc.active_delegate_count()?.checked_add(local)?.checked_add(t3)
    });
    admit_agent(&state, active, prs, CallerRole::Worker, pacing).map_err(
        |reason| match reason {
            Denial::LimitReached { .. } => LaunchGateDenial::EngineLimitReached,
            Denial::CountUnavailable { .. } => LaunchGateDenial::EngineCountUnavailable,
            Denial::ProviderPacing { .. } => LaunchGateDenial::ProviderPacingDenied,
        },
    )?;
    if slow {
        match active {
            Some(0) => {}
            Some(_) => return Err(LaunchGateDenial::EngineLimitReached),
            None => return Err(LaunchGateDenial::EngineCountUnavailable),
        }
    }
    Ok(guard)
}

pub(super) fn admit_placement(
    policy: &AutoPolicy,
    classification: &crate::auto_policy::ClassifyPromptResponse,
    svc: &SessionService,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
    read_only: bool,
    peers_can_run: bool,
) -> Result<(LiveServices, f64), Response> {
    let mut services = live.cloned().unwrap_or_default();
    let hw = services
        .hardware_prober
        .as_ref()
        .map(|p| p.probe_hardware())
        .unwrap_or_default();
    let open_prs_in_repo = open_count(&services, now);
    let resources = AutoDelegateResources {
        ram_pct: hw.ram.used_pct,
        disk_free_gb: hw.disk_c.free_gb,
        open_prs_in_repo,
    };
    let mut peers = match (&services.fleet_peers, policy.auto_delegate_mode) {
        (Some(source), AutoDelegateMode::FullFleet) => source.list_peers(),
        _ => Vec::new(),
    };
    let observed: Vec<_> = peers.iter().map(AutoDelegatePeer::from).collect();
    let peers_only = peers_can_run && policy.auto_delegate_mode == AutoDelegateMode::FullFleet
        && resources.ram_pct.is_some_and(|ram| ram >= policy.resource_guards.max_ram_pct);
    let decision = evaluate_placement_resources(
        policy,
        &resources,
        classification,
        &observed,
        read_only,
        peers_only,
    );
    if !decision.allow_delegate {
        return Err(error(503, &decision.reason));
    }
    // A daemon without a loopback executor cannot launch local inference.
    if !peers_only && let Some(exec) = &svc.loopback_executor {
        let slots = exec
            .provider_slot_snapshot()
            .ok_or_else(|| error(503, "local_requests_unavailable"))?;
        if slots.local_in_flight >= policy.resource_guards.max_concurrent_local_requests as usize {
            return Err(error(503, "local_request_limit_reached"));
        }
    }
    peers.retain(|p| {
        p.online
            && !p.is_self
            && decision
                .eligible_peers
                .contains(&AutoDelegatePeer::from(p).peer_id)
    });
    services.fleet_peers = Some(Arc::new(Eligible(peers)));
    Ok((services, resources.ram_pct.ok_or_else(|| error(503, "ram_telemetry_unavailable"))?))
}

#[cfg(test)]
pub(crate) fn healthy() -> LiveServices {
    sample(Some(20.), Some(200.), Some(0))
}
#[cfg(test)]
pub(super) fn sample(ram: Option<f64>, disk: Option<f64>, count: Option<usize>) -> LiveServices {
    struct Sample(Option<f64>, Option<f64>, Option<usize>);
    impl HardwareProbeBackend for Sample {
        fn probe_hardware(&self) -> HardwareReport {
            let mut report = HardwareReport::default();
            report.ram.used_pct = self.0;
            report.disk_c.free_gb = self.1;
            report
        }
    }
    impl PrSnapshotBackend for Sample {
        fn pr_snapshot(
            &self,
            _: Option<&std::path::Path>,
            now: DateTime<Utc>,
            _: bool,
        ) -> PrSnapshots {
            let mut snap = PrSnapshots::unavailable();
            snap.open_prs.ok = self.2.is_some();
            snap.open_prs.fetched_at = Some(now.to_rfc3339());
            snap.open_prs.count = self.2;
            for number in 1..=self.2.unwrap_or_default() {
                snap.open_prs.items.push(
                    serde_json::from_value(serde_json::json!({
                        "number": number, "title": "test"
                    }))
                    .unwrap(),
                );
            }
            snap
        }
    }
    let backend = Arc::new(Sample(ram, disk, count));
    LiveServices::new()
        .with_hardware_prober(backend.clone())
        .with_pr_snapshot(backend)
}

#[test]
fn admission_denied_during_merged_fetch_after_open_pr_failure() {
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    struct Runner {
        first_fetch: AtomicBool,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl PrCommandRunner for Runner {
        fn fetch_open_prs_json(&self) -> Option<Vec<u8>> {
            self.first_fetch
                .swap(false, Ordering::SeqCst)
                .then(|| b"[]".to_vec())
        }

        fn fetch_merged_prs_json(&self) -> Option<Vec<u8>> {
            self.entered.send(()).ok()?;
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .ok()?;
            Some(b"[]".to_vec())
        }
    }

    let (entered, waiting) = mpsc::channel();
    let (release, resume) = mpsc::sync_channel(0);
    let runner = Runner {
        first_fetch: AtomicBool::new(true),
        entered,
        release: Mutex::new(resume),
    };
    let backend = Arc::new(LocalPrSnapshotBackend::with_runner_and_ttl(
        Some(Arc::new(runner)),
        PR_CACHE_TTL,
    ));
    let live = healthy().with_pr_snapshot(backend.clone());
    let root = crate::storage::tests::temp_root("failed-pr-refresh");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    let svc = SessionService::new(store, Arc::new(crate::runner::StubAgentRunner::new()));
    let check = || {
        admit_placement(
            &AutoPolicy::default(),
            &AutoPolicy::default().classify_prompt("Adjust the palette", &[]),
            &svc,
            Some(&live),
            Utc::now(),
            false,
            false,
        )
    };

    backend.pr_snapshot(None, Utc::now(), true);
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while backend.pr_snapshot(None, Utc::now(), false).open_prs.count != Some(0) {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(check().is_ok());

    backend.pr_snapshot(None, Utc::now(), true);
    waiting.recv_timeout(Duration::from_secs(2)).unwrap();
    let result = check();
    release.send(()).unwrap();
    let denial = result
        .err()
        .expect("failed open PR refresh must block admission");
    assert_eq!(denial.status, 503);
    let body: serde_json::Value = serde_json::from_slice(&denial.body).unwrap();
    assert_eq!(body["error"]["code"], "open_prs_unavailable");
    let _ = std::fs::remove_dir_all(root);
}

/// Modes can arrive with stray case or spaces, so every arm matches one normalized form.
fn pacing_mode_gate(mode: &str) -> fw_core::slot_refill::ProviderGateDecision {
    use fw_core::slot_refill::ProviderGateDecision::{Allow, Hold, StepDown};
    if mode.trim().eq_ignore_ascii_case("hold") {
        Hold
    } else if crate::slot_refill_publisher::live::is_step_down_mode(mode) {
        StepDown
    } else {
        Allow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pacing_modes_ignore_case_and_surrounding_spaces() {
        use fw_core::slot_refill::ProviderGateDecision::{Allow, Hold, StepDown};
        for (gate, modes) in [
            (Hold, ["hold", "HOLD", " Hold "]),
            (StepDown, ["slow", "SLOW", " Slow "]),
            (StepDown, ["step_down", "STEP_DOWN", " Step_Down\t"]),
            (Allow, ["normal", "", "holding"]),
        ] {
            for mode in modes {
                assert_eq!(pacing_mode_gate(mode), gate, "{mode:?}");
            }
        }
    }

    #[test]
    fn step_down_gate_agrees_with_slot_refill() {
        use crate::slot_refill_publisher::live::is_step_down_mode;
        use fw_core::slot_refill::ProviderGateDecision::StepDown;
        for (mode, slow) in [
            ("slow", true), ("SLOW\n", true), ("Step_Down", true), (" STEP_DOWN ", true),
            ("hold", false), ("step down", false), ("slower", false), ("burn", false), ("", false),
        ] {
            assert_eq!(is_step_down_mode(mode), slow, "{mode:?}");
            assert_eq!(pacing_mode_gate(mode) == StepDown, slow, "{mode:?}");
        }
    }

    #[test]
    fn never_hold_auto_steps_down_to_serial_under_near_limit_ram_in_reserve() {
        use crate::dispatch_eval::{ProviderKind, TaskKind};
        use crate::execution_journal::{
            Admission, Ticket,
            worker::{self, Assignment},
        };
        use fw_contract::settings::ProviderPacingMode;

        let root = crate::storage::tests::temp_root("reserve-auto-ram");
        let toggles = crate::toggles::ToggleStore::new(&root);
        let now = Utc::now();
        let patch = serde_json::from_value(serde_json::json!({
            "provider_pacing": {"codex": {"mode": ProviderPacingMode::NeverHoldAuto.as_str()}},
            "engine_settings": {
                "disk_free_gb": 50, "tailscale_enabled": false, "tailscale_hosts": "",
                "phone_https_bridge": false, "parallel_streams": null,
                "slot_refill": {"enabled": false, "min_active_streams": 1, "max_ram_pct": 90},
                "limits": {"max_concurrent_agents": 4, "max_open_prs": null, "max_backlog_items": null}
            }
        }))
        .unwrap();
        toggles.apply_patch(&patch, now.timestamp_millis()).unwrap();

        // Seed one active worker in the execution journal so serial mode rejects a second stream.
        let Admission::New(ticket) = Ticket::begin_submitted(
            &root,
            worker::SCOPE,
            "active-worker-1",
            &"test-request",
            "run-1",
            None,
        )
        .unwrap() else {
            panic!("expected new ticket");
        };
        assert!(
            ticket
                .assign(Assignment {
                    provider: ProviderKind::Codex,
                    model: "gpt-6.3-astra".into(),
                    task_kind: TaskKind::Implementation,
                    worktree: false,
                    probe: false,
                    worker_id: None,
                    outcome: None,
                    projected: false,
                })
                .unwrap()
        );

        let store = crate::threads::ThreadStore::open(&root).unwrap();
        let svc = SessionService::new(store, Arc::new(crate::runner::StubAgentRunner::new()));
        let reset = (now + chrono::Duration::days(1)).to_rfc3339();
        let status = serde_json::json!({
            "meters": {
                "codex": {
                    "as_of": now.to_rfc3339(), "ok": true, "stale": false,
                    "five_hour": {"pct": 15.0, "window_min": 300},
                    "weekly": {"pct": 20.0, "window_min": 10_080, "resets_at": reset}
                }
            }
        });

        // Under pace + healthy RAM: allows parallel (second stream admitted).
        let healthy_live = sample(Some(40.0), Some(100.0), Some(0));
        assert!(
            reserve(Some(&toggles), &svc, Some(&healthy_live), None, &status, "codex", false, now)
                .is_ok()
        );

        // Under pace + near-limit RAM (86% vs 90% gate -> inside 10% step-down band): steps down to serial.
        let pressured_live = sample(Some(86.0), Some(100.0), Some(0));
        let denial = reserve(
            Some(&toggles), &svc, Some(&pressured_live), None, &status, "codex", false, now,
        )
        .expect_err("near-limit RAM must step down never_hold_auto to serial");
        assert_eq!(denial.status, 409);
        let body: serde_json::Value = serde_json::from_slice(&denial.body).unwrap();
        assert_eq!(body["error"]["code"], "engine_limit_reached");

        // Under pace + healthy RAM + near-limit CPU telemetry (76% vs 85% default gate): steps down to serial.
        let high_cpu =
            crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(40.0, 76.0);
        let cpu_denial = reserve(
            Some(&toggles),
            &svc,
            Some(&healthy_live),
            Some(&high_cpu),
            &status,
            "codex",
            false,
            now,
        )
        .expect_err("near-limit CPU telemetry must step down never_hold_auto to serial");
        assert_eq!(cpu_denial.status, 409);
        let _ = std::fs::remove_dir_all(root);
    }
}
