// Included in `http::tests`, after `peer_config_sync_tests.rs`.

const PEER_SYNC: &str = "/v1/peers?scope=config_sync";
// Use a valid MagicDNS host for production TLS client requests.
const RECEIVER_ID: &str = "receiver.test.ts.net";
const SENDER_ID: &str = "linked.example.org";

/// A socket server with a selected Main, its pinned key, and a signed-in peer session.
struct PeerMesh {
    root: std::path::PathBuf,
    sender_root: std::path::PathBuf,
    sender: crate::peer_identity::keys::HostSigningKey,
    server: LoopbackServer,
    svc: Arc<SessionService>,
    owner: String,
    peer: String,
}

fn epoch_secs() -> u64 {
    Utc::now().timestamp() as u64
}

/// Status, raw status line with headers, and JSON body.
fn peer_wire(server: &LoopbackServer, svc: &Arc<SessionService>, raw: &[u8]) -> (u16, Vec<u8>, Vec<u8>) {
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    socket.write_all(raw).unwrap();
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    assert!(server.serve_one_with_sessions(&snap, Some(svc)).unwrap());
    let mut wire = Vec::new();
    socket.read_to_end(&mut wire).unwrap();
    let split = wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let status = std::str::from_utf8(&wire[9..12]).unwrap().parse().unwrap();
    let body = wire.split_off(split);
    (status, wire, body)
}

