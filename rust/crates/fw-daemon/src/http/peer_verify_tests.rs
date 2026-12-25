// Included in `http::tests`, after `peer_config_sync_tests.rs`.

const PEER_SYNC: &str = "/v1/peers?scope=config_sync";
const RECEIVER_ID: &str = "receiver.example.org";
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
    let snap = Snapshot { status: &live_delegate_status(), providers: &providers() };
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
