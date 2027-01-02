#[test]
fn estop_conditional_resume_rejects_a_replacement_and_a_changed_actor() {
    let mesh = PeerMesh::new();
    let clear = |query: &str| {
        let request = format!("DELETE /v1/estop?{query} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{}\r\n", mesh.owner);
        mesh.send(request.as_bytes()).0
    };
    let stop = |time| {
        let status = crate::estop::audit::mutate(&mesh.root, true, None, time).unwrap();
        let at = status.activated_at.unwrap().replace('+', "%2B");
        format!("activated_at={at}&activated_by=local_api")
    };
    let now = chrono::Utc::now();
    let old = stop(now);
    let current = stop(now + chrono::Duration::seconds(1));
    assert_eq!(clear("activated_at=missing_actor"), 400);
    assert_eq!(clear(&old), 409);
    assert_eq!(clear(&current.replace("local_api", "another")), 409);
    assert!(crate::estop::active(&mesh.root));
    assert_eq!(clear(&current), 200);
    assert!(!crate::estop::active(&mesh.root));
}

const PEER_ESTOP: &str = "/v1/peers/estop";

#[test]
fn peer_estop_requires_a_linked_signature_even_in_observe_and_audits_once() {
    let mesh = PeerMesh::new();
    let body = br#"{"reason":"maintenance"}"#;
    let signed = mesh.envelope("POST", PEER_ESTOP, body, RECEIVER_ID, epoch_secs());
    let raw = post(PEER_ESTOP, &mesh.headers(&signed), body);
    let denied = |raw: &[u8], code: &str| {
        assert_eq!(mesh.send(raw), (403, code.to_owned()));
        assert!(!crate::estop::active(&mesh.root));
    };
    denied(
        &post(PEER_ESTOP, &mesh.peer, body),
        "peer_signature_missing",
    );
    denied(
        &post(PEER_ESTOP, &mesh.owner, body),
        "peer_session_required",
    );
    let mut forged = signed.clone();
    forged.signature[0] ^= 1;
    denied(
        &post(PEER_ESTOP, &mesh.headers(&forged), body),
        "peer_signature_invalid",
    );
    denied(
        &post(PEER_ESTOP, &mesh.headers(&signed), b"{}"),
        "peer_body_mismatch",
    );
    assert_eq!(mesh.send(&get(PEER_ESTOP, &mesh.peer)).0, 405);

    let (status, _, bytes) = peer_wire(&mesh.server, &mesh.svc, &raw);
    let receipt: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt, json!(crate::estop::status(&mesh.root)));
    assert_eq!(receipt["active"], true);
    assert_eq!(receipt["reason"], "maintenance");
    assert_eq!(
        receipt["activated_by"],
        format!("peer:{SENDER_ID}:{}", mesh.sender.key_id())
    );
    assert!(receipt["activated_at"].is_string());
    assert_eq!(mesh.send(&raw), (403, "peer_request_replayed".into()));
    let audit = std::fs::read_to_string(mesh.root.join(crate::estop::audit::AUDIT_FILE)).unwrap();
    assert_eq!(audit.lines().count(), 1);
    let record: Value = serde_json::from_str(&audit).unwrap();
    assert_eq!(record["actor"], receipt["activated_by"]);
    assert_eq!(record["outcome"], "ok");
    assert_eq!(record["action"], "engage");
    assert_eq!(record["active"], true);
}

#[test]
fn peer_estop_require_never_acknowledges_an_unaudited_pause() {
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let signed = mesh.envelope("POST", PEER_ESTOP, b"", RECEIVER_ID, epoch_secs());
    let raw = post(PEER_ESTOP, &mesh.headers(&signed), b"");
    std::fs::create_dir(mesh.root.join(crate::estop::audit::AUDIT_FILE)).unwrap();
    assert_eq!(mesh.send(&raw), (503, "estop_store_error".into()));
    assert!(crate::estop::active(&mesh.root));
    assert_eq!(mesh.send(&raw), (403, "peer_request_replayed".into()));
}

