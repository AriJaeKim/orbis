use super::*;
use crate::workload_balancer::PeerConfig;

fn test_endpoint() -> PeerEndpoint {
    PeerEndpoint {
        session: None,
        name: "mac-mini.tail1234.ts.net".into(),
        ip: "100.64.0.12".into(),
        config: PeerConfig { port: 8444 },
    }
}

#[test]
fn only_full_receipts_allow_failover_without_lookup() {
    let endpoint = test_endpoint();
    let denial = |code: &str| Some((503, json!({"error":{"code":code}}).to_string().into_bytes()));
    let full = dispatch_outcome(denial("idempotency_receipts_full"), &endpoint, "id", || panic!());
    assert!(matches!(full, Attempt::RejectedUnavailable(_)));
    let unavailable = dispatch_outcome(denial("idempotency_receipts_unavailable"), &endpoint, "id", || {
        dispatch_error(502, "peer_dispatch_outcome_unknown", &endpoint, "id")
    });
    assert!(matches!(unavailable, Attempt::Final(response) if response.status == 502));
}

#[test]
fn ambiguous_502_reconciles_only_the_same_worker_and_parent() {
    let endpoint = test_endpoint();
    let reads = std::cell::Cell::new(0);
    let lookup = |parent| {
        reads.set(reads.get()+1);
        let data = json!({"schema_version":SCHEMA_VERSION,
            "delegate":{"id":"child","parent_thread_id":"parent"}});
        lookup_response(Some((200,data.to_string().into_bytes())),&endpoint,"child",parent)
    };
    let response = reconcile_dispatch(Some((502,vec![])), &endpoint,"child",||lookup("parent"));
    assert_eq!(response.status,200);
    assert_eq!(reads.get(),1);
    assert_eq!(reconcile_dispatch(None,&endpoint,"child",||lookup("wrong")).status,502);
    assert_eq!(reconcile_dispatch(Some((403,vec![])),&endpoint,"child",||panic!()).status,403);
}

#[test]
fn response_framing_and_bounds() {
    let read = |bytes: &[u8]| read_response(bytes).map(|(status, body, _)| (status, body));
    assert_eq!(
        read(b"HTTP/1.0 201 Created\r\nContent-Length: 2\r\n\r\n{}"),
        Ok((201, b"{}".to_vec()))
    );
    let oversized = [
        b"HTTP/1.0 200 OK\r\n\r\n".as_slice(),
        &vec![0; MAX_PEER_RESPONSE_BYTES + 1],
    ]
    .concat();
    for invalid in [
        b"HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\n{}".as_slice(),
        b"HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}",
        b"HTTP/1.0 200",
        b"not http\r\n\r\n",
        &oversized,
    ] {
        assert_eq!(read(invalid), Err(Failure::Refused));
    }
}

#[test]
fn peer_config_reply_without_a_signature_is_refused_only_in_require_mode() {
    let root = crate::storage::tests::temp_root("fw-peer-reply");
    let store = crate::toggles::ToggleStore::new(&root);
    let head = b"HTTP/1.1 200 OK\r\n\r\n";
    let check = || check_config_reply(&store, "main.example.org", head, b"{}");
    // Without a host identity in observe mode, unsigned replies are skipped without noise.
    assert_eq!(check(), Ok(()));
    assert!(crate::http::peer_verify::recent_failures(&root).is_empty());

    // With a host identity in observe mode, unsigned replies are allowed and recorded in recent_failures.
    crate::peer_identity::keys::HostKeyStore::load_or_create(
        &root, "worker.example.org", chrono::Utc::now().timestamp() as u64,
    ).unwrap();
    assert_eq!(check(), Ok(()));
    let recorded = crate::http::peer_verify::recent_failures(&root);
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].code, "peer_signature_missing");
    assert_eq!(recorded[0].mode, fw_contract::peer_identity::PeerVerifyMode::Observe);
    assert_eq!(recorded[0].method, "REPLY");
    assert_eq!(recorded[0].path, crate::peer_identity::config::TARGET);

    // In require mode, unsigned replies are refused and also recorded.
    let patch = serde_json::from_value(serde_json::json!({"peer_verify_mode":"require"})).unwrap();
    store.apply_patch(&patch, chrono::Utc::now().timestamp_millis()).unwrap();
    assert_eq!(check(), Err(Failure::Refused));
    let recorded = crate::http::peer_verify::recent_failures(&root);
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[1].mode, fw_contract::peer_identity::PeerVerifyMode::Require);
}

