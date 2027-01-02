//! Portable callers await a terminal linked result. Never register a remote
//! worker as a child of the local runner or retry a delivery timeout.
use super::*;
use crate::slot_refill_publisher::live::peer::{Gate, Phase};
use crate::{
    runner::CompletionEvent, toggles::FleetCapability, workload_balancer::WorkloadBalancer,
};

const RESULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn place(
    body: &Value,
    svc: &SessionService,
    snap: &Snapshot,
    toggles: Option<&ToggleStore>,
    policy: Option<&AutoPolicyStore>,
    balance: BalanceContext,
    now: DateTime<Utc>,
) -> Result<(Response, Option<CompletionEvent>), Response> {
    let portable = balance.portable;
    let balancer = balance.balancer;
    let fallback = BalanceContext {
        balancer,
        live: balance.live,
        telemetry: balance.telemetry,
        authenticated: balance.authenticated,
        recorded: balance.recorded,
        prompt_fingerprint: balance.prompt_fingerprint,
        scheduled_selection: balance.scheduled_selection,
        schedule_effort: balance.schedule_effort,
        scheduled_request_bytes: balance.scheduled_request_bytes,
        inherited_auto: balance.inherited_auto,
        ..Default::default()
    };
    let remote = place_delegate(
        body.to_string().as_bytes(),
        svc,
        snap,
        toggles,
        policy,
        balance,
        now,
    )?;
    let (endpoint, id, input, pending) = match remote {
        DelegatePlacement::Local(response) => return Ok((response, None)),
        DelegatePlacement::Remote {
            endpoint,
            id,
            input,
            pending,
        } => (endpoint, id, input, pending),
    };
    let (Some(balancer), Some(store), Some(capability)) = (balancer, toggles, portable) else {
        return Err(error(503, "balance_unavailable"));
    };
    let parent = input.parent_thread_id.clone();
    let response = peer_dispatch::Job {
        endpoint,
        id: id.clone(),
        input: *input,
        pending: *pending,
    }
    .dispatch(
        balancer,
        store,
        capability == FleetCapability::Schedules,
        &mut || Ok(()),
        |input, route| peer_dispatch::local(input, svc, snap, store, policy, fallback, route),
    );
    if !(200..300).contains(&response.status) {
        return Err(response);
    }
    let receipt: Value =
        serde_json::from_slice(&response.body).map_err(|_| error(502, "invalid_peer_result"))?;
    let Some(name) = receipt["target_node"].as_str() else {
        return Err(error(502, "invalid_peer_result"));
    };
    if name == "local" {
        return Ok((response, None));
    }
    let event = wait_for_result(balancer, name, &id, &parent)?;
    Ok((response, Some(event)))
}

fn wait_for_result(
    balancer: &WorkloadBalancer,
    name: &str,
    id: &str,
    parent: &str,
) -> Result<CompletionEvent, Response> {
    let end = Instant::now() + crate::web_host_routes::SCHEDULED_CLI_PROMPT_TIMEOUT;
    loop {
        let row = balancer.remote_status(name, id)?;
        let invalid = || error(502, "invalid_peer_result");
        if !balancer.matches_parent(name, id, parent, row["parent_thread_id"].as_str()) {
            return Err(invalid());
        }
        let state: crate::threads::DelegateState =
            serde_json::from_value(row["state"].clone()).map_err(|_| invalid())?;
        if state.is_terminal() {
            return Ok(CompletionEvent {
                run_id: id.to_owned(),
                parent_thread_id: parent.to_owned(),
                provider: row["provider"].as_str().ok_or_else(invalid)?.into(),
                model: row["model"].as_str().ok_or_else(invalid)?.into(),
                state,
                summary: row["summary"].as_str().map(str::to_owned),
                emitted_at: Utc::now().to_rfc3339(),
                survivors: None,
            });
        }
        if Instant::now() >= end {
            return Err(error(504, "peer_result_timeout"));
        }
        std::thread::sleep(RESULT_POLL_INTERVAL);
    }
}

/// Automatic remote starts use the same policy, journal and checked export as
/// interactive placement. Never start locally if the selected link disappears.
#[expect(
    clippy::too_many_arguments,
    reason = "the slot refill peer passes each store and the reservation gate separately"
)]
pub(crate) fn start_refill(
    body: &Value,
    svc: &SessionService,
    snap: &Snapshot,
    policy: &AutoPolicyStore,
    balancer: &WorkloadBalancer,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    prs: Option<std::sync::Arc<dyn crate::live_routes::PrSnapshotBackend>>,
    target: &str,
    reserve: Gate<'_>,
) -> Result<(), Response> {
    // Reject a non-exportable task even if a temporary placement hold (such as
    // missing PR telemetry) would otherwise hide the refusal. The final packet
    // still goes through the full export filter before delivery.
    if body["prompt"].as_str().is_some_and(|p| !peer_export::portable(p)) {
        return Err(error(409, "peer_export_denied"));
    }
    let store = ToggleStore::new(policy.state_dir());
    let mut live = crate::live_routes::LiveServices::default()
        .with_daemon_dir(policy.state_dir())
        .with_hardware_prober(std::sync::Arc::new(crate::live_routes::LocalHardwareProber));
    live.pr_snapshot = prs;
    let mut job = refill_job(body, svc, snap, policy, balancer, telemetry, target, &live)?;
    job.pending.refill = true;
    crate::backlog::begin_refill_launch(policy.state_dir(), &job.id)
        .map_err(|_| error(503, "claim_lost"))?;
    dispatch_refill(reserve, |check| {
        job.dispatch(balancer, &store, false, check, |_, _| Err(error(503, "peer_unavailable")))
    })
}

