use super::*;

#[test]
fn transfer_runtime_ceiling_is_forbidden() {
    assert_eq!(transfer_error(crate::estop::BLOCKED).status, 503);
    let response = transfer_error("t3_runtime_restricted");
    assert_eq!(response.status, 403);
    assert!(String::from_utf8_lossy(&response.body).contains("t3_runtime_restricted"));
    assert_eq!(transfer_error("t3_resume_fenced").status, 409);
}

#[test]
fn inbound_peers_require_known_machine_and_apply_service_overrides() {
    let ip = "100.64.1.2".parse().unwrap();
    let node: crate::live_routes::FleetPeer = serde_json::from_value(json!({
        "host":"worker", "hostname":"worker", "dns_name":"worker.example.ts.net",
        "os":"linux", "online":true, "tailscale_ips":["100.64.1.2"], "is_self":false
    })).unwrap();
    let nodes = [node];
    let mut sharing = crate::toggles::FleetSharingConfig::default();
    assert!(!machine_allowed(&sharing, ip, &[], &[], false));
    assert!(machine_allowed(&sharing, ip, &nodes, &[], false));
    sharing.schedules = false;
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], true));
    sharing.peers.entry("worker.example.ts.net".into()).or_default().schedules = Some(true);
    assert!(machine_allowed(&sharing, ip, &nodes, &[], true));
    sharing.peers.entry("worker.example.ts.net".into()).or_default().services = Some(false);
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], false));
    assert!(!machine_allowed(&sharing, ip, &[], &["worker.example.ts.net".into()], false));
    sharing.services = false;
    sharing.peers.clear();
    assert!(!machine_allowed(&sharing, ip, &nodes, &[], false));
    sharing.peers.entry("worker".into()).or_default().services = Some(true);
    assert!(machine_allowed(&sharing, ip, &nodes, &[], false));
}

#[test]
fn peer_identity_get_peers_view_is_public_only_and_handles_absent_and_present() {
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).expect("random suffix");
    let dir = std::env::temp_dir().join(format!("orbis-http-peers-id-{}", hex::encode(suffix)));
    std::fs::create_dir_all(&dir).expect("create temp dir");

    // Absent key returns None cleanly (serialized as null) without creating a key file.
    let absent = crate::peer_identity::keys::HostKeyStore::load_public_view_cached(&dir);
    assert!(absent.is_none());
    assert!(!dir.join("peer_identity").join("host_key.json").exists());

    // After creating a host key, the cached public view updates immediately and never leaks seeds.
    let created = crate::peer_identity::keys::HostKeyStore::load_or_create(&dir, "host-a", 1_760_000_000)
        .expect("create host key");
    let present = crate::peer_identity::keys::HostKeyStore::load_public_view_cached(&dir)
        .expect("cached view present");
    assert_eq!(present.peer_id, "host-a");
    assert_eq!(present.active_key_id, created.key_id());
    let payload = json!({"schema_version": SCHEMA_VERSION, "peer_identity": present}).to_string();
    assert!(payload.contains(&present.public_key_hex));
    assert!(!payload.contains("seed"));
    assert!(!payload.contains("private"));

    let _ = std::fs::remove_dir_all(&dir);
}
