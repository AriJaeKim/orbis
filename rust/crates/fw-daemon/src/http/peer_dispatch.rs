//! One journal reservation covers every candidate. Only a definite non-launch
//! can advance the request. Replays never enter the POST loop.
use super::*;
use crate::{
    tailnet_dispatch::{self, Attempt},
    workload_balancer::{PeerEndpoint, WorkloadBalancer},
};
use fw_contract::work::DelegateRouting;

const MAX_PEER_ATTEMPTS: usize = 3;

pub(super) struct Job {
    pub endpoint: PeerEndpoint,
    pub id: String,
    pub input: CreateDelegateBody,
    pub pending: PendingPeer,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn local(
    mut input: CreateDelegateBody,
    svc: &SessionService,
    snap: &Snapshot,
    store: &ToggleStore,
    policy: Option<&AutoPolicyStore>,
    balance: BalanceContext,
    route: &mut Option<DelegateRouting>,
) -> Result<Response, Response> {
    input.target_node = Some("local".into());
    match place_admitted_delegate(
        input,
        svc,
        snap,
        Some(store),
        policy,
        balance,
        Utc::now(),
        route,
    )? {
        DelegatePlacement::Local(response) => Ok(response),
        DelegatePlacement::Remote { .. } => Err(error(503, "local_fallback_unavailable")),
    }
}

impl Job {
    /// `commit` is the caller's last step before a request is written to a connected peer.
    /// Its error is final and proves that nothing was sent.
    pub(super) fn dispatch(
        self,
        balancer: &WorkloadBalancer,
        store: &ToggleStore,
        schedule: bool,
        commit: &mut dyn FnMut() -> Result<(), Response>,
        local: impl FnOnce(
            CreateDelegateBody,
            &mut Option<DelegateRouting>,
        ) -> Result<Response, Response>,
    ) -> Response {
        let parent = self.input.parent_thread_id.clone();
        let id = self.id.clone();
        let lookup = |endpoint: &PeerEndpoint| {
            tailnet_dispatch::lookup(balancer, store, endpoint, &id, &parent)
        };
        if self.pending.lookup.is_some() {
            let response = lookup(&self.endpoint);
            let mut pending = self.pending;
            if response.status != 502
                && let Some(ticket) = pending.lookup.take()
            {
                let _ = ticket.resolve_peer(response.status);
            }
            return crate::workload_balancer::routed_response(response, self.input.routing);
        }
        self.run(balancer, commit, local, |endpoint, input, reserve| {
            if schedule
                && !crate::toggles::FleetSharingConfig::from_store(Some(store)).effective(
                    &[&endpoint.name],
                    crate::toggles::FleetCapability::Schedules,
                )
            {
                return Attempt::Final(error(403, "schedule_sharing_disabled"));
            }
            tailnet_dispatch::dispatch(
                store,
                endpoint,
                &id,
                || lookup(endpoint),
                input,
                schedule,
                reserve,
            )
        })
    }

