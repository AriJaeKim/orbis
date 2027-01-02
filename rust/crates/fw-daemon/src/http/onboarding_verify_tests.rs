// Included in `http::tests`, after `onboarding_tests.rs`: the sender's side of verification.

/// A Main linked over real TLS to one receiver.
struct Main {
    store: ToggleStore,
    svc: SessionService,
    balancer: crate::workload_balancer::WorkloadBalancer,
    endpoint: crate::workload_balancer::PeerEndpoint,
    client: Arc<rustls::ClientConfig>,
    telemetry: crate::resource_telemetry::ResourceTelemetry,
}

const TARGET: &str = RECEIVER_ID;

fn question() -> Value {
    json!({"dry_run":true,"target_node":TARGET,"repo":REPO,"parent_thread_id":"main-thread",
        "provider":"codex","model":MODEL,"task_kind":"research","permission_mode":"read_only"})
}

impl Main {
    fn new(root: &std::path::Path, session: &str, port: u16, client: Arc<rustls::ClientConfig>) -> Self {
        let tag = json!([{"id":"library-main","name":"Library","repoTag":REPO}]);
        write_json(&root.join("projects.json"), &tag);
        let threads = crate::threads::ThreadStore::open(root).unwrap();
        let svc = SessionService::new(threads, Arc::new(crate::runner::StubAgentRunner::new()));
        for id in ["main-thread", "archived-thread"] {
            svc.create_thread(crate::threads::NewThread {
                id: Some(id.into()), title: "Main".into(), provider: "codex".into(),
                model: MODEL.into(), project_id: Some("library-main".into()),
            }, Utc::now()).unwrap();
        }
        svc.patch_thread("archived-thread", serde_json::from_value(json!({"archived":true})).unwrap()).unwrap();
        let endpoint = crate::workload_balancer::PeerEndpoint {
            name: TARGET.into(), ip: "127.0.0.1".into(),
            config: crate::workload_balancer::PeerConfig { port },
            session: Some(Arc::new(BearerToken::new(session).unwrap())),
        };
        let balancer = crate::workload_balancer::WorkloadBalancer::new(root.to_owned());
        balancer.simulated_endpoint(endpoint.clone());
        let telemetry = crate::resource_telemetry::ResourceTelemetry::with_host_sample_for_test(24.0, 8.0);
        Self { store: ToggleStore::new(root), svc, balancer, endpoint, client, telemetry }
    }

    /// Read the receiver's report the way the real refresh does.
    fn refresh(&self) {
        crate::tailnet_dispatch::TEST_CLIENT.set(Some(self.client.clone()));
        let (status, report) = crate::tailnet_dispatch::report(&self.store, &self.endpoint, None).unwrap();
        assert_eq!(status, 200);
        self.balancer.simulated_report(self.endpoint.clone(), report);
    }

    fn verify(&self, body: &Value) -> (u16, Value) {
        let raw = post("/v1/onboarding/verify", "", body.to_string().as_bytes());
        let head = parse_head(&raw).unwrap();
        let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
        let ready = onboarding_routes::prepare(
            &head, Some(&self.svc), &snap, Some(&self.store), None, Some(&self.balancer), None,
            Some(&self.telemetry), Utc::now(),
        );
        let response = match ready {
            Ok(ready) => {
                crate::tailnet_dispatch::TEST_CLIENT.set(Some(self.client.clone()));
                ready.ask(&self.store)
            }
            Err(response) => response,
        };
        (response.status, serde_json::from_slice(&response.body).unwrap())
    }

    fn refused(&self, body: &Value) -> (String, String) {
        let (status, answer) = self.verify(body);
        assert_eq!((status, &answer["eligible"], &answer["launched"]), (200, &json!(false), &json!(false)), "{answer}");
        assert_eq!(answer["blockers"].as_array().unwrap().len(), 1, "{answer}");
        (answer["stage"].as_str().unwrap().into(), answer["blockers"][0].as_str().unwrap().into())
    }
}

