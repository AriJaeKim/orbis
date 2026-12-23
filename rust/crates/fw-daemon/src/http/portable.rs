//! Portable callers await a terminal linked result. Never register a remote
//! worker as a child of the local runner or retry a delivery timeout.
use super::*;
use crate::{
    runner::CompletionEvent, toggles::FleetCapability, workload_balancer::WorkloadBalancer,
};

const RESULT_POLL_INTERVAL: Duration = Duration::from_secs(2);

#[allow(clippy::too_many_arguments)]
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