    fn run(
        self,
        balancer: &WorkloadBalancer,
        commit: &mut dyn FnMut() -> Result<(), Response>,
        local: impl FnOnce(
            CreateDelegateBody,
            &mut Option<DelegateRouting>,
        ) -> Result<Response, Response>,
        mut send: impl FnMut(
            &PeerEndpoint,
            &peer_export::Export,
            &mut dyn FnMut() -> Result<(), Response>,
        ) -> Attempt,
    ) -> Response {
        let Self {
            endpoint,
            id,
            input,
            mut pending,
        } = self;
        let mut routing = input.routing.clone();
        let input = match peer_export::Export::checked(input) {
            Ok(input) => input,
            Err(response) => return response,
        };
        let peers = std::iter::once(endpoint).chain(std::mem::take(&mut pending.alternatives));
        let mut peers = peers.take(MAX_PEER_ATTEMPTS).peekable();
        let journal_error = || error(503, "execution_journal_unavailable");
        while let Some(endpoint) = peers.next() {
            let node = &endpoint.name;
            if let Some(route) = routing.as_mut() {
                route.target_node.clone_from(node);
            }
            let mut ticket = None;
            let attempt = send(&endpoint, &input, &mut || {
                let claim = pending.claim.as_ref().ok_or_else(journal_error)?;
                claim
                    .bind_peer(node, endpoint.config.port, routing.clone())
                    .map_err(|_| journal_error())?;
                balancer.check_remote_claim(&id, Some(node), Utc::now())?;
                if let Err(refused) = commit() {
                    claim
                        .unbind_rejected(node, endpoint.config.port)
                        .map_err(|_| journal_error())?;
                    balancer.release_rejected(&id, node)?;
                    return Err(refused);
                }
                ticket = pending.start();
                balancer.record_dispatch(node);
                Ok(())
            });
            let more = peers.peek().is_some() || pending.local.is_some();
            let response = match attempt {
                Attempt::BeforeWrite(_) if more => continue,
                Attempt::RejectedUnavailable(_) if more => {
                    let Some(claim) = ticket.take() else {
                        return journal_error();
                    };
                    if claim.unbind_rejected(node, endpoint.config.port).is_err() {
                        return journal_error();
                    }
                    if let Err(response) = balancer.release_rejected(&id, node) {
                        return response;
                    }
                    pending.claim = Some(claim);
                    continue;
                }
                Attempt::BeforeWrite(r) | Attempt::RejectedUnavailable(r) | Attempt::Final(r) => r,
            };
            if response.status == 401 {
                balancer.reject_session(&endpoint);
            }
            if let Some(ticket) = ticket {
                let result = if response.status == 502 {
                    ticket.unknown()
                } else {
                    ticket.resolve_peer(response.status)
                };
                if result.is_err() {
                    eprintln!("peer receipt persistence failed");
                }
            }
            return crate::workload_balancer::routed_response(response, routing);
        }
        let (Some(input), Some(ticket)) = (pending.local.take(), pending.start()) else {
            return journal_error();
        };
        let mut route = None;
        match local(*input, &mut route) {
            Ok(response) => {
                if ticket.confirm_routed(response.status, route).is_err() {
                    return journal_error();
                }
                response
            }
            Err(response) => {
                let _ = ticket.unknown();
                response
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_journal::{Admission, Ticket};

    #[test]
    fn spillover_only_before_execution_and_reconcile_on_original_peer() {
        for scenario in ["refused", "saturated", "draining", "ambiguous", "proxy_503", "unlisted_503", "local"] {
            let root = crate::storage::tests::temp_root(scenario);
            let balancer = WorkloadBalancer::new(root.clone());
            let reserve = || {
                Ticket::begin_submitted(&root, "delegate/parent", "request", &"body", "child", None)
                    .unwrap()
            };
            let Admission::New(ticket) = reserve() else {
                panic!()
            };
            let mut pending = PendingPeer::new(Some(ticket), None);
            let peer = |name: &str| PeerEndpoint {
                name: name.to_owned(),
                session: None,
                ip: "127.0.0.1".into(),
                config: crate::workload_balancer::PeerConfig { port: 8444 },
            };
            let input: CreateDelegateBody = serde_json::from_value(json!({
                "parent_thread_id":"parent", "provider":"codex", "id":"child", "prompt":"Review this"
            })).unwrap();
            if scenario == "local" {
                pending.local = Some(Box::new(input.clone()));
            } else {
                pending.alternatives.push(peer("b.tailnet.example"));
            }
            let job = Job {
                endpoint: peer("a.tailnet.example"),
                id: "child".into(),
                input,
                pending,
            };
            let mut attempts = Vec::new();
            let mut lookups = Vec::new();
            let response = job.run(
                &balancer,
                &mut || Ok(()),
                |_, _| {
                    assert_eq!(scenario, "local");
                    Ok(json_response(201, &json!({"target_node":"local"})))
                },
                |endpoint, _, bind| {
                    attempts.push(endpoint.name.clone());
                    if attempts.len() == 1 && matches!(scenario, "refused" | "local") {
                        return Attempt::BeforeWrite(error(503, "peer_dispatch_unavailable"));
                    }
                    bind().unwrap();
                    let reply = if attempts.len() == 2 {
                        (
                            201,
                            json!({"schema_version": SCHEMA_VERSION,"delegate":{"id":"child"}}),
                        )
                    } else if scenario == "unlisted_503" {
                        (503, json!({"error":{"code":"service_unavailable"}}))
                    } else if scenario == "saturated" {
                        (503, json!({"error":{"code":"delegation_saturated"}}))
                    } else if scenario == "draining" {
                        (503, json!({"error":{"code":"daemon_draining"},"drain_remaining_ms":60_000}))
                    } else {
                        (if scenario == "ambiguous" { 502 } else { 503 }, json!({}))
                    };
                    tailnet_dispatch::dispatch_outcome(
                        Some((reply.0, reply.1.to_string().into_bytes())),
                        endpoint,
                        "child",
                        || {
                            lookups.push(endpoint.name.clone());
                            error(502, "peer_dispatch_outcome_unknown")
                        },
                    )
                },
            );
            let Admission::Replay(row) = reserve() else {
                panic!()
            };
            match scenario {
                "refused" | "saturated" | "draining" => {
                    assert_eq!(response.status, 201);
                    assert_eq!(attempts, ["a.tailnet.example", "b.tailnet.example"]);
                    assert_eq!(row.peer.unwrap().0, "b.tailnet.example");
                    assert!(lookups.is_empty());
                }
                "local" => {
                    assert_eq!(response.status, 201);
                    assert!(row.peer.is_none());
                }
                _ => {
                    assert_eq!(response.status, 502);
                    assert_eq!(attempts, ["a.tailnet.example"]);
                    assert_eq!(lookups, attempts);
                    assert_eq!(row.peer.unwrap().0, "a.tailnet.example");
                }
            }
        }
    }
    #[test]
    fn a_permanent_commit_runs_only_when_a_connected_peer_is_about_to_get_the_work() {
        for (case, commits, status) in [("unreachable", 0, 503), ("refused", 1, 503), ("ambiguous", 1, 502)] {
            let root = crate::storage::tests::temp_root(case);
            let balancer = WorkloadBalancer::new(root.clone());
            let begin = || {
                Ticket::begin_submitted(&root, "delegate/parent", "request", &"body", "child", None).unwrap()
            };
            let Admission::New(ticket) = begin() else { panic!() };
            let job = Job {
                endpoint: PeerEndpoint {
                    name: "a.tailnet.example".into(),
                    session: None,
                    ip: "127.0.0.1".into(),
                    config: crate::workload_balancer::PeerConfig { port: 8444 },
                },
                id: "child".into(),
                input: serde_json::from_value(json!({
                    "parent_thread_id":"parent", "provider":"codex", "id":"child", "prompt":"Review this"
                }))
                .unwrap(),
                pending: PendingPeer::new(Some(ticket), None),
            };
            let mut committed = 0;
            let response = job.run(
                &balancer,
                &mut || {
                    committed += 1;
                    if case == "refused" { Err(error(503, "lease_fenced")) } else { Ok(()) }
                },
                |_, _| unreachable!("a refill never falls back to this computer here"),
                |_, _, bind| {
                    if case == "unreachable" {
                        return Attempt::BeforeWrite(error(503, "peer_dispatch_unavailable"));
                    }
                    match bind() {
                        Ok(()) => Attempt::Final(error(502, "peer_dispatch_outcome_unknown")),
                        Err(refused) => Attempt::Final(refused),
                    }
                },
            );
            assert_eq!((committed, response.status), (commits, status), "{case}");
            match (case, begin()) {
                ("ambiguous", Admission::Replay(row)) => assert_eq!(row.peer.unwrap().0, "a.tailnet.example"),
                ("ambiguous", _) => panic!("work that may have started must not start again"),
                // Nothing was sent, so the same work can be offered again.
                (_, Admission::New(_)) => {}
                _ => panic!("{case} kept the work bound to the peer"),
            }
        }
    }
}