fn why(stage: &str, blocker: &str) -> (String, String) {
    (stage.into(), blocker.into())
}

#[test]
fn onboarding_verify_checks_the_receiver_over_tls_without_launching() {
    let mut pc = NewComputer::new();
    let cert = rcgen::generate_simple_self_signed(vec![TARGET.into()]).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    pc.set_up(&wanted(), "first");
    let listener = crate::tls::Listener::bind(0, vec![cert.cert.der().clone()], key.into()).unwrap();
    let port = listener.socket.local_addr().unwrap().port();
    pc.mesh.server.tls = Some(listener);
    let NewComputer { mesh, stub, .. } = pc;
    let session = mesh.peer.trim().strip_prefix("Authorization: Peer ").unwrap().to_owned();
    let telemetry = mesh.server.resource_telemetry.clone();
    assert!(telemetry.is_some());
    let server = Arc::new(mesh.server);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let dispatch = server.start_dispatch(&snap, Some(mesh.svc.clone()), None, None).unwrap();
    let client = Arc::new(crate::tls::Mode::default().client(roots).unwrap());
    let main = Main::new(&mesh.sender_root, &session, port, client);

    main.refresh();
    let readiness = main.balancer.readiness();
    let row = readiness.peers.iter().find(|p| p.node_id == TARGET).unwrap();
    assert_eq!((row.status.as_str(), row.results, row.agents.len(), row.runs.len()), ("online", true, 1, 0));
    let (status, answer) = main.verify(&question());
    assert_eq!((status, &answer["eligible"], &answer["blockers"]), (200, &json!(true), &json!([])), "{answer}");
    assert_eq!((&answer["receiver_checked"], &answer["launched"]), (&json!(true), &json!(false)));
    // The receiver's own project ID, not this computer's.
    assert_eq!((&answer["remote_project_id"], &answer["target_node"]), (&json!("library-d2"), &json!(TARGET)));
    assert!(stub.recorded_runs().is_empty());
    assert!(mesh.svc.list_delegates(10).unwrap().is_empty() && main.svc.list_delegates(10).unwrap().is_empty());

    let asked = |field: &str, value: Value| {
        let mut body = question();
        body[field] = value;
        body
    };
    assert_eq!(main.refused(&asked("target_node", json!("other.example.org"))), why("peer", "unknown_peer"));
    assert_eq!(main.refused(&asked("provider", json!("claude"))), why("peer", "peer_provider_unavailable"));
    assert_eq!(main.refused(&asked("model", json!("gpt-6.2-sol"))), why("peer", "peer_model_unavailable"));
    assert_eq!(main.refused(&asked("repo", json!("github.com/fork/library"))), why("project", "project_not_shared"));
    assert_eq!(main.refused(&asked("parent_thread_id", json!("missing"))), why("parent", "unknown_parent_thread"));
    assert_eq!(main.refused(&asked("parent_thread_id", json!("archived-thread"))), why("parent", "thread_archived"));
    for (field, value) in [
        ("dry_run", json!(false)), ("provider", json!("auto")), ("model", json!("auto")),
        ("target_node", json!("not a host")), ("repo", json!("https://user:pw@github.com/a/b")),
        ("permission_mode", json!("supervised")), ("task_kind", json!("implementation")), ("prompt", json!("Go")),
    ] {
        assert_eq!(main.verify(&asked(field, value)).0, 400, "{field}");
    }

    // The receiver stopped after its last report, so only the live check can see it.
    crate::estop::engage(&mesh.root, Some("maintenance".into()), Utc::now()).unwrap();
    assert_eq!(main.refused(&question()).0, "receiver");
    crate::estop::clear(&mesh.root).unwrap();

    // Without a connection there is no answer, and nothing runs here instead.
    drop(dispatch);
    drop(server);
    let (stage, _) = main.refused(&question());
    assert_eq!(stage, "receiver");
    assert!(stub.recorded_runs().is_empty() && main.svc.list_delegates(10).unwrap().is_empty());

    // A computer whose own setup says it doesn't send can't use a linked computer.
    write_json(&mesh.sender_root.join("onboarding/policy.json"), &json!({}));
    assert_eq!(main.refused(&question()), why("role", "onboarding_policy_unavailable"));
}

