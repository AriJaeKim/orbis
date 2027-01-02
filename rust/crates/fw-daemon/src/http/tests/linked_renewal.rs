const RENEWAL: &[u8] = br#"{"scope":"peer_renew"}"#;

/// A session that a linked computer opened `age` seconds ago and has not used since.
fn aged_peer_session(root: &std::path::Path, age: u64) -> String {
    let then = epoch_secs() - age;
    let environment = RuntimeEnvironment::Production;
    match crate::auth_store::issue(root, environment, "127.0.0.1", then, "owner", "test", None).unwrap() {
        crate::auth_store::AuthResult::Granted(id) => id,
        _ => panic!("peer login refused"),
    }
}

#[test]
fn linked_computer_renews_after_long_absence_and_stops_when_revoked_over_tls() {
    use crate::{peer_identity::trust::PeerTrustStore, tailnet_dispatch};
    use crate::workload_balancer::{PeerConfig, PeerEndpoint, WorkloadBalancer};
    const MINUTE: u64 = 60;
    const HOUR: u64 = 60 * MINUTE;
    let mut mesh = PeerMesh::new();
    let (port, client) = listen_tls(&mut mesh.server);
    let server = Arc::new(mesh.server);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let _dispatch = server.start_dispatch(&snap, Some(mesh.svc), None, None).unwrap();
    tailnet_dispatch::TEST_CLIENT.set(Some(client));
    tailnet_dispatch::TEST_CLIENT_KEEP.set(true);

    let store = ToggleStore::new(&mesh.sender_root);
    let link = |age| {
        let id = aged_peer_session(&mesh.root, age);
        let endpoint = PeerEndpoint {
            name: RECEIVER_ID.into(), ip: "127.0.0.1".into(), config: PeerConfig { port },
            session: Some(Arc::new(BearerToken::new(&id).unwrap())),
        };
        let balancer = WorkloadBalancer::new(mesh.sender_root.clone());
        balancer.simulated_endpoint(endpoint.clone());
        (endpoint, balancer)
    };
    // The peer has no such run, so 404 proves an accepted session.
    let ask = |balancer: &WorkloadBalancer| {
        let refused = balancer.remote_status(RECEIVER_ID, "absent-run").unwrap_err();
        let body: Value = serde_json::from_slice(&refused.body).unwrap();
        (refused.status, body["error"]["code"].as_str().unwrap().to_owned())
    };
    let signed_out = |balancer: &WorkloadBalancer| {
        let views = balancer.views();
        views.iter().find(|v| v["node_id"] == RECEIVER_ID).unwrap()["status"] == "login_required"
    };

    for age in [31 * MINUTE, 13 * HOUR] {
        let (endpoint, balancer) = link(age);
        assert_eq!(ask(&balancer), (404, "unknown_delegate".into()), "{age}");
        assert!(!signed_out(&balancer));
        let mut checks = 0;
        let report = tailnet_dispatch::request::<()>(&store, &endpoint, "/v1/peers?scope=local", None, || {
            checks += 1;
            Some(())
        }).unwrap();
        assert_eq!((report.0, checks), (200, 1), "the renewed session is live again");
    }

    // A temporary fault on the peer keeps the link.
    let (_, balancer) = link(13 * HOUR);
    let trust = mesh.root.join("peer_identity").join("trust_store.json");
    let good = std::fs::read(&trust).unwrap();
    std::fs::write(&trust, b"{").unwrap();
    assert_eq!(ask(&balancer), (503, "peer_unavailable".into()));
    assert!(!signed_out(&balancer));
    std::fs::write(&trust, good).unwrap();
    assert_eq!(ask(&balancer), (404, "unknown_delegate".into()));

    // A revoked computer is refused, and its link needs a new login.
    let (_, balancer) = link(13 * HOUR);
    PeerTrustStore::revoke_peer(&mesh.root, SENDER_ID, epoch_secs()).unwrap();
    assert_eq!(ask(&balancer), (401, "peer_login_required".into()));
    assert!(signed_out(&balancer));
    tailnet_dispatch::TEST_CLIENT_KEEP.set(false);
    tailnet_dispatch::TEST_CLIENT.set(None);
}

