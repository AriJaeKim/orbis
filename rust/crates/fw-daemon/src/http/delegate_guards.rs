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

// Hold through the service's reservation so concurrent placements cannot take the last slot twice.
pub(super) fn reserve(
    store: Option<&crate::toggles::ToggleStore>,
    svc: &SessionService,
    live: Option<&LiveServices>,
    status: &serde_json::Value,
    provider: &str,
    read_only: bool,
    now: DateTime<Utc>,
) -> Result<Option<std::sync::MutexGuard<'static, ()>>, Response> {
    use crate::engine_limits_gate::{Denial, admit_agent};
    use fw_core::{policy_eval::CallerRole, slot_refill::ProviderGateDecision};
    static PLACEMENT: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let Some(store) = store else { return Ok(None) };
    let mut state = store
        .load()
        .map_err(|_| error(503, "engine_settings_unavailable"))?;
    let mut modes = serde_json::json!({"provider_pacing_modes":status["provider_pacing_modes"]});
    crate::runtime::overlay_persisted_pacing_modes(
        &mut modes,
        &serde_json::Value::Null,
        Some(&state),
    );
    let mut pacing = ProviderGateDecision::Allow;
    for &key in std::iter::once(&provider).chain(crate::web_host_routes::provider_name_aliases(provider)) {
        match modes["provider_pacing_modes"][key].as_str() {
            Some(mode) if mode.trim().eq_ignore_ascii_case("hold") => {
                pacing = ProviderGateDecision::Hold;
                break;
            }
            Some("slow" | "step_down") => pacing = ProviderGateDecision::StepDown,
            _ => {}
        }
    }
    if pacing == ProviderGateDecision::StepDown
        && crate::web_host_routes::never_hold(&modes, None, provider)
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
    // No RAM or CPU sample exists here, so pace alone decides an auto provider.
    let slow = crate::slot_refill_concurrency::stream_concurrency(
        status, &modes, &serde_json::Value::Null, Some(&state), provider, false, now,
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
            Denial::LimitReached { .. } => error(409, "engine_limit_reached"),
            Denial::CountUnavailable { .. } => error(503, "engine_count_unavailable"),
            Denial::ProviderPacing { .. } => error(503, "provider_pacing_denied"),
        },
    )?;
    if slow {
        match active {
            Some(0) => {}
            Some(_) => return Err(error(409, "engine_limit_reached")),
            None => return Err(error(503, "engine_count_unavailable")),
        }
    }
    Ok(guard)
}

pub(super) fn admit(
    policy: &AutoPolicy,
    classification: &crate::auto_policy::ClassifyPromptResponse,
    svc: &SessionService,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
    read_only: bool,
) -> Result<(LiveServices, f64), Response> {
    admit_placement(policy, classification, svc, live, now, read_only, false)
}

pub(super) fn admit_placement(
    policy: &AutoPolicy,
    classification: &crate::auto_policy::ClassifyPromptResponse,
    svc: &SessionService,
    live: Option<&LiveServices>,
    now: DateTime<Utc>,
    read_only: bool,
    portable: bool,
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
    let peers_only = portable && read_only && policy.auto_delegate_mode == AutoDelegateMode::FullFleet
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
pub(super) fn healthy() -> LiveServices {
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
        admit(
            &AutoPolicy::default(),
            &AutoPolicy::default().classify_prompt("Adjust the palette", &[]),
            &svc,
            Some(&live),
            Utc::now(),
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