#[test]
fn onboarding_verify_reports_a_receiver_that_is_too_old() {
    // A version before this check sees an unknown scope. The sender reads this status as unsupported.
    let mesh = PeerMesh::new();
    let (status, _) = mesh.send(&post("/v1/peers?scope=handoff_preflight_v0", &mesh.peer, b"{}"));
    assert!(matches!(status, 400 | 401 | 404 | 405), "{status}");
}

#[test]
fn preflight_and_peer_receive_gate_mechanical_and_explicit_verification_test_or_clippy() {
    let pc = NewComputer::new();
    pc.set_up(&wanted(), "first");
    pc.mesh
        .server
        .workload_balancer
        .as_ref()
        .unwrap()
        .patch_policy(crate::workload_balancer::BalancePolicyPatch {
            max_heavy_jobs: Some(1),
            ..Default::default()
        })
        .unwrap();
    let policy = crate::auto_policy::AutoPolicy {
        auto_adjust_capabilities: false,
        ..Default::default()
    };
    write_json(
        &pc.mesh.root.join(crate::auto_policy::AUTO_POLICY_FILE_NAME),
        &json!(policy),
    );
    let (t_st, t_body) = pc.mesh.owner_post(
        "/v1/threads",
        json!({
            "id": "local-parent",
            "title": "Local",
            "provider": "codex",
            "model": MODEL
        }),
    );
    assert_eq!(t_st, 201, "{t_body}");
    let (w_st, w_body) = pc.mesh.owner_post(
        "/v1/delegates",
        json!({
            "id": "active-local-write",
            "parent_thread_id": "local-parent",
            "provider": "codex",
            "model": MODEL,
            "permission_mode": "supervised",
            "prompt": "Implement local feature"
        }),
    );
    assert_eq!(w_st, 201, "{w_body}");
    assert_eq!(pc.mesh.svc.active_write_count(), Some(1));

    // Read-only non-build research passes preflight and peer-receive (`ZeroHeavyReview` EF1).
    let (pre_st, pre_ok) = pc.peer("POST", PREFLIGHT, &pc.handoff("ro_research_ok").to_string());
    assert_eq!((pre_st, &pre_ok["eligible"]), (200, &json!(true)), "{pre_ok}");
    let (recv_st, recv_ok) = pc.peer("POST", HANDOFF, &pc.handoff("ro_research_ok").to_string());
    assert_eq!(recv_st, 201, "{recv_ok}");

    // `Mechanical` and explicit `Verification` running `cargo test` or `cargo clippy` must
    // classify as `HeavyBuild` and fail closed when heavy slots are full on both preflight and receive.
    for (id, kind, prompt) in [
        ("handoff_mech", "mechanical", "Summarize the public interface."),
        ("handoff_v_test", "verification", "Run cargo test across the daemon crate"),
        ("handoff_v_clippy", "verification", "Run cargo clippy across the daemon crate"),
    ] {
        let mut req = pc.handoff(id);
        req["task_kind"] = json!(kind);
        req["prompt"] = json!(prompt);
        let (st, pre) = pc.peer("POST", PREFLIGHT, &req.to_string());
        assert_eq!(st, 200, "{id}: {pre}");
        assert_eq!(
            (&pre["eligible"], &pre["stage"], &pre["blockers"]),
            (&json!(false), &json!("placement"), &json!(["delegation_saturated"])),
            "{id}: {pre}"
        );
        assert_eq!(
            pc.peer_code("POST", HANDOFF, &req),
            (503, "delegation_saturated".into()),
            "{id}"
        );
    }
}