#[test]
fn linked_renewal_needs_a_pinned_signature_and_ends_with_revocation() {
    let mut mesh = PeerMesh::new();
    let id = aged_peer_session(&mesh.root, 13 * 60 * 60);
    mesh.peer = auth(&format!("Peer {id}"));
    let probe = get(PEER_SYNC, &mesh.peer);
    let renew = |mesh: &PeerMesh, body: &[u8]| {
        let signed = mesh.envelope("POST", "/v1/auth/login", RENEWAL, RECEIVER_ID, epoch_secs());
        post("/v1/auth/login", &mesh.headers(&signed), body)
    };
    let denied = (401, "peer_renewal_denied".to_owned());
    assert_eq!(mesh.send(&post("/v1/auth/login", &mesh.peer, RENEWAL)), denied, "unsigned");
    let mut incompatible = mesh.envelope("POST", "/v1/auth/login", RENEWAL, RECEIVER_ID, epoch_secs());
    incompatible.signature[0] ^= 1;
    assert_eq!(mesh.send(&post("/v1/auth/login", &mesh.headers(&incompatible), RENEWAL)),
        (503, "peer_renewal_unavailable".into()));
    let spaced = br#"{"scope": "peer_renew"}"#;
    assert_eq!(mesh.send(&renew(&mesh, spaced)), denied, "signature of another body");
    let extra = br#"{"scope":"peer_renew","username":"owner"}"#;
    assert_eq!(mesh.send(&renew(&mesh, extra)).0, 400);
    let cookie = format!("{}Cookie: a=b\r\n", mesh.peer);
    assert_eq!(mesh.send(&post("/v1/auth/login", &cookie, RENEWAL)), (400, "invalid_login".into()));
    assert_eq!(mesh.send(&probe).0, 401, "no refused renewal opened the session");

    let raw = renew(&mesh, RENEWAL);
    assert_eq!(mesh.send(&raw), (200, String::new()));
    assert_eq!(mesh.send(&probe).0, 200);
    assert_eq!(mesh.send(&raw), (503, "peer_renewal_unavailable".into()), "a copy is not renewed twice");

    let (status, _) = mesh.owner_post("/v1/peers/identity/revoke", json!({"peer_id":SENDER_ID}));
    assert_eq!(status, 200);
    assert_eq!(mesh.send(&probe).0, 401, "revocation ends the running session");
    assert_eq!(mesh.send(&renew(&mesh, RENEWAL)), denied);
}

#[test]
fn a_401_after_a_renewal_keeps_the_link_and_reconcile_renews_over_tls() {
    use crate::{peer_identity::trust::PeerTrustStore, tailnet_dispatch};
    use crate::workload_balancer::{PeerConfig, PeerEndpoint};
    use sha2::{Digest, Sha256};
    const EXPIRED: u64 = 13 * 60 * 60;
    let mut mesh = PeerMesh::new();
    let (_, identity) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    let public = fw_core::peer_envelope::decode_hex_exact::<32>(
        identity["identity"]["public_key_hex"].as_str().unwrap()).unwrap();
    PeerTrustStore::pin_peer(&mesh.sender_root, RECEIVER_ID, None, public, None, epoch_secs()).unwrap();
    crate::storage::atomic_private(&mesh.root.join("projects.json"),
        br#"[{"id":"shared","name":"Library","repoTag":"books"}]"#).unwrap();
    ToggleStore::new(&mesh.root).apply_patch(&serde_json::from_value(json!({"fleet_sharing":{
        "shared_project_ids":["shared"], "peers":{(SENDER_ID):{"services":true}}}})).unwrap(), 1).unwrap();
    let (port, client) = listen_tls(&mut mesh.server);
    let server = Arc::new(mesh.server);
    let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
    let _dispatch = server.start_dispatch(&snap, Some(mesh.svc), None, None).unwrap();
    tailnet_dispatch::TEST_CLIENT.set(Some(client));
    tailnet_dispatch::TEST_CLIENT_KEEP.set(true);
    let store = ToggleStore::new(&mesh.sender_root);
    let expired = || PeerEndpoint {
        name: RECEIVER_ID.into(), ip: "127.0.0.1".into(), config: PeerConfig { port },
        session: Some(Arc::new(BearerToken::new(&aged_peer_session(&mesh.root, EXPIRED)).unwrap())),
    };

    // The first request on this session is a reconcile. Nothing else renewed it before.
    let mut local = crate::peer_reconcile::Replica::default();
    local.reconcile(|frame| {
        let tag = Sha256::digest("shared");
        let reply = tailnet_dispatch::reconcile(&store, &expired(), [&tag[..], frame].concat())
            .expect("an expired session renews");
        Ok(reply.strip_prefix(&tag[..]).unwrap().to_vec())
    }).unwrap();

    // The renewal succeeds, then the session is gone again before the repeat arrives.
    let endpoint = expired();
    let mut sends = 0;
    let mut ask = || tailnet_dispatch::request::<()>(&store, &endpoint, "/v1/peers?scope=local", None, || {
        sends += 1;
        if sends == 2 {
            assert!(crate::auth_store::revoke_peer(&mesh.root, SENDER_ID).unwrap() > 0);
        }
        Some(())
    });
    // The balancer signs a link out only on `Some((401, _))`.
    assert!(ask().is_none(), "an unexplained 401 after a renewal is not a refusal");
    assert_eq!(ask().unwrap().0, 401, "the peer now refuses to renew");
    assert_eq!(sends, 3);
    tailnet_dispatch::TEST_CLIENT_KEEP.set(false);
    tailnet_dispatch::TEST_CLIENT.set(None);
}
