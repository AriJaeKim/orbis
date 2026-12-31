#[test]
fn peer_reconcile_requires_verified_link_explicit_sharing_and_bound_project() {
    check_reconciliation_route(crate::peer_identity::config::RECONCILE);
}

#[test]
fn peers_reconcile_alias_requires_verified_link_and_exact_signature_target() {
    check_reconciliation_route("/v1/peers/reconcile");
}

fn check_reconciliation_route(path: &'static str) {
    let mesh = PeerMesh::new();
    let toggles = ToggleStore::new(&mesh.root);
    crate::storage::atomic_private(&mesh.root.join("projects.json"), json!([
        {"id":"shared","name":"Library","repoTag":"books"},
        {"id":"private","name":"Private","repoTag":"private"}
    ]).to_string().as_bytes()).unwrap();
    let set = |settings: Value| toggles.apply_patch(
        &serde_json::from_value(json!({"fleet_sharing":settings})).unwrap(), 1).unwrap();
    set(json!({"shared_project_ids":["shared"]}));
    use sha2::{Digest, Sha256};
    let (_, identity) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
    let public = fw_core::peer_envelope::decode_hex_exact::<32>(
        identity["identity"]["public_key_hex"].as_str().unwrap()).unwrap();
    crate::peer_identity::trust::PeerTrustStore::pin_peer(
        &mesh.sender_root, RECEIVER_ID, None, public, None, epoch_secs()).unwrap();
    let mut local = crate::peer_reconcile::Replica::default();
    let before = local.fingerprint();
    let mut ledger = crate::backlog::Ledger::open(&mesh.root).unwrap();
    let dense = path != crate::peer_identity::config::RECONCILE;
    for index in 0..if dense { 24 } else { 1 } {
        let item = crate::backlog::Entry {
            repo: "books".into(), title: format!("task {index}"), ..Default::default()
        };
        ledger.upsert(&item).unwrap();
    }
    let mut rounds = 0;
    local.reconcile(|frame| {
        let body = |project: &str| [&Sha256::digest(project)[..], frame].concat();
        let signed = |bytes: &[u8]| mesh.headers(&mesh.envelope("POST", path, bytes, RECEIVER_ID, epoch_secs()));
        let shared = body("shared");
        rounds += 1;
        if rounds == 1 {
            let send = |bytes: &[u8]| mesh.send(&post(path, &signed(bytes), bytes)).0;
            assert_eq!(mesh.send(&post(path, "", &shared)).0, 401);
            assert_eq!(send(&shared), 403);
            set(json!({"peers":{(SENDER_ID):{"services":true}}}));
            assert_eq!(mesh.send(&post(path, &mesh.peer, &shared)).0, 403);
            assert_eq!(mesh.send(&post(path, &signed(&body("private")), &shared)).0, 403);
            assert_eq!(send(&body("private")), 403);
            assert_eq!(send(&body("")), 403);
            if dense {
                let wrong = mesh.headers(&mesh.envelope("POST", crate::peer_identity::config::RECONCILE,
                    &shared, RECEIVER_ID, epoch_secs()));
                assert_eq!(mesh.send(&post(path, &wrong, &shared)).0, 403);
            }
        }
        let headers = signed(&shared);
        let mut request = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{headers}\
            Content-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n", shared.len()).into_bytes();
        request.extend(shared);
        let (status, head, bytes) = peer_wire(&mesh.server, &mesh.svc, &request);
        assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
        crate::peer_identity::config::verify_for(crate::peer_identity::config::RECONCILE, &mesh.sender_root, RECEIVER_ID,
            &head, &bytes, epoch_secs()).unwrap();
        Ok(bytes.strip_prefix(&Sha256::digest("shared")[..]).unwrap().to_vec())
    }).unwrap();
    assert_ne!(before, local.fingerprint());
    assert_eq!(local.reconciled_toggles(), [Some(1), Some(1)]);
    if dense {
        assert!((2..128).contains(&rounds));
    }
}