#[test]
fn peer_estop_rejects_unknown_and_misbound_signers() {
    let mesh = PeerMesh::new();
    let root = crate::storage::tests::temp_root("fw-estop-unlinked");
    let key = crate::peer_identity::keys::HostKeyStore::load_or_create(
        &root,
        "another.example.org",
        epoch_secs(),
    )
    .unwrap();
    let request = fw_core::peer_envelope::CanonicalRequest {
        method: "POST",
        path: PEER_ESTOP,
        raw_body: b"{}",
    };
    let env = key
        .sign_request(request, RECEIVER_ID, epoch_secs(), [7; 16])
        .unwrap();
    let raw = post(PEER_ESTOP, &mesh.headers(&env), b"{}");
    assert_eq!(mesh.send(&raw), (403, "peer_unknown".into()));
    assert_eq!(
        mesh.owner_post(
            "/v1/peers/identity/pin",
            json!({
                "peer_id":key.peer_id(), "public_key_hex":hex::encode(key.public_key()),
            })
        )
        .0,
        200
    );
    assert_eq!(mesh.send(&raw), (403, "peer_sender_mismatch".into()));
    let failures = peer_verify::recent_failures(&mesh.root);
    let latest = failures.last().unwrap();
    assert_eq!(latest.code, "peer_sender_mismatch");
    assert_eq!(latest.path, PEER_ESTOP);
    assert!(!crate::estop::active(&mesh.root));
}

#[test]
fn peer_svid_mesh_negotiates_once_and_rejects_replay_and_rotation() {
    use crate::peer_identity::{headers, keys::HostKeyStore, session, trust::PeerTrustStore};
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let (status, head, _) = peer_wire(&mesh.server, &mesh.svc, &mesh.signed("GET", b""));
    assert_eq!(status, 200);
    session::learn(&mesh.sender_root, RECEIVER_ID, status, &head);
    let sign = || {
        let request = fw_core::peer_envelope::CanonicalRequest {
            method: "GET",
            path: PEER_SYNC,
            raw_body: b"",
        };
        headers::sign(&mesh.sender_root, RECEIVER_ID, request, epoch_secs()).unwrap()
    };
    let first = sign();
    assert!(first.key_id.starts_with(session::PREFIX));
    let second = sign();
    assert_eq!(second.key_id, first.key_id);
    assert_ne!(second.nonce, first.nonce);
    let send = |env| mesh.send(&get(PEER_SYNC, &mesh.headers(env)));
    let mut forged = second.clone();
    forged.nonce = [255; 16];
    assert_eq!(send(&forged), (403, "peer_signature_invalid".into()));
    assert_eq!(send(&second).0, 200);
    assert_eq!(send(&first).0, 200);
    mesh.set_mode("observe");
    assert_eq!(send(&first), (403, "peer_request_replayed".into()));
    let third = sign();
    let (new, _) = HostKeyStore::rotate(&mesh.sender_root, SENDER_ID, epoch_secs()).unwrap();
    PeerTrustStore::rotate_peer_key(
        &mesh.root,
        SENDER_ID,
        new.public_key(),
        None,
        300,
        epoch_secs(),
    )
    .unwrap();
    assert_eq!(send(&third), (403, "peer_key_expired".into()));
    assert_eq!(sign().key_id, new.key_id());
    mesh.set_mode("require");
    assert_eq!(
        mesh.send(&mesh.signed("GET", b"")).0,
        200,
        "legacy rotation overlap"
    );
}

#[test]
fn peer_estop_respects_service_sharing() {
    let mesh = PeerMesh::new();
    let patch = br#"{"fleet_sharing":{"services":true,"peers":{"localhost":{"services":false}}}}"#;
    let raw = json_request("PATCH", "/v1/toggles", &mesh.owner, patch);
    assert_eq!(mesh.send(&raw).0, 200);
    let signed = mesh.envelope("POST", PEER_ESTOP, b"{}", RECEIVER_ID, epoch_secs());
    let call = post(PEER_ESTOP, &mesh.headers(&signed), b"{}");
    assert_eq!(mesh.send(&call), (403, "service_sharing_disabled".into()));
    assert!(!crate::estop::active(&mesh.root));
    assert!(!mesh.root.join(crate::estop::audit::AUDIT_FILE).exists());
}

#[test]
fn peer_estop_preserves_local_stop_and_appends_peer_audit() {
    let mesh = PeerMesh::new();
    let (status, local) = mesh.owner_post("/v1/estop", json!({"reason": "local maintenance"}));
    assert_eq!(status, 200);
    let body = br#"{"reason":"remote stop"}"#;
    let signed = mesh.envelope("POST", PEER_ESTOP, body, RECEIVER_ID, epoch_secs());
    let raw = post(PEER_ESTOP, &mesh.headers(&signed), body);
    let (status, _, bytes) = peer_wire(&mesh.server, &mesh.svc, &raw);
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), local);
    assert_eq!(json!(crate::estop::status(&mesh.root)), local);
    let audit = std::fs::read_to_string(mesh.root.join(crate::estop::audit::AUDIT_FILE)).unwrap();
    assert_eq!(audit.lines().count(), 2);
    let record: Value = serde_json::from_str(audit.lines().last().unwrap()).unwrap();
    assert_eq!(record["actor"], format!("peer:{SENDER_ID}:{}", mesh.sender.key_id()));
    assert_eq!(record["reason"], "remote stop");
    assert_eq!(record["prior_activated_by"], "local_api");
}

