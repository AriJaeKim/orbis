    /// The owner sets roles. A linked peer may only read or push a snapshot.
    #[test]
    fn peer_config_sync_requires_a_peer_session_from_the_selected_main() {
        let (root, svc, _) = session_harness();
        let svc = Arc::new(svc);
        crate::auth_store::init(&root, "owner", "test").unwrap();
        let b = Arc::new(crate::workload_balancer::WorkloadBalancer::new(root.clone()));
        b.simulated_refused_link();
        b.config_sync.simulate_offline();
        let mut server = LoopbackServer::bind(0, Some(bearer())).unwrap();
        server.workload_balancer = Some(b);
        server.web_host.core_dir = Some(root.clone());
        server.toggles = Some(ToggleStore::new(&root));
        let send = |raw: &[u8]| balance_request(&server, &svc, raw);
        let owner = auth(&format!("Bearer {TOKEN}"));
        let path = "/v1/peers?scope=config_sync";

        assert_eq!(send(&get(path, "")).0, 401);
        assert_eq!(send(&get(path, &owner)).0, 403);
        let (_, login) = send(&post("/v1/auth/login", "",
            br#"{"username":"owner","password":"test","scope":"peer"}"#));
        let peer = auth(&format!("Peer {}", login["peer_session"].as_str().unwrap()));
        let (status, wire) = send(&get(path, &peer));
        assert_eq!((status, &wire["role"], &wire["snapshot"]), (200, &json!("worker"), &Value::Null));

        let toggles = ToggleStore::new(&root).load().unwrap();
        let mut config = json!(crate::toggles::SyncableConfigSnapshot::project(&toggles));
        config["pace_models"] = json!({"org-model": true});
        let snapshot = fw_core::config_sync::Envelope::seal(config, 4, 1, &"a1".repeat(16)).unwrap();
        let body = serde_json::to_vec(&snapshot).unwrap();
        let code = |(status, value): (u16, Value)| (status, value["error"]["code"].as_str().unwrap_or_default().to_owned());
        assert_eq!(code(send(&post(path, &peer, &body))), (403, "peer_not_main".into()));

        let role = br#"{"action":"set_role","node_id":"linked.example.org","role":"main"}"#;
        assert_eq!(send(&post("/v1/peers", &peer, role)).0, 401, "a peer session cannot set roles");
        for invalid in [&br#"{"action":"set_role","role":"admin"}"#[..], br#"{"action":"set_role"}"#] {
            assert_eq!(send(&post("/v1/peers", &owner, invalid)).0, 400);
        }
        let unknown = br#"{"action":"set_role","node_id":"other.example.org","role":"main"}"#;
        assert_eq!(code(send(&post("/v1/peers", &owner, unknown))), (404, "unknown_peer".into()));
        let (status, view) = send(&post("/v1/peers", &owner, role));
        assert_eq!((status, &view["peers"][0]["role"]), (200, &json!("main")), "{view}");
        assert_eq!(view["config_sync"]["local_role"], "worker");

        let (status, ack) = send(&post(path, &peer, &body));
        assert_eq!((status, &ack["snapshot"]["sha256"]), (200, &json!(snapshot.sha256)), "{ack}");
        let mut tampered = json!(snapshot);
        tampered["config_revision"] = json!(5);
        assert_eq!(
            code(send(&post(path, &peer, tampered.to_string().as_bytes()))),
            (409, "snapshot_hash_mismatch".into())
        );
        let (_, view) = send(&get("/v1/peers", &owner));
        let sync = &view["config_sync"];
        assert_eq!((&sync["status"], &sync["config_revision"]), (&json!("in_sync"), &json!(4)), "{view}");
        assert_eq!(sync["active_authority"], "linked.example.org");

        // The simulated peer is unreachable, so a manual sync reports that Main is offline.
        let (status, view) = send(&post("/v1/peers", &owner, br#"{"action":"sync_config"}"#));
        assert_eq!((status, &view["config_sync"]["error"]), (200, &json!("main_offline")), "{view}");
    }

    /// A damaged role file must not stop the owner from revoking a linked peer.
    #[test]
    fn peer_unlink_succeeds_and_reports_a_damaged_config_sync_store() {
        let (root, _, _) = session_harness();
        let b = crate::workload_balancer::WorkloadBalancer::new(root.clone());
        b.simulated_refused_link();
        b.set_sync_role(Some("linked.example.org"), fw_core::config_sync::PeerRole::Main).unwrap();
        std::fs::write(root.join("config-sync.json"), b"{damaged").unwrap();
        let body = br#"{"action":"unlink","node_id":"linked.example.org"}"#;
        let reply = super::peers::change(body, &b).unwrap();
        let view: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!((reply.status, &view["peers"]), (200, &json!([])), "{view}");
        let sync = &view["config_sync"];
        assert_eq!((&sync["status"], &sync["error"]), (&json!("stale"), &json!("config_sync_store_unavailable")));
        assert_eq!(super::peers::change(body, &b).err().unwrap().status, 404);
    }