/// The native listener gives us only 500 ms for headers after the TLS handshake.
/// Finish the vote first. Keep only the authority and ESTOP checks at the write.
pub(crate) fn dispatch_refill(
    gate: Gate<'_>,
    send: impl FnOnce(&mut dyn FnMut() -> Result<(), Response>) -> Response,
) -> Result<(), Response> {
    gate(Phase::Reserve).map_err(map_service_error)?;
    let response = send(&mut || gate(Phase::BeforeWrite).map_err(map_service_error));
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(response)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "forwards the separate refill inputs of its caller unchanged"
)]
fn refill_job(
    body: &Value,
    svc: &SessionService,
    snap: &Snapshot,
    policy: &AutoPolicyStore,
    balancer: &WorkloadBalancer,
    telemetry: Option<&crate::resource_telemetry::ResourceTelemetry>,
    target: &str,
    live: &crate::live_routes::LiveServices,
) -> Result<peer_dispatch::Job, Response> {
    let store = ToggleStore::new(policy.state_dir());
    let balance = BalanceContext {
        live: Some(live),
        portable: Some(FleetCapability::Services),
        inherited_auto: true,
        authenticated: true,
        refill_peer: Some(target),
        balancer: Some(balancer),
        telemetry,
        ..Default::default()
    };
    let DelegatePlacement::Remote {
        endpoint,
        id,
        input,
        pending,
    } = place_delegate(
        body.to_string().as_bytes(),
        svc,
        snap,
        Some(&store),
        Some(policy),
        balance,
        Utc::now(),
    )?
    else {
        return Err(error(503, "peer_unavailable"));
    };
    if endpoint.name != target || endpoint.session.is_none() || pending.local.is_some() {
        return Err(error(503, "peer_unavailable"));
    }
    Ok(peer_dispatch::Job {
        endpoint,
        id,
        input: *input,
        pending: *pending,
    })
}

#[test]
fn slot_refill_portable_review_pins_one_link_and_never_falls_back_locally() {
    use crate::auto_policy::{AutoDelegateMode, AutoPolicy, PeerRole};
    let dir = crate::storage::tests::temp_root("portable-review");
    let runner = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
    let svc = SessionService::new(
        crate::threads::ThreadStore::open(&dir).unwrap(),
        runner.clone(),
    );
    let policy = AutoPolicyStore::new(&dir);
    let b = WorkloadBalancer::new(dir);
    b.simulated_link();
    let target = "linked.example.org";
    let mut fleet = AutoPolicy {
        auto_delegate_mode: AutoDelegateMode::FullFleet,
        ..Default::default()
    };
    fleet.peer_roles.insert(target.into(), PeerRole::FullWorker);
    policy
        .replace(serde_json::from_value(json!(fleet)).unwrap(), 1)
        .unwrap();
    let live = delegate_guards::healthy();
    let telemetry =
        crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(32., 17.);
    let now = Utc::now();
    let status = json!({"snapshot_at":now,"meters":{"codex":{"ok":true,"stale":false,
        "as_of":now,"five_hour":{"pct":20.0},"weekly":{"pct":25.0}}}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &json!({}),
    };
    for (id, node) in [
        ("refill-first", target),
        ("refill-second", "unavailable.example.org"),
    ] {
        let body = json!({"id":id,"parent_thread_id":"main-console","target_node":"auto",
            "prompt":"Review the following summary","permission_mode":"read_only",
            "provider":"codex","model":"gpt-6.3-astra","task_kind":"review"});
        let job = refill_job(
            &body,
            &svc,
            &snap,
            &policy,
            &b,
            Some(&telemetry),
            node,
            &live,
        );
        if node == target {
            let job =
                job.unwrap_or_else(|r| panic!("placement: {}", String::from_utf8_lossy(&r.body)));
            assert_eq!(job.endpoint.name, node);
            assert!(peers::portable_request(&job.input));
            assert!(job.pending.local.is_none());
        } else {
            assert!(job.is_err());
        }
        assert!(runner.recorded_runs().is_empty());
    }
}