impl PeerMesh {
    fn new() -> Self {
        let (root, svc, _) = session_harness();
        let svc = Arc::new(svc);
        crate::auth_store::init(&root, "owner", "test").unwrap();
        let balancer = Arc::new(crate::workload_balancer::WorkloadBalancer::new(root.clone()));
        balancer.simulated_refused_link();
        balancer.config_sync.simulate_offline();
        let mut server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        server.workload_balancer = Some(balancer);
        server.web_host.core_dir = Some(root.clone());
        server.toggles = Some(ToggleStore::new(&root));
        let sender_root = crate::storage::tests::temp_root("fw-peer-sender");
        let sender = crate::peer_identity::keys::HostKeyStore::load_or_create(&sender_root, SENDER_ID, epoch_secs()).unwrap();
        let owner = auth(&format!("Bearer {TOKEN}"));
        let mut mesh = Self { root, sender_root, sender, server, svc, owner, peer: String::new() };

        let (status, identity) = mesh.owner_post("/v1/peers/identity/host", json!({"action":"init","peer_id":RECEIVER_ID}));
        assert_eq!(status, 200, "{identity}");
        let pin = json!({"peer_id":SENDER_ID,"public_key_hex":fw_core::peer_envelope::encode_hex(&mesh.sender.public_key())});
        let (status, pinned) = mesh.owner_post("/v1/peers/identity/pin", pin);
        assert_eq!(status, 200, "{pinned}");
        let (status, role) = mesh.owner_post("/v1/peers", json!({"action":"set_role","node_id":SENDER_ID,"role":"main"}));
        assert_eq!(status, 200, "{role}");
        let login = balance_request(&mesh.server, &mesh.svc, &post("/v1/auth/login", "",
            br#"{"username":"owner","password":"test","scope":"peer"}"#)).1;
        mesh.peer = auth(&format!("Peer {}", login["peer_session"].as_str().unwrap()));
        mesh
    }

    fn owner_post(&self, path: &str, body: Value) -> (u16, Value) {
        balance_request(&self.server, &self.svc, &post(path, &self.owner, body.to_string().as_bytes()))
    }

    fn set_mode(&self, mode: &str) {
        let patch = json!({"peer_verify_mode":mode}).to_string();
        let raw = json_request("PATCH", "/v1/toggles", &self.owner, patch.as_bytes());
        let (status, saved) = balance_request(&self.server, &self.svc, &raw);
        assert_eq!(status, 200, "{saved}");
    }

    fn envelope(&self, method: &str, path: &str, body: &[u8], receiver: &str, at: u64) -> fw_core::peer_envelope::PeerEnvelope {
        let request = fw_core::peer_envelope::CanonicalRequest { method, path, raw_body: body };
        let nonce = fw_core::peer_envelope::generate_nonce().unwrap();
        self.sender.sign_request(request, receiver, at, nonce).unwrap()
    }

    fn headers(&self, envelope: &fw_core::peer_envelope::PeerEnvelope) -> String {
        let mut extra = self.peer.clone();
        for (name, value) in crate::peer_identity::headers::encode(envelope) {
            extra.push_str(&format!("{name}: {value}\r\n"));
        }
        extra
    }

    fn signed(&self, method: &str, body: &[u8]) -> Vec<u8> {
        let extra = self.headers(&self.envelope(method, PEER_SYNC, body, RECEIVER_ID, epoch_secs()));
        if method == "GET" { get(PEER_SYNC, &extra) } else { post(PEER_SYNC, &extra, body) }
    }

    fn send(&self, raw: &[u8]) -> (u16, String) {
        let (status, _, body) = peer_wire(&self.server, &self.svc, raw);
        let body: Value = serde_json::from_slice(&body).unwrap();
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    }
}

fn peer_snapshot(root: &std::path::Path, revision: u64) -> Vec<u8> {
    let toggles = ToggleStore::new(root).load().unwrap();
    let mut config = json!(crate::toggles::SyncableConfigSnapshot::project(&toggles));
    config["pace_models"] = json!({"org-model": revision.is_multiple_of(2)});
    let snapshot = fw_core::config_sync::Envelope::seal(config, revision, 1, &"a1".repeat(16)).unwrap();
    serde_json::to_vec(&snapshot).unwrap()
}

#[test]
fn peer_observe_serves_unsigned_requests_and_records_the_failure() {
    let mesh = PeerMesh::new();
    assert_eq!(mesh.send(&get(PEER_SYNC, &mesh.peer)), (200, String::new()));
    let (status, view) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["mode"], "observe");
    assert_eq!(view["identity"]["peer_id"], RECEIVER_ID);
    assert_eq!(view["trusted_peers"][0]["peer_id"], SENDER_ID);
    let failure = &view["recent_failures"][0];
    assert_eq!((&failure["code"], &failure["mode"]), (&json!("peer_signature_missing"), &json!("observe")), "{view}");
    let text = view.to_string();
    assert!(!text.contains("seed") && !text.contains("private"), "{text}");
}

#[test]
fn peer_require_checks_loopback_peer_scopes_independently_of_bearer_preflight() {
    let mesh = PeerMesh::new();
    let guard = |raw: &[u8]| {
        let head = parse_head(raw).unwrap();
        peer_verify::guard(
            mesh.server.toggles.as_ref(), Some(Resource::Peers), &head, raw, false, Some(&bearer()),
        )
    };
    let unsigned = get(PEER_SYNC, &mesh.owner);
    let head = parse_head(&unsigned).unwrap();
    let linked = |verified| peer_verify::check_sender(
        mesh.server.toggles.as_ref(), verified, SENDER_ID, &head,
    );
    assert!(matches!(guard(&unsigned), Ok(None)), "observe");
    assert!(linked(None).is_ok());
    mesh.set_mode("require");
    assert_eq!(linked(None).unwrap_err().status, 403);
    for raw in [&unsigned, &post("/v1/peers?scope=delegate", &mesh.owner, b"{}")] {
        let rejection = guard(raw).unwrap_err();
        let body: Value = serde_json::from_slice(&rejection.body).unwrap();
        assert_eq!(rejection.status, 403);
        assert_eq!(body["error"]["code"], "peer_signature_missing");
    }
    // The socket still requires a peer session as well as the signature.
    assert_eq!(mesh.send(&unsigned), (403, "peer_session_required".into()));
    assert_eq!(mesh.send(&mesh.signed("GET", b"")).0, 200);
    assert_eq!(mesh.send(&get("/v1/peers", &mesh.owner)).0, 200);
    assert!(matches!(guard(&post("/v1/peers?scope=t3_resume", &mesh.owner, b"{}")), Ok(None)));

    let env = mesh.envelope("GET", PEER_SYNC, b"", RECEIVER_ID, epoch_secs());
    let mut signed = mesh.owner.clone();
    for (name, value) in crate::peer_identity::headers::encode(&env) {
        signed.push_str(&format!("{name}: {value}\r\n"));
    }
    let verified = guard(&get(PEER_SYNC, &signed)).unwrap().unwrap();
    assert_eq!(verified.sender_peer_id, SENDER_ID);
    assert!(linked(Some(&verified)).is_ok());
}

#[test]
fn peer_require_names_why_each_request_was_refused() {
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let refused = |raw: &[u8], code: &str| assert_eq!(mesh.send(raw), (403, code.to_owned()));
    let now = epoch_secs();

    refused(&get(PEER_SYNC, &mesh.peer), "peer_signature_missing");
    refused(&get(PEER_SYNC, &format!("{}X-Orbis-Peer-Sender: {SENDER_ID}\r\n", mesh.peer)), "peer_signature_malformed");

    let body = peer_snapshot(&mesh.root, 4);
    let mut tampered = mesh.signed("POST", &body);
    let last = tampered.len() - 2;
    tampered[last] ^= 1;
    refused(&tampered, "peer_body_mismatch");

    let elsewhere = mesh.envelope("GET", "/v1/peers", b"", RECEIVER_ID, now);
    refused(&get(PEER_SYNC, &mesh.headers(&elsewhere)), "peer_signature_invalid");
    let other = mesh.envelope("GET", PEER_SYNC, b"", "other.example.org", now);
    refused(&get(PEER_SYNC, &mesh.headers(&other)), "peer_wrong_receiver");
    let stale = mesh.envelope("GET", PEER_SYNC, b"", RECEIVER_ID, now - 1_000);
    refused(&get(PEER_SYNC, &mesh.headers(&stale)), "peer_timestamp_stale");

    let mut stranger = mesh.envelope("GET", PEER_SYNC, b"", RECEIVER_ID, now);
    stranger.sender_peer_id = "stranger.example.org".into();
    refused(&get(PEER_SYNC, &mesh.headers(&stranger)), "peer_unknown");
    let mut wrong_key = mesh.envelope("GET", PEER_SYNC, b"", RECEIVER_ID, now);
    wrong_key.key_id = "unpinned-key".into();
    refused(&get(PEER_SYNC, &mesh.headers(&wrong_key)), "peer_key_unknown");

    let valid = mesh.signed("GET", b"");
    assert_eq!(mesh.send(&valid), (200, String::new()));
    refused(&valid, "peer_request_replayed");

    let (status, view) = mesh.owner_post("/v1/peers/identity/revoke",
        json!({"peer_id":SENDER_ID,"key_id":mesh.sender.key_id()}));
    assert_eq!(status, 200, "{view}");
    refused(&mesh.signed("GET", b""), "peer_key_revoked");
    let (status, view) = mesh.owner_post("/v1/peers/identity/revoke", json!({"peer_id":SENDER_ID}));
    assert_eq!(status, 200, "{view}");
    refused(&mesh.signed("GET", b""), "peer_revoked");
}

#[test]
fn peer_signed_config_sync_is_accepted_but_never_downgrades() {
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let newer = peer_snapshot(&mesh.root, 4);
    assert_eq!(mesh.send(&mesh.signed("POST", &newer)), (200, String::new()));
    let older = peer_snapshot(&mesh.root, 3);
    assert_eq!(mesh.send(&mesh.signed("POST", &older)), (409, "stale_config_revision".into()));

    // The reply is signed for the computer that asked, over the exact bytes sent.
    let (status, head, body) = peer_wire(&mesh.server, &mesh.svc, &mesh.signed("GET", b""));
    assert_eq!(status, 200);
    let (_, identity) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    let public = fw_core::peer_envelope::decode_hex_exact::<32>(
        identity["identity"]["public_key_hex"].as_str().unwrap()).unwrap();
    crate::peer_identity::trust::PeerTrustStore::pin_peer(
        &mesh.sender_root, RECEIVER_ID, None, public, None, epoch_secs()).unwrap();
    let verify = |body: &[u8]| crate::peer_identity::config::verify_reply(
        &mesh.sender_root, RECEIVER_ID, &head, body, epoch_secs());
    let mut altered = body.clone();
    altered.push(b' ');
    assert!(verify(&altered).is_err());
    assert_eq!(verify(&body).unwrap().sender_peer_id, RECEIVER_ID);
    assert!(verify(&body).unwrap_err().contains("replay"));
}

#[test]
fn peer_identity_routes_are_local_owner_only() {
    let mesh = PeerMesh::new();
    let read = |extra: &str| mesh.send(&get("/v1/peers/identity", extra));
    assert_eq!(read("").0, 401);
    assert_eq!(read(&mesh.peer), (403, "local_session_required".into()));
    let body = br#"{"action":"rotate"}"#;
    assert_eq!(mesh.send(&post("/v1/peers/identity/host", &mesh.peer, body)).0, 403);
    assert_eq!(mesh.send(&post("/v1/peers/identity/host", "", body)).0, 401);

    let act = |action: &str| mesh.owner_post("/v1/peers/identity/host", json!({"action":action}));
    let (status, staged) = act("stage");
    assert_eq!(status, 200, "{staged}");
    let next = staged["identity"]["staged_key_id"].as_str().unwrap().to_owned();
    let (status, active) = act("activate");
    assert_eq!((status, active["identity"]["active_key_id"].as_str()), (200, Some(next.as_str())), "{active}");
    assert_eq!(act("activate").0, 409);
    assert_eq!(act("discard").0, 200);
    let pin = |key: String| {
        let (status, body) = mesh.owner_post("/v1/peers/identity/pin",
            json!({"peer_id":SENDER_ID,"public_key_hex":key}));
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    assert_eq!(pin("ab".repeat(32)), (400, "invalid_public_key".into()));
    assert_eq!(pin(fw_core::peer_envelope::encode_hex(&mesh.sender.public_key())), (409, "peer_already_pinned".into()));
}

#[test]
fn peer_sender_mismatch_rejects_peer_b_signing_on_peer_a_session() {
    let mesh = PeerMesh::new();
    let peer_b_root = crate::storage::tests::temp_root("fw-peer-b");
    let peer_b = crate::peer_identity::keys::HostKeyStore::load_or_create(
        &peer_b_root, "peer-b.example.org", epoch_secs(),
    ).unwrap();
    let (status, pinned) = mesh.owner_post("/v1/peers/identity/pin", json!({
        "peer_id": "peer-b.example.org",
        "public_key_hex": fw_core::peer_envelope::encode_hex(&peer_b.public_key()),
    }));
    assert_eq!(status, 200, "{pinned}");

    // Configure shared project + backlog item so scope=backlog_claim can accept a real claim.
    std::fs::write(
        mesh.root.join("projects.json"),
        json!([{"id": "shared", "name": "Library", "repoTag": "books"}]).to_string(),
    ).unwrap();
    let toggles = ToggleStore::new(&mesh.root);
    toggles.apply_patch(
        &serde_json::from_value(json!({"fleet_sharing": {
            "backlog_main": "local", "shared_project_ids": ["shared"]
        }})).unwrap(),
        1,
    ).unwrap();
    let item = crate::backlog::Entry { repo: "books".into(), title: "task".into(), ..Default::default() };
    let task_id = crate::backlog::Ledger::open(&mesh.root).unwrap().upsert(&item).unwrap();
    let claim_body = json!({"op": "claim", "id": task_id, "request": {"host_id": "pretend", "worker_id": "w"}}).to_string();

    let sign_with = |key: &crate::peer_identity::keys::HostSigningKey, method: &str, path: &str, body: &[u8]| {
        let req = fw_core::peer_envelope::CanonicalRequest { method, path, raw_body: body };
        let env = key.sign_request(req, RECEIVER_ID, epoch_secs(), fw_core::peer_envelope::generate_nonce().unwrap()).unwrap();
        let mut extra = mesh.peer.clone();
        for (name, value) in crate::peer_identity::headers::encode(&env) {
            extra.push_str(&format!("{name}: {value}\r\n"));
        }
        if method == "GET" { get(path, &extra) } else { post(path, &extra, body) }
    };

    // In Observe mode, peer B signing on peer A's session is logged as peer_sender_mismatch and allowed.
    let snap2 = peer_snapshot(&mesh.root, 2);
    assert_eq!(mesh.send(&sign_with(&peer_b, "POST", PEER_SYNC, &snap2)), (200, String::new()));
    let fleet_threads = crate::live_routes::fleet_threads::LOCAL_PATH;
    let extra_scopes = [
        ("GET", fleet_threads, &b""[..]),
        ("GET", "/v1/peers?scope=projects", &b""[..]),
        ("GET", "/v1/peers?scope=result&id=r1", &b""[..]),
        ("GET", "/v1/peers?scope=local", &b""[..]),
        ("POST", "/v1/peers?scope=delegate", &b"{}"[..]),
        ("POST", "/v1/peers?scope=schedule", &b"{}"[..]),
        ("POST", "/v1/peers?scope=handoff", &b"{}"[..]),
    ];
    for (method, path, body) in extra_scopes {
        let (st, code) = mesh.send(&sign_with(&peer_b, method, path, body));
        assert_ne!(code, "peer_sender_mismatch", "observe must not block {path} ({st})");
    }
    let (_, view) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    let logged = view["recent_failures"].as_array().unwrap();
    for (_, path, _) in extra_scopes {
        assert!(
            logged.iter().any(|f| {
                f["code"] == "peer_sender_mismatch" && f["mode"] == "observe" && f["path"] == path
            }),
            "missing observe mismatch for {path}: {view}"
        );
    }

    // In Require mode, peer B's valid Ed25519 signature on peer A's session/IP is refused on every linked-peer route.
    mesh.set_mode("require");
    assert_eq!(mesh.send(&sign_with(&mesh.sender, "GET", fleet_threads, b"")), (200, String::new()));
    let snap5 = peer_snapshot(&mesh.root, 5);
    assert_eq!(mesh.send(&sign_with(&peer_b, "GET", PEER_SYNC, b"")), (403, "peer_sender_mismatch".into()));
    assert_eq!(mesh.send(&sign_with(&peer_b, "POST", PEER_SYNC, &snap5)), (403, "peer_sender_mismatch".into()));
    assert_eq!(mesh.send(&sign_with(&peer_b, "GET", "/v1/peers?scope=lease", b"")), (403, "peer_sender_mismatch".into()));
    assert_eq!(mesh.send(&sign_with(&peer_b, "POST", "/v1/peers?scope=lease_handoff", b"{}")), (403, "peer_sender_mismatch".into()));
    assert_eq!(mesh.send(&sign_with(&peer_b, "POST", "/v1/peers?scope=t3_checkpoints", b"{}")), (403, "peer_sender_mismatch".into()));
    assert_eq!(mesh.send(&sign_with(&peer_b, "POST", "/v1/peers?scope=backlog_claim", claim_body.as_bytes())),
        (403, "peer_sender_mismatch".into()));
    for (method, path, body) in extra_scopes {
        assert_eq!(
            mesh.send(&sign_with(&peer_b, method, path, body)),
            (403, "peer_sender_mismatch".into()),
            "require must refuse mismatch on {path}"
        );
    }

    // Verify peer B could not advance config_sync or claim the backlog item as peer A.
    let (_, peers_view) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers", &mesh.owner));
    assert_eq!(peers_view["config_sync"]["config_revision"], 2, "{peers_view}");
    assert_eq!(mesh.send(&sign_with(&mesh.sender, "POST", PEER_SYNC, &snap5)), (200, String::new()));
    let (status, claimed) = balance_request(
        &mesh.server, &mesh.svc,
        &sign_with(&mesh.sender, "POST", "/v1/peers?scope=backlog_claim", claim_body.as_bytes()),
    );
    assert_eq!((status, claimed["claimed_by_host"].as_str()), (200, Some(SENDER_ID)), "{claimed}");

    // Ambiguous linked names at the same IP (100.64.0.9) and an allowed unlinked tailnet peer (100.64.0.10).
    struct TailnetNodes;
    impl crate::live_routes::FleetPeersBackend for TailnetNodes {
        fn list_peers(&self) -> Vec<crate::live_routes::FleetPeer> {
            crate::live_routes::parse_tailscale_status_json(br#"{"Peer":{
                "a":{"HostName":"amb","Online":true,"TailscaleIPs":["100.64.0.9"]},
                "b":{"HostName":"unlinked","Online":true,"TailscaleIPs":["100.64.0.10"]}
            }}"#)
        }
    }
    let (amb_root, amb_svc, _) = session_harness();
    let amb_svc = Arc::new(amb_svc);
    crate::auth_store::init(&amb_root, "owner", "test").unwrap();
    let dup = serde_json::to_vec(&json!([
        {"name": SENDER_ID, "ip": "100.64.0.9", "port": 8444, "session": null},
        {"name": "peer-b.example.org", "ip": "100.64.0.9", "port": 8444, "session": null}
    ])).unwrap();
    crate::auth_store::peer_links::save(&amb_root, &dup).unwrap();
    let amb_bal = Arc::new(crate::workload_balancer::WorkloadBalancer::new(amb_root.clone()));
    assert_eq!(amb_bal.linked_names_at("100.64.0.9").len(), 2);
    let mut amb_server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    amb_server.workload_balancer = Some(amb_bal);
    amb_server.live_services = Some(
        crate::live_routes::LiveServices::default().with_fleet_peers(Arc::new(TailnetNodes)),
    );
    amb_server.web_host.core_dir = Some(amb_root.clone());
    amb_server.toggles = Some(ToggleStore::new(&amb_root));
    let (st, _) = balance_request(&amb_server, &amb_svc, &post("/v1/peers/identity/host", &mesh.owner,
        json!({"action":"init","peer_id":RECEIVER_ID}).to_string().as_bytes()));
    assert_eq!(st, 200);
    let (st, _) = balance_request(&amb_server, &amb_svc, &post("/v1/peers/identity/pin", &mesh.owner,
        json!({"peer_id":SENDER_ID,"public_key_hex":fw_core::peer_envelope::encode_hex(&mesh.sender.public_key())}).to_string().as_bytes()));
    assert_eq!(st, 200);
    let peer_login_at = |ip: &str| {
        let proxy = format!("X-Forwarded-Proto: https\r\nX-Forwarded-For: {ip}\r\n");
        let (st, login) = balance_request(&amb_server, &amb_svc, &post("/v1/auth/login", &proxy,
            br#"{"username":"owner","password":"test","scope":"peer"}"#));
        assert_eq!(st, 200, "{login}");
        format!("{proxy}{}", auth(&format!("Peer {}", login["peer_session"].as_str().unwrap())))
    };
    let amb_hdr = peer_login_at("100.64.0.9");
    let unlinked_hdr = peer_login_at("100.64.0.10");
    let sign_for = |base: &str, path: &str| {
        let env = mesh.envelope("GET", path, b"", RECEIVER_ID, epoch_secs());
        let mut extra = base.to_owned();
        for (name, value) in crate::peer_identity::headers::encode(&env) {
            extra.push_str(&format!("{name}: {value}\r\n"));
        }
        get(path, &extra)
    };
    // Default Observe mode logs ambiguous links on GET scope=config_sync without refusing.
    let (status, _, _) = peer_wire(&amb_server, &amb_svc, &sign_for(&amb_hdr, PEER_SYNC));
    assert_eq!(status, 200);
    let (_, amb_id) = balance_request(&amb_server, &amb_svc, &get("/v1/peers/identity", &mesh.owner));
    assert!(
        amb_id["recent_failures"].as_array().unwrap().iter().any(|f| {
            f["code"] == "unlinked_peer" && f["mode"] == "observe" && f["path"] == PEER_SYNC
        }),
        "{amb_id}"
    );
    // Switching to Require mode refuses ambiguous links on config_sync and other scopes,
    // while an allowed unlinked tailnet peer still succeeds on scope=local.
    let (st, _) = balance_request(&amb_server, &amb_svc, &json_request("PATCH", "/v1/toggles", &mesh.owner,
        br#"{"peer_verify_mode":"require"}"#));
    assert_eq!(st, 200);
    for path in [PEER_SYNC, "/v1/peers?scope=local"] {
        let (status, _, body) = peer_wire(&amb_server, &amb_svc, &sign_for(&amb_hdr, path));
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!((status, body["error"]["code"].as_str()), (403, Some("unlinked_peer")), "{path}: {body}");
    }
    let (status, _, body) = peer_wire(&amb_server, &amb_svc, &sign_for(&unlinked_hdr, "/v1/peers?scope=local"));
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    let (status, _, body) = peer_wire(&amb_server, &amb_svc, &sign_for(&unlinked_hdr, PEER_SYNC));
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!((status, body["error"]["code"].as_str()), (403, Some("unlinked_peer")), "{body}");
}

#[test]
fn peer_require_closes_remote_and_forwarded_bearer_bypass() {
    let mut mesh = PeerMesh::new();
    mesh.server.web_host.web_ui_index_path = Some(mesh.root.join("index.html"));
    mesh.set_mode("require");

    // (a) Direct loopback Bearer is allowed without signature in Require mode (socket + route_pipeline).
    let local_req = get("/v1/status", &mesh.owner);
    assert_eq!(mesh.send(&local_req), (200, String::new()));
    let toggles = ToggleStore::new(&mesh.root);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let pipe = |raw: &[u8]| route_full(
        raw, &snap,
        RouteServices { toggles: Some(&toggles), web_host: Some(&mesh.server.web_host), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), Utc::now(),
    );
    assert_eq!(pipe(&local_req).status, 200);

    // (b) Direct non-loopback Bearer without signature is rejected with 403 peer_signature_missing.
    let serve_direct = |peer_addr: &str, raw: Vec<u8>| -> (u16, String) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let (server_sock, _) = listener.accept().unwrap();
        let slot = try_acquire_slot(&mesh.server.active_connections, 16).unwrap();
        mesh.server.serve_request(
            dispatch_pool::Request {
                stream: crate::tls::HttpStream::from(server_sock),
                peer: peer_addr.parse().unwrap(),
                secure: false,
                raw,
                conn_slot: slot,
            },
            &snap, Some(&mesh.svc), None, None, None,
        );
        let mut wire = Vec::new();
        client.read_to_end(&mut wire).unwrap();
        let split = wire.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let status: u16 = std::str::from_utf8(&wire[9..12]).unwrap().parse().unwrap();
        let body: Value = serde_json::from_slice(&wire[split..]).unwrap();
        (status, body["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    assert_eq!(
        serve_direct("100.64.0.9:54321", local_req),
        (403, "peer_signature_missing".into())
    );
    // Signed direct non-loopback Bearer succeeds in Require mode.
    let env = mesh.envelope("GET", "/v1/status", b"", RECEIVER_ID, epoch_secs());
    let mut signed_bearer = mesh.owner.clone();
    for (name, value) in crate::peer_identity::headers::encode(&env) {
        signed_bearer.push_str(&format!("{name}: {value}\r\n"));
    }
    assert_eq!(serve_direct("100.64.0.9:54321", get("/v1/status", &signed_bearer)), (200, String::new()));

    // (c) Tailscale-forwarded Bearer without signature is rejected on both socket and route_pipeline paths.
    for hdr in ["X-Forwarded-For: 100.64.0.9\r\n", "Tailscale-User-Login: peer@example.org\r\n"] {
        let forwarded = get("/v1/status", &format!("{}{hdr}", mesh.owner));
        assert_eq!(mesh.send(&forwarded), (403, "peer_signature_missing".into()), "{hdr}");
        let res = pipe(&forwarded);
        let parsed: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!((res.status, parsed["error"]["code"].as_str()), (403, Some("peer_signature_missing")), "{hdr}");
    }

    // Browser cookie session (no Bearer) still works without signature in Require mode.
    let (st, head, _) = peer_wire(&mesh.server, &mesh.svc, &post(
        "/v1/auth/login", "", br#"{"username":"owner","password":"test"}"#,
    ));
    assert_eq!(st, 200);
    let head_str = std::str::from_utf8(&head).unwrap();
    let cookie_pair = head_str.lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split_once(';').unwrap().0;
    let cookie_req = get("/v1/status", &format!("Cookie: {cookie_pair}\r\nTailscale-User-Login: owner@example.org\r\n"));
    assert_eq!(mesh.send(&cookie_req), (200, String::new()));

    // In Observe mode, Tailscale-forwarded Bearer is allowed and recorded as peer_signature_missing.
    mesh.set_mode("observe");
    let forwarded = get("/v1/status", &format!("{}Tailscale-User-Login: peer@example.org\r\n", mesh.owner));
    assert_eq!(mesh.send(&forwarded), (200, String::new()));
    let (_, view) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    assert!(view["recent_failures"].as_array().unwrap().iter().any(|f| {
        f["code"] == "peer_signature_missing" && f["mode"] == "observe" && f["path"] == "/v1/status"
    }), "{view}");
}

#[test]
fn peer_guard_runs_before_estop_and_skips_recording_on_auth_exempt_routes() {
    let mesh = PeerMesh::new();
    let toggles = ToggleStore::new(&mesh.root);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let pipe = |raw: &[u8]| route_full(
        raw, &snap,
        RouteServices { toggles: Some(&toggles), web_host: Some(&mesh.server.web_host), ..Default::default() },
        Some(&bearer()), &T3QuotaConfig::default(), Utc::now(),
    );
    // Record one real authenticated failure first.
    assert_eq!(mesh.send(&get(PEER_SYNC, &mesh.peer)), (200, String::new()));
    let spam = get("/v1/health", "X-Orbis-Peer-Sender: spam.example.org\r\n");
    for _ in 0..40 {
        assert_eq!(pipe(&spam).status, 200);
    }
    mesh.set_mode("require");
    for _ in 0..40 {
        let res = pipe(&spam);
        let body: Value = serde_json::from_slice(&res.body).unwrap();
        assert_eq!((res.status, body["error"]["code"].as_str()), (403, Some("peer_signature_malformed")));
    }
    let (_, view) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    let failures = view["recent_failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "auth-exempt /v1/health must not flush recent_failures: {view}");
    assert_eq!(failures[0]["path"], PEER_SYNC);

    // Activate estop: socket path must run peer_verify::guard before estop_response (matching route_pipeline).
    let (st, estop) = mesh.owner_post("/v1/estop", json!({"reason": "test"}));
    assert_eq!(st, 200, "{estop}");
    let local = post(
        "/v1/dispatch/evaluate",
        &mesh.owner,
        br#"{"task_kind":"implementation","risk_level":"medium"}"#,
    );
    assert_eq!(mesh.send(&local), (503, crate::estop::BLOCKED.into()));
    let forwarded = post(
        "/v1/dispatch/evaluate",
        &format!("{}Tailscale-User-Login: peer@example.org\r\n", mesh.owner),
        br#"{"task_kind":"implementation","risk_level":"medium"}"#,
    );
    assert_eq!(mesh.send(&forwarded), (403, "peer_signature_missing".into()));
}

#[test]
fn peer_verify_is_remote_or_forwarded_covers_non_loopback_host() {
    let check = |loopback: bool, raw: &str| {
        let head = parse_head(raw.as_bytes()).unwrap();
        peer_verify::is_remote_or_forwarded(loopback, &head, raw.as_bytes())
    };
    for host in ["127.0.0.1:39180", "localhost", "[::1]:8444"] {
        let req = format!("GET /v1/status HTTP/1.1\r\nHost: {host}\r\n\r\n");
        assert!(!check(true, &req), "strict loopback {host}");
        assert!(check(false, &req), "non-loopback source {host}");
    }
    for req in [
        "GET /v1/status HTTP/1.1\r\nHost: box.tail1234.ts.net:8444\r\n\r\n",
        "GET /v1/status HTTP/1.1\r\nHost: 100.64.0.1:8444\r\n\r\n",
        "GET /v1/status HTTP/1.0\r\n\r\n",
        "GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1:39180\r\nX-Forwarded-For: 100.64.0.9\r\n\r\n",
        "GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1:39180\r\nTailscale-User-Login: a@b\r\n\r\n",
    ] {
        assert!(check(true, req), "must treat as remote/forwarded: {req}");
    }
    // End-to-end: TCP forwarder with non-loopback Host cannot bypass Require mode.
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let toggles = ToggleStore::new(&mesh.root);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let tcp_fwd = format!(
        "GET /v1/status HTTP/1.1\r\nHost: box.tail1234.ts.net:8444\r\n{}\r\n",
        mesh.owner
    );
    assert_eq!(mesh.send(tcp_fwd.as_bytes()), (403, "peer_signature_missing".into()));
    let piped = route_full(
        tcp_fwd.as_bytes(),
        &snap,
        RouteServices { toggles: Some(&toggles), web_host: Some(&mesh.server.web_host), ..Default::default() },
        Some(&bearer()),
        &T3QuotaConfig::default(),
        Utc::now(),
    );
    let parsed: Value = serde_json::from_slice(&piped.body).unwrap();
    assert_eq!((piped.status, parsed["error"]["code"].as_str()), (403, Some("peer_signature_missing")));
}

#[test]
fn peer_require_blocks_unsigned_remote_bearer_on_pairing_routes() {
    let mesh = PeerMesh::new();
    mesh.set_mode("require");
    let toggles = ToggleStore::new(&mesh.root);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let pipe = |raw: &[u8]| {
        let res = route_full(
            raw,
            &snap,
            RouteServices { toggles: Some(&toggles), web_host: Some(&mesh.server.web_host), ..Default::default() },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        let parsed: Value = serde_json::from_slice(&res.body).unwrap();
        (res.status, parsed["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    let (st, grant) = mesh.owner_post("/v1/pairing/begin", json!({"origin":"https://app.example.com"}));
    assert_eq!(st, 200, "{grant}");
    let approve_body = json!({"grant_id": grant["grant_id"]}).to_string();
    let disconnect_body = json!({"session_id": "missing"}).to_string();

    let fwd_hdr = format!("{}Tailscale-User-Login: peer@example.org\r\n", mesh.owner);
    let cases = [
        get("/v1/pairing/sessions", &fwd_hdr),
        post("/v1/pairing/approve", &fwd_hdr, approve_body.as_bytes()),
        post("/v1/pairing/disconnect", &fwd_hdr, disconnect_body.as_bytes()),
        format!(
            "GET /v1/pairing/sessions HTTP/1.1\r\nHost: box.tail1234.ts.net:8444\r\n{}\r\n",
            mesh.owner
        )
        .into_bytes(),
    ];
    for raw in &cases {
        assert_eq!(mesh.send(raw), (403, "peer_signature_missing".into()));
        assert_eq!(pipe(raw), (403, "peer_signature_missing".into()));
    }
    let failures = peer_verify::recent_failures(&mesh.root);
    for path in ["/v1/pairing/sessions", "/v1/pairing/approve", "/v1/pairing/disconnect"] {
        assert!(
            failures.iter().any(|f| f.code == "peer_signature_missing" && f.path == path),
            "missing recorded pairing failure for {path}: {failures:?}"
        );
    }
    // Loopback unsigned bearer and signed forwarded bearer still work on /v1/pairing/sessions.
    assert_eq!(mesh.send(&get("/v1/pairing/sessions", &mesh.owner)).0, 200);
    let env = mesh.envelope("GET", "/v1/pairing/sessions", b"", RECEIVER_ID, epoch_secs());
    let mut signed = fwd_hdr;
    for (name, value) in crate::peer_identity::headers::encode(&env) {
        signed.push_str(&format!("{name}: {value}\r\n"));
    }
    assert_eq!(mesh.send(&get("/v1/pairing/sessions", &signed)).0, 200);
}

#[test]
fn peer_require_exempts_cookie_with_scoped_browser_bearer_only() {
    let mut mesh = PeerMesh::new();
    mesh.server.web_host.web_ui_index_path = Some(mesh.root.join("index.html"));
    let fw_dir = mesh.root.join(".fleet-watch");
    std::fs::create_dir_all(&fw_dir).unwrap();
    std::fs::write(fw_dir.join("SHARED_AGENT_RULES.md"), "# Rules\n").unwrap();
    let mut live = crate::live_routes::LiveServices::default();
    live.fw_dir = Some(fw_dir);
    mesh.server.live_services = Some(live.clone());
    mesh.server.rag_policy = Some(RagPolicyStore::new(&mesh.root));
    mesh.set_mode("require");

    let (st, head, _) = peer_wire(&mesh.server, &mesh.svc, &post(
        "/v1/auth/login", "", br#"{"username":"owner","password":"test"}"#,
    ));
    assert_eq!(st, 200);
    let cookie = std::str::from_utf8(&head)
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Set-Cookie: "))
        .unwrap()
        .split_once(';')
        .unwrap()
        .0
        .to_owned();

    let toggles = ToggleStore::new(&mesh.root);
    let rag_policy = RagPolicyStore::new(&mesh.root);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let pipe = |raw: &[u8]| {
        let res = route_full(
            raw,
            &snap,
            RouteServices {
                toggles: Some(&toggles),
                rag_policy: Some(&rag_policy),
                web_host: Some(&mesh.server.web_host),
                live_services: Some(&live),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            Utc::now(),
        );
        let parsed: Value = serde_json::from_slice(&res.body).unwrap_or(Value::Null);
        (res.status, parsed["error"]["code"].as_str().unwrap_or_default().to_owned())
    };
    let tok = bearer();
    let fwd = "Tailscale-User-Login: owner@example.org\r\n";
    let file_hdr = format!(
        "Cookie: {cookie}\r\nAuthorization: Bearer {}\r\n{fwd}",
        file_session(&tok)
    );
    let llm_hdr = format!(
        "Cookie: {cookie}\r\nOrigin: http://127.0.0.1:7777\r\nAuthorization: Bearer {}\r\n{fwd}",
        local_llm_browser_bearer(&tok)
    );
    let primary_only = format!("{}{fwd}", mesh.owner);
    let cookie_and_primary = format!(
        "Cookie: {cookie}\r\nOrigin: http://127.0.0.1:7777\r\n{}{fwd}",
        mesh.owner
    );

    let ok_cases = [
        get("/v1/file-policy", &file_hdr),
        get("/v1/agent-rules", &file_hdr),
        json_request("PUT", "/v1/local-llm/config", &llm_hdr, b"{}"),
    ];
    for raw in &ok_cases {
        assert_eq!(mesh.send(raw).0, 200, "socket scoped bearer failed");
        assert_eq!(pipe(raw).0, 200, "pipeline scoped bearer failed");
    }
    let denied_cases = [
        get("/v1/file-policy", &primary_only),
        get("/v1/file-policy", &cookie_and_primary),
        get("/v1/agent-rules", &primary_only),
        get("/v1/agent-rules", &cookie_and_primary),
        json_request("PUT", "/v1/local-llm/config", &primary_only, b"{}"),
        json_request("PUT", "/v1/local-llm/config", &cookie_and_primary, b"{}"),
    ];
    for raw in &denied_cases {
        assert_eq!(mesh.send(raw), (403, "peer_signature_missing".into()));
        assert_eq!(pipe(raw), (403, "peer_signature_missing".into()));
    }
}

#[test]
fn peer_recent_failures_are_isolated_per_root() {
    let root_a = crate::storage::tests::temp_root("fw-recent-a");
    let root_b = crate::storage::tests::temp_root("fw-recent-b");
    let mode = fw_contract::peer_identity::PeerVerifyMode::Observe;
    peer_verify::record_external_failure(
        &root_a, 1, "peer_signature_missing", "a".into(), "GET", "/v1/a", mode,
    );
    for i in 0..40u64 {
        peer_verify::record_external_failure(
            &root_b, i + 1, "peer_signature_missing", "b".into(), "GET", "/v1/b", mode,
        );
    }
    let a = peer_verify::recent_failures(&root_a);
    let b = peer_verify::recent_failures(&root_b);
    assert_eq!(a.len(), 1);
    assert_eq!(a[0].path, "/v1/a");
    assert_eq!(b.len(), 32);
    assert_eq!(b[0].at_secs, 9);
    assert_eq!(b[31].at_secs, 40);
}

#[test]
fn verified_peer_local_media_streams_bounded_blocks() {
    let mut mesh = PeerMesh::new();
    mesh.set_mode("require");
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("repo", mesh.root.clone());
    mesh.server.workspace_roots = Some(roots);
    let mut data = b"ID3".to_vec();
    data.resize(65536 + 37, 42);
    std::fs::write(mesh.root.join("clip.mp3"), &data).unwrap();
    let path = "/v1/media/local?path=clip.mp3";
    let envelope = mesh.envelope("GET", path, &[], RECEIVER_ID, epoch_secs());
    let mut headers = mesh.owner.clone();
    for (name, value) in crate::peer_identity::headers::encode(&envelope) {
        headers.push_str(&format!("{name}: {value}\r\n"));
    }
    let raw = get(path, &headers);
    stream_io::MEDIA_BLOCKS.with_borrow_mut(Vec::clear);
    let (status, _, body) = peer_wire(&mesh.server, &mesh.svc, &raw);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&body));
    assert_eq!(body, data);
    stream_io::MEDIA_BLOCKS.with_borrow(|sizes| assert_eq!(sizes, &[65536, 37]));
}