/// Give `server` a TLS port for [`RECEIVER_ID`] and return it with a client that trusts it.
fn listen_tls(server: &mut LoopbackServer) -> (u16, Arc<rustls::ClientConfig>) {
    let cert = rcgen::generate_simple_self_signed(vec![RECEIVER_ID.into()]).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let listener = crate::tls::Listener::bind(
        0, vec![cert.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    ).unwrap();
    let port = listener.socket.local_addr().unwrap().port();
    server.tls = Some(listener);
    (port, Arc::new(crate::tls::Mode::default().client(roots).unwrap()))
}

#[test]
fn peer_estop_owner_dispatch_and_svid_restart_recovery_over_tls() {
    use crate::{tailnet_dispatch, workload_balancer::{PeerEndpoint, PeerConfig, WorkloadBalancer}};
    let mut mesh = PeerMesh::new();
    mesh.set_mode("require");
    let (port, client) = listen_tls(&mut mesh.server);
    let server = Arc::new(mesh.server);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let _dispatch = server.start_dispatch(&snap, Some(mesh.svc), None, None).unwrap();
    let id = mesh.peer.trim().strip_prefix("Authorization: Peer ").unwrap();
    let endpoint = PeerEndpoint {
        name: RECEIVER_ID.into(), ip: "127.0.0.1".into(), config: PeerConfig { port },
        session: Some(Arc::new(BearerToken::new(id).unwrap())),
    };
    let store = ToggleStore::new(&mesh.sender_root);
    let balancer = WorkloadBalancer::new(mesh.sender_root.clone());
    balancer.simulated_endpoint(endpoint.clone());

    // Bootstrap by an actual signed RPC, then lose only the receiver's RAM.
    tailnet_dispatch::TEST_CLIENT.set(Some(client.clone()));
    let initial = tailnet_dispatch::report(&store, &endpoint, None).unwrap();
    assert_eq!(initial.0, 200, "{}", String::from_utf8_lossy(&initial.1));
    crate::peer_identity::session::invalidate(&mesh.root, SENDER_ID);
    tailnet_dispatch::TEST_CLIENT.set(Some(client.clone()));
    let mut checks = 0;
    let recovered = tailnet_dispatch::request::<()>(
        &store, &endpoint, "/v1/peers?scope=local", None, || {
            checks += 1;
            Some(())
        },
    ).unwrap();
    assert_eq!(recovered.0, 200);
    assert_eq!(checks, 2, "one new host-signed write with a fresh guard");
    let failures = peer_verify::recent_failures(&mesh.root);
    assert_eq!(failures.iter().filter(|f| f.code == "session_unknown").count(), 1);

    // A delegate POST whose pre-write authority expires must not be retried.
    crate::peer_identity::session::invalidate(&mesh.root, SENDER_ID);
    tailnet_dispatch::TEST_CLIENT.set(Some(client.clone()));
    let mut checks = 0;
    let refused = tailnet_dispatch::request(
        &store, &endpoint, "/v1/peers?scope=delegate", Some(&json!({})), || {
            checks += 1;
            (checks == 1).then_some(())
        },
    );
    assert!(refused.is_none());
    assert_eq!(checks, 2);

    tailnet_dispatch::TEST_CLIENT.set(Some(client));
    let action = json!({"action":"estop","node_id":RECEIVER_ID,"reason":"maintenance"});
    let raw = post("/v1/peers", &mesh.owner, action.to_string().as_bytes());
    let response = route_full(
        &raw, &snap,
        RouteServices { workload_balancer: Some(&balancer), toggles: Some(&store), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), Utc::now(),
    );
    let value: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(response.status, 200, "{value}");
    assert_eq!(value["node_id"], RECEIVER_ID);
    assert_eq!(value["receipt"], json!(crate::estop::status(&mesh.root)));
    assert_eq!(value["receipt"]["reason"], "maintenance");
    assert!(!crate::estop::active(&mesh.sender_root));
    let audit = std::fs::read_to_string(mesh.root.join(crate::estop::audit::AUDIT_FILE)).unwrap();
    let record: Value = serde_json::from_str(&audit).unwrap();
    assert_eq!(record["actor"], format!("peer:{SENDER_ID}:{}", mesh.sender.key_id()));
    assert_eq!(record["outcome"], "ok");
}
