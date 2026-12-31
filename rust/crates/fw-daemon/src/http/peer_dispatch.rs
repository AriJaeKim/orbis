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
        let Ok(estop) = crate::estop::DispatchCheck::prepare(balancer.state_dir()) else {
            return error(503, crate::estop::BLOCKED);
        };
        let peers = std::iter::once(endpoint).chain(std::mem::take(&mut pending.alternatives));
        let mut peers = peers.take(MAX_PEER_ATTEMPTS).peekable();
        let journal_error = || error(503, "execution_journal_unavailable");
        while let Some(endpoint) = peers.next() {
            let node = &endpoint.name;
            if let Some(route) = routing.as_mut() {
                route.target_node.clone_from(node);
            }
            // Both durable writes can wait on locks. Finish them before the peer
            // starts its header deadline, keeping the final safety checks at the write.
            let Some(claim) = pending.claim.as_ref() else { return journal_error() };
            if claim.bind_peer(node, endpoint.config.port, routing.clone()).is_err() {
                return journal_error();
            }
            if let Err(response) = balancer.check_remote_claim(&id, Some(node), Utc::now()) {
                return response;
            }
            let mut ticket = None;
            let attempt = send(&endpoint, &input, &mut || {
                // Only a confirmed pre-handler SVID refusal calls this again.
                // Restore the unsent claim so a failed retry guard releases it.
                if let Some(prior) = ticket.take() {
                    pending.claim = Some(prior);
                }
                if estop.blocked_before_write() {
                    return Err(error(503, crate::estop::BLOCKED));
                }
                commit()?;
                ticket = pending.start();
                Ok(())
            });
            // A snapshot can hold the history mutex past the peer's header deadline.
            // Keep it out of the gap between the final guard and the socket write.
            if ticket.is_some() {
                balancer.record_dispatch(node);
            }
            let (response, retryable) = match attempt {
                Attempt::BeforeWrite(r) | Attempt::RejectedUnavailable(r) => (r, true),
                Attempt::Final(r) => (r, false),
            };
            // Release the placement even on the last candidate. Unknown writes
            // keep both records bound to this peer for lookup, never spillover.
            let refused = ticket.is_none() || retryable || (400..500).contains(&response.status);
            if refused {
                if let Err(response) = balancer.release_rejected(&id, node) {
                    return response;
                }
                let more = retryable && (peers.peek().is_some() || pending.local.is_some());
                // Refill IDs are unique to one attempt. A confirmed non-launch
                // can discard its journal ticket too. Keyed callers keep replay.
                if (more || pending.refill) && let Some(claim) = ticket.take() {
                    pending.claim = Some(claim);
                }
                if more {
                    let Some(claim) = pending.claim.as_ref() else { return journal_error() };
                    if claim.unbind_rejected(node, endpoint.config.port).is_err() {
                        return journal_error();
                    }
                    continue;
                }
            }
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

    fn pinned_refill(ticket: Ticket, port: u16) -> Job {
        let mut pending = PendingPeer::new(Some(ticket), None);
        pending.refill = true;
        Job {
            endpoint: PeerEndpoint {
                name: "a.tailnet.example".into(),
                session: Some(std::sync::Arc::new(BearerToken::new(&"a".repeat(48)).unwrap())),
                ip: "127.0.0.1".into(),
                config: crate::workload_balancer::PeerConfig { port },
            },
            id: "child".into(),
            input: serde_json::from_value(json!({
                "parent_thread_id":"parent", "provider":"codex", "id":"child", "prompt":"Review this"
            })).unwrap(),
            pending,
        }
    }

    #[test]
    fn pinned_refill_releases_final_refusals_but_keeps_uncertain_placements() {
        for (case, commits, status) in [
            ("unreachable", 0, 503), ("refused", 1, 503), ("retry_fenced", 2, 503), ("denied", 1, 409),
            ("delegation_saturated", 1, 503), ("runner_at_capacity", 1, 503),
            ("handlers_busy", 1, 503), ("too_many_connections", 1, 503),
            ("execution_journal_full", 1, 503), ("pacing_settings_unavailable", 1, 503),
            ("delegate_program_disabled", 1, 503), ("sessions_unavailable", 1, 503),
            ("store_unavailable", 1, 503), ("threads_unavailable", 1, 503),
            ("estop_unavailable", 1, 503), ("balance_policy_unavailable", 1, 503),
            ("balance_claims_unavailable", 1, 503), ("balance_claims_at_capacity", 1, 503),
            ("projects_unavailable", 1, 503), ("invalid_project_store", 1, 503),
            ("unsafe_project_store", 1, 503), ("invalid_project_provider", 1, 503),
            ("project_provider_unavailable", 1, 503), ("auto_routing_unavailable", 1, 503),
            ("toggle_store_unavailable", 1, 503), ("completion_outbox_unavailable", 1, 503),
            ("managed_policy_unavailable", 1, 503), ("worktree_isolation_unavailable", 1, 503),
            ("delegate_provider_unavailable", 1, 503), ("balance_unavailable", 1, 503),
            ("peer_dispatch_unavailable", 1, 503), ("ram_limit_exceeded", 1, 503),
            ("local_request_limit_reached", 1, 503), ("daemon_draining", 1, 503),
            ("estop_active", 1, 503), ("execution_journal_unavailable", 1, 502),
            ("delegate_worker_unavailable", 1, 502), ("unknown_peer_error", 1, 502),
        ] {
            let root = crate::storage::tests::temp_root(case);
            let balancer = WorkloadBalancer::new(root.clone());
            let begin = || {
                Ticket::begin_submitted(&root, "delegate/parent", "request", &"body", "child", None).unwrap()
            };
            let Admission::New(ticket) = begin() else { panic!() };
            let mut committed = 0;
            let response = pinned_refill(ticket, 8444).run(
                &balancer,
                &mut || {
                    committed += 1;
                    if case == "refused" || (case == "retry_fenced" && committed == 2) {
                        Err(error(503, "lease_fenced"))
                    } else { Ok(()) }
                },
                |_, _| unreachable!("a pinned refill never falls back locally"),
                |endpoint, _, bind| {
                    if case == "unreachable" {
                        return Attempt::BeforeWrite(error(503, "peer_dispatch_unavailable"));
                    }
                    if case == "retry_fenced" { bind().unwrap(); }
                    if let Err(refused) = bind() {
                        return Attempt::Final(refused);
                    }
                    tailnet_dispatch::dispatch_outcome(
                        Some((if case == "denied" { 409 } else { 503 },
                            json!({"error":{"code":case}}).to_string().into_bytes())),
                        endpoint, "child", || {
                            assert_eq!(status, 502, "{case} should never require a lookup");
                            error(502, "peer_dispatch_outcome_unknown")
                        },
                    )
                },
            );
            assert_eq!((committed, response.status), (commits, status), "{case}");
            let sent = !matches!(case, "unreachable" | "refused" | "retry_fenced");
            assert_eq!(balancer.recent_for_test().len(), usize::from(sent), "{case}");
            let placement = balancer.check_remote_claim("child", None, Utc::now());
            if status == 502 {
                assert_eq!(placement.unwrap_err().status, 409);
                let Admission::Replay(row) = begin() else { panic!("uncertain work must stay pinned") };
                assert_eq!(row.peer.unwrap().0, "a.tailnet.example");
            } else {
                assert!(placement.is_ok(), "{case} leaked the last placement");
                assert!(matches!(begin(), Admission::New(_)), "{case} leaked the refill ticket");
            }
        }
    }

    #[test]
    fn pinned_refill_releases_placement_for_prelaunch_gate_responses() {
        use crate::http::delegate_guards::LaunchGateDenial::*;
        for denial in [
            HardCap, ProviderPacingDenied, EngineCountUnavailable, EngineSettingsUnavailable,
            HostGuard("ram_guard"), HostGuard("cpu_guard"),
        ] {
            let root = crate::storage::tests::temp_root("peer-launch-denial");
            let balancer = WorkloadBalancer::new(root.clone());
            let Admission::New(ticket) = Ticket::begin_submitted(
                &root, "delegate/parent", "request", &"body", "child", None,
            ).unwrap() else { panic!() };
            let result = pinned_refill(ticket, 8444).run(
                &balancer, &mut || Ok(()), |_, _| unreachable!(),
                |endpoint, _, commit| {
                    commit().unwrap();
                    let reply = denial.into_response();
                    tailnet_dispatch::dispatch_outcome(
                        Some((reply.status, reply.body)), endpoint, "child",
                        || panic!("{denial:?} refused the work before launch"),
                    )
                },
            );
            assert_eq!(result.status, 503, "{denial:?}");
            assert!(balancer.check_remote_claim("child", None, Utc::now()).is_ok(), "{denial:?}");
        }
    }

    #[test]
    fn peer_dispatch_submits_while_the_dispatch_history_is_locked() {
        use std::{sync::{Arc, mpsc}, time::Duration};
        let root = crate::storage::tests::temp_root("peer-history-contention");
        let balancer = Arc::new(WorkloadBalancer::new(root.clone()));
        let Admission::New(ticket) = Ticket::begin_submitted(
            &root, "delegate/parent", "request", &"body", "child", None,
        ).unwrap() else { panic!() };
        let (locked, ready) = mpsc::channel();
        let (written, wait) = mpsc::channel();
        let reader = Arc::clone(&balancer);
        let snapshot = std::thread::spawn(move || {
            let _history = reader.recent_for_test();
            locked.send(()).unwrap();
            // A regression times out instead of deadlocking the suite.
            wait.recv_timeout(Duration::from_secs(3)).is_ok()
        });
        let response = pinned_refill(ticket, 8444).run(
            &balancer, &mut || Ok(()), |_, _| unreachable!(),
            |_, _, before_write| {
                ready.recv().unwrap();
                before_write().unwrap();
                let _ = written.send(());
                Attempt::Final(json_response(201, &json!({"delegate":{"id":"child"}})))
            },
        );
        assert!(snapshot.join().unwrap(), "the pre-write guard waited for dispatch history");
        assert_eq!(response.status, 201);
        let history = balancer.recent_for_test();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].1, "a.tailnet.example");
    }

    #[test]
    fn peer_dispatch_waits_for_journal_before_native_tls_header_deadline() {
        use fw_core::storage::{LOCK_WAIT, lock_sidecar};
        use std::{sync::{Arc, mpsc}, time::Duration};
        let root = crate::storage::tests::temp_root("refill-journal-contention");
        let store = ToggleStore::new(&root);
        let balancer = WorkloadBalancer::new(root.clone());
        let Admission::New(ticket) = Ticket::begin_submitted(
            &root, "delegate/parent", "request", &"body", "child", None,
        ).unwrap() else { panic!() };
        let cert = rcgen::generate_simple_self_signed(vec!["a.tailnet.example".into()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let listener = crate::tls::Listener::bind(
            0, vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        ).unwrap();
        let job = pinned_refill(ticket, listener.socket.local_addr().unwrap().port());
        let mut server = LoopbackServer::bind(0, None).unwrap().with_toggle_store(ToggleStore::new(&root));
        server.tls = Some(listener);
        let server = Arc::new(server);
        let empty = json!({});
        let snap = fw_http_proto::Snapshot { status: &empty, providers: &empty };
        let _dispatch = server.start_dispatch(&snap, None, None, None).unwrap();
        let client = crate::tls::Mode::default().client(roots).unwrap();
        tailnet_dispatch::TEST_CLIENT.set(Some(Arc::new(client)));
        let (ready, held) = mpsc::channel();
        let lock = std::thread::spawn(move || {
            let _guard = lock_sidecar(
                &root.join("execution-journal.lock"), LOCK_WAIT, crate::execution_journal::POLL,
            ).unwrap();
            ready.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(900));
        });
        held.recv().unwrap();
        let mut submitted = false;
        let reply = job.dispatch(&balancer, &store, false, &mut || {
            submitted = true;
            Ok(())
        }, |_, _| unreachable!());
        lock.join().unwrap();
        // The test peer has no matching session. A real rejection proves that its
        // native header reader received the POST instead of timing out at 500 ms.
        assert!(submitted);
        assert!((400..500).contains(&reply.status), "{}", reply.status);
    }
}