#[test]
fn config_sync_304_is_refused_and_if_none_match_suppressed_in_require_mode() {
    let root = crate::storage::tests::temp_root("fw-config-sync-require-304");
    let store = crate::toggles::ToggleStore::new(&root);
    let tag = Some("\"abc123\"");
    assert_eq!(effective_config_sync_inm(&store, false, tag), Ok(tag));
    assert!(matches!(
        classify_config_sync_fetch(&store, false, 304, Vec::new(), Some("\"abc123\"".into())),
        Ok(ConfigSyncFetch::NotModified { .. })
    ));

    let patch = serde_json::from_value(json!({"peer_verify_mode": "require"})).unwrap();
    store.apply_patch(&patch, chrono::Utc::now().timestamp_millis()).unwrap();
    assert_eq!(effective_config_sync_inm(&store, false, tag), Ok(None));
    assert!(matches!(
        classify_config_sync_fetch(&store, false, 304, Vec::new(), Some("\"abc123\"".into())),
        Err(Failure::Refused)
    ));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn only_a_missing_peer_counts_as_unreachable() {
    use std::io::{Error, ErrorKind, Read};
    struct Broken(ErrorKind);
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(self.0.into())
        }
    }
    for kind in [ErrorKind::TimedOut, ErrorKind::WouldBlock, ErrorKind::ConnectionReset] {
        assert_eq!(read_response(Broken(kind)), Err(Failure::Unreachable));
    }
    assert_eq!(read_response(b"".as_slice()), Err(Failure::Unreachable));
    assert_eq!(Failure::from(Error::from(ErrorKind::InvalidData)), Failure::Refused);
    assert_eq!(Failure::from(Error::from(ErrorKind::ConnectionRefused)), Failure::Unreachable);

    let own = crate::http::error(502, "upstream_failed").body;
    for status in [502, 504] {
        for gateway in [&b""[..], b"Bad Gateway", b"{}", br#"{"error":"bad gateway"}"#] {
            assert_eq!(config_sync_reply(status, gateway.to_vec()), Err(Failure::Unreachable));
        }
        assert_eq!(config_sync_reply(status, own.clone()), Err(Failure::Refused));
    }
    for status in [301, 401, 403, 404, 409, 500, 503] {
        assert_eq!(config_sync_reply(status, Vec::new()), Err(Failure::Refused));
    }
    assert_eq!(config_sync_reply(200, b"{}".to_vec()), Ok(b"{}".to_vec()));
}

#[test]
fn parse_probe_response_validates_status_schema_and_capabilities() {
    let valid = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "capacity": {
            "ram_pct": 42.5,
            "cpu_pct": 18.0,
            "active_heavy_jobs": 1,
            "capabilities": ["provider:claude", "os:macos"]
        }
    }))
    .expect("serialize");
    let cap = parse_probe_response(200, &valid).expect("valid capacity");
    assert_eq!(cap.active_heavy_jobs, Some(1));
    assert!(parse_probe_response(503, &valid).is_none());

    let wrong_schema = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION + 1,
        "capacity": {
            "ram_pct": 42.5,
            "cpu_pct": 18.0,
            "active_heavy_jobs": 1,
            "capabilities": ["provider:claude"]
        }
    }))
    .expect("serialize");
    assert!(parse_probe_response(200, &wrong_schema).is_none());

    let bad_cap = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "capacity": {
            "ram_pct": 42.5,
            "cpu_pct": 18.0,
            "active_heavy_jobs": 1,
            "capabilities": ["bad cap with spaces"]
        }
    }))
    .expect("serialize");
    assert!(parse_probe_response(200, &bad_cap).is_none());
}

#[test]
fn map_dispatch_response_handles_created_rejected_and_ambiguous_outcomes() {
    let endpoint = test_endpoint();
    let created_body = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "delegate": { "id": "del-123" }
    }))
    .expect("serialize");
    let ok = map_dispatch_response(Some((201, created_body)), &endpoint, "del-123");
    assert_eq!(ok.status, 201);
    let ok_json: Value = serde_json::from_slice(&ok.body).expect("json");
    assert_eq!(ok_json["target_node"], endpoint.name);
    assert_eq!(ok_json["delegate"]["host_name"], endpoint.name.split('.').next().unwrap());
    assert_eq!(ok_json["routing_reason"], "prefer_mesh_peer");

    let mismatched_id = serde_json::to_vec(&json!({
        "schema_version": SCHEMA_VERSION,
        "delegate": { "id": "del-other" }
    }))
    .expect("serialize");
    let mismatch = map_dispatch_response(Some((201, mismatched_id)), &endpoint, "del-123");
    assert_eq!(mismatch.status, 502);
    let mismatch_json: Value = serde_json::from_slice(&mismatch.body).expect("json");
    assert_eq!(
        mismatch_json["error"]["code"],
        "peer_dispatch_outcome_unknown"
    );

    let rejected = map_dispatch_response(Some((409, b"{}".to_vec())), &endpoint, "del-123");
    assert_eq!(rejected.status, 409);
    let rejected_json: Value = serde_json::from_slice(&rejected.body).expect("json");
    assert_eq!(rejected_json["error"]["code"], "peer_dispatch_rejected");

    let unknown = map_dispatch_response(Some((500, b"boom".to_vec())), &endpoint, "del-123");
    assert_eq!(unknown.status, 502);
    let unknown_json: Value = serde_json::from_slice(&unknown.body).expect("json");
    assert_eq!(
        unknown_json["error"]["code"],
        "peer_dispatch_outcome_unknown"
    );

    let transport_err = map_dispatch_response(None, &endpoint, "del-123");
    assert_eq!(transport_err.status, 502);
}
