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

    #[test]
    fn peer_config_sync_signed_get_with_ref_prefix_seals_the_compressed_delta() {
        let mut mesh = PeerMesh::new();
        mesh.server.workload_balancer.as_ref().unwrap()
            .set_sync_role(None, fw_core::config_sync::PeerRole::Backup).unwrap();
        mesh.set_mode("require");
        let base = peer_snapshot(&mesh.root, 1);
        assert_eq!(mesh.send(&mesh.signed("POST", &base)).0, 200);
        let next = peer_snapshot(&mesh.root, 2);
        assert_eq!(mesh.send(&mesh.signed("POST", &next)).0, 200);
        let base: Value = serde_json::from_slice(&base).unwrap();
        let digest = base["sha256"].as_str().unwrap();
        let conditional = format!("W/\"old\", W/\"ref_prefix={digest}\"");
        let path = format!("{PEER_SYNC}&ref_prefix={digest}");
        assert_eq!(mesh.send(&get(&path, &mesh.peer)).0, 403);
        let (_, identity) = balance_request(&mesh.server, &mesh.svc, &get("/v1/peers/identity", &mesh.owner));
        let public = fw_core::peer_envelope::decode_hex_exact::<32>(
            identity["identity"]["public_key_hex"].as_str().unwrap()).unwrap();
        crate::peer_identity::trust::PeerTrustStore::pin_peer(
            &mesh.sender_root, RECEIVER_ID, None, public, None, epoch_secs()).unwrap();
        // Exercise the production client, signing and TLS transport in both directions.
        let store = ToggleStore::new(&mesh.sender_root);
        let patch = serde_json::from_value(json!({"peer_verify_mode":"require"})).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        let cert = rcgen::generate_simple_self_signed(vec![RECEIVER_ID.into()]).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert.cert.der().clone()).unwrap();
        let listener = crate::tls::Listener::bind(
            0, vec![cert.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
        ).unwrap();
        let token = mesh.peer.trim().strip_prefix("Authorization: Peer ").unwrap();
        let endpoint = crate::workload_balancer::PeerEndpoint {
            name: RECEIVER_ID.into(),
            ip: "127.0.0.1".into(),
            session: Some(Arc::new(BearerToken::new(token).unwrap())),
            config: crate::workload_balancer::PeerConfig { port: listener.socket.local_addr().unwrap().port() },
        };
        mesh.server.tls = Some(listener);
        let server = Arc::new(mesh.server);
        let snap = Snapshot { status: &live_delegate_status().into(), providers: &providers() };
        let _dispatch = server.start_dispatch(&snap, Some(mesh.svc), None, None).unwrap();
        let client = crate::tls::Mode::default().client(roots).unwrap();
        crate::tailnet_dispatch::TEST_CLIENT.set(Some(Arc::new(client)));
        let result = crate::tailnet_dispatch::config_sync_conditional(
            &store, &endpoint, None, Some(&conditional)).unwrap();
        let crate::tailnet_dispatch::ConfigSyncFetch::Body { body, .. } = result
            else { panic!("required signature cannot use 304") };
        let json = zstd::bulk::decompress(&body, crate::config_sync::MAX_BYTES).unwrap();
        let wire: Value = serde_json::from_slice(&json).unwrap();
        assert_eq!(wire["delta"]["base_sha256"], digest);
        assert_eq!(wire["snapshot"]["config"], json!({"pace_models":{"org-model":true}}));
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
        let outcomes = crate::operator_outcomes::read_outcomes(&root).unwrap();
        assert_eq!(outcomes.len(), 2);
        assert_eq!(
            (outcomes[0].action.as_str(), outcomes[0].outcome.as_str(), outcomes[0].committed),
            ("peer.unlink", "partial", true)
        );
        assert_eq!(outcomes[0].refresh_error.as_deref(), Some("config_sync_store_unavailable"));
        assert_eq!(
            (outcomes[1].action.as_str(), outcomes[1].outcome.as_str(), outcomes[1].committed),
            ("peer.unlink", "error", false)
        );
        assert_eq!(outcomes[1].reason.as_deref(), Some("role_cleanup_failed"));
        assert_eq!(outcomes[1].refresh_error.as_deref(), Some("config_sync_store_unavailable"));
        // Invalid peer link fails closed without leaking credentials.
        let bad_link = br#"{"action":"link","url":"https://user:s3cr3t@peer.example.org:8444","pairing_code":"bad"}"#;
        assert_eq!(super::peers::change(bad_link, &b).err().unwrap().status, 400);
        let raw_log = std::fs::read_to_string(root.join(crate::operator_outcomes::OUTCOMES_FILE)).unwrap();
        assert!(!raw_log.contains("s3cr3t"));
        assert!(!raw_log.contains("peer.example.org"));
        let outcomes = crate::operator_outcomes::read_outcomes(&root).unwrap();
        assert_eq!(outcomes.len(), 3);
        assert_eq!((outcomes[2].action.as_str(), outcomes[2].outcome.as_str()), ("peer.link", "error"));
    }

    #[test]
    fn operator_audit_schedule_delete_ok_missing_and_audit_failure() {
        let dir = crate::storage::tests::TempDir::new("op-audit-sched");
        let access = ScheduleAccess::open(dir.path());
        let service = access.service().unwrap();
        let now = Utc::now();
        let created = service
            .store()
            .create(
                serde_json::from_value(json!({
                    "name": "audit-test",
                    "prompt": "TOP_SECRET_PROMPT_MATERIAL",
                    "cadence": {"kind": "interval", "interval_secs": 3600}
                }))
                .unwrap(),
                now.timestamp_millis(),
            )
            .unwrap();
        let token = BearerToken::new(TOKEN).unwrap();
        let call = |id: &str| {
            let raw = format!(
                "DELETE /v1/schedules/{id} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
            );
            route_full(
                raw.as_bytes(),
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
                RouteServices { schedules: Some(&access), ..Default::default() },
                Some(&token),
                &T3QuotaConfig::default(),
                now,
            )
        };
        assert_eq!(call(&created.id).status, 200);
        assert_eq!(call(&created.id).status, 404);
        let rows = crate::operator_outcomes::read_outcomes(dir.path()).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].action.as_str(), rows[0].outcome.as_str(), rows[0].committed),
            ("schedule.delete", "ok", true)
        );
        assert_eq!(
            (rows[1].action.as_str(), rows[1].outcome.as_str(), rows[1].committed),
            ("schedule.delete", "not_found", false)
        );
        let raw_log = std::fs::read_to_string(dir.path().join(crate::operator_outcomes::OUTCOMES_FILE)).unwrap();
        assert!(!raw_log.contains("TOP_SECRET_PROMPT_MATERIAL"));

        // Audit write failure after committed delete is visible and does not retry/fail delete.
        let second = service
            .store()
            .create(
                serde_json::from_value(json!({
                    "name": "audit-fail",
                    "prompt": "safe prompt",
                    "cadence": {"kind": "interval", "interval_secs": 3600}
                }))
                .unwrap(),
                now.timestamp_millis(),
            )
            .unwrap();
        crate::operator_outcomes::FAIL_APPEND.set(true);
        let resp = call(&second.id);
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["deleted"], true);
        assert_eq!(body["audit_error"], crate::operator_outcomes::AUDIT_WRITE_FAILED_CODE);
        assert!(service.store().list().unwrap().is_empty());
    }

    #[test]
    fn operator_audit_peer_identity_rotation_success_and_refusal() {
        let dir = crate::storage::tests::TempDir::new("op-audit-peer-id");
        let toggles = ToggleStore::new(dir.path());
        let token = BearerToken::new(TOKEN).unwrap();
        let now = Utc::now();
        let send = |path: &str, body: Value| {
            let payload = serde_json::to_vec(&body).unwrap();
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                payload.len()
            );
            let mut req = raw.into_bytes();
            req.extend_from_slice(&payload);
            route_full(
                &req,
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
                RouteServices { toggles: Some(&toggles), ..Default::default() },
                Some(&token),
                &T3QuotaConfig::default(),
                now,
            )
        };
        let k1_dir = crate::storage::tests::TempDir::new("op-audit-k1");
        let k2_dir = crate::storage::tests::TempDir::new("op-audit-k2");
        let key1 = hex::encode(
            crate::peer_identity::keys::HostKeyStore::load_or_create(k1_dir.path(), "worker-a", 1)
                .unwrap()
                .public_key(),
        );
        let key2 = hex::encode(
            crate::peer_identity::keys::HostKeyStore::load_or_create(k2_dir.path(), "worker-a", 2)
                .unwrap()
                .public_key(),
        );
        assert_eq!(
            send("/v1/peers/identity/pin", json!({"peer_id": "worker-a", "public_key_hex": key1})).status,
            200
        );
        assert_eq!(
            send("/v1/peers/identity/rotate", json!({"peer_id": "worker-a", "new_public_key_hex": key2})).status,
            200
        );
        assert_eq!(
            send("/v1/peers/identity/rotate", json!({"peer_id": "worker-a", "new_public_key_hex": key2})).status,
            409
        );
        let rows = crate::operator_outcomes::read_outcomes(dir.path()).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(
            (rows[0].action.as_str(), rows[0].outcome.as_str(), rows[0].committed),
            ("peer_identity.pin", "ok", true)
        );
        assert_eq!(
            (rows[1].action.as_str(), rows[1].outcome.as_str(), rows[1].committed),
            ("peer_identity.rotate", "ok", true)
        );
        assert_eq!(
            (rows[2].action.as_str(), rows[2].outcome.as_str(), rows[2].committed),
            ("peer_identity.rotate", "error", false)
        );
        let raw_log = std::fs::read_to_string(dir.path().join(crate::operator_outcomes::OUTCOMES_FILE)).unwrap();
        assert!(!raw_log.contains(&key1));
        assert!(!raw_log.contains(&key2));
    }

    #[test]
    fn operator_audit_partial_commits_and_refresh_failures_surface_cleanly() {
        // 1. peer.unlink: forget_sync_peer persists removal, then unlink fails (404) -> partial, committed=true.
        let (unlink_root, _, _) = session_harness();
        let b = crate::workload_balancer::WorkloadBalancer::new(unlink_root.clone());
        b.simulated_refused_link();
        b.set_sync_role(Some("linked.example.org"), fw_core::config_sync::PeerRole::Main).unwrap();
        // Remove the link out-of-band so forget_sync_peer removes the persisted role while unlink returns 404.
        assert!(!b.unlink("linked.example.org").unwrap());
        let unlink_body = br#"{"action":"unlink","node_id":"linked.example.org"}"#;
        assert_eq!(super::peers::change(unlink_body, &b).err().unwrap().status, 404);
        let rows = crate::operator_outcomes::read_outcomes(&unlink_root).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].action.as_str(), rows[0].outcome.as_str(), rows[0].committed),
            ("peer.unlink", "partial", true)
        );
        assert_eq!(rows[0].reason.as_deref(), Some("unlink_failed"));

        // 2. peer.set_role: role change persists, then publish() fails (corrupt toggles.json) -> 200 stale, partial, committed=true + audit_error.
        let (role_root, _, _) = session_harness();
        let b_role = crate::workload_balancer::WorkloadBalancer::new(role_root.clone());
        std::fs::write(role_root.join("toggles.json"), b"{corrupt").unwrap();
        crate::operator_outcomes::FAIL_APPEND.set(true);
        let role_body = br#"{"action":"set_role","role":"main"}"#;
        let reply = super::peers::change(role_body, &b_role).unwrap();
        let view: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(reply.status, 200);
        assert_eq!(view["config_sync"]["status"], "stale");
        assert_eq!(view["config_sync"]["error"], "toggles_unavailable");
        assert_eq!(view["audit_error"], crate::operator_outcomes::AUDIT_WRITE_FAILED_CODE);
        // Retry with writable audit log to verify committed=true, outcome="partial".
        let _ = super::peers::change(role_body, &b_role).unwrap();
        let role_rows = crate::operator_outcomes::read_outcomes(&role_root).unwrap();
        assert_eq!(role_rows.len(), 1);
        assert_eq!(
            (role_rows[0].action.as_str(), role_rows[0].outcome.as_str(), role_rows[0].committed),
            ("peer.set_role", "partial", true)
        );
        assert_eq!(role_rows[0].reason.as_deref(), Some("publish_failed"));
        assert_eq!(role_rows[0].refresh_error.as_deref(), Some("toggles_unavailable"));

        // 3. peer_identity (pin & discard): post-commit view refresh failure returns 200 committed=true + refresh_error + audit_error.
        let id_dir = crate::storage::tests::TempDir::new("op-audit-id-refresh");
        let toggles = ToggleStore::new(id_dir.path());
        let token = BearerToken::new(TOKEN).unwrap();
        let now = Utc::now();
        let send = |path: &str, body: Value| {
            let payload = serde_json::to_vec(&body).unwrap();
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
                payload.len()
            );
            let mut req = raw.into_bytes();
            req.extend_from_slice(&payload);
            route_full(
                &req,
                &Snapshot { status: &json!({}).into(), providers: &json!({}) },
                RouteServices { toggles: Some(&toggles), ..Default::default() },
                Some(&token),
                &T3QuotaConfig::default(),
                now,
            )
        };
        let key_dir = crate::storage::tests::TempDir::new("op-audit-id-k");
        let key = hex::encode(
            crate::peer_identity::keys::HostKeyStore::load_or_create(key_dir.path(), "worker-b", 1)
                .unwrap()
                .public_key(),
        );
        super::peer_identity_routes::FAIL_NEXT_REFRESH.set(true);
        crate::operator_outcomes::FAIL_APPEND.set(true);
        let pin_resp = send("/v1/peers/identity/pin", json!({"peer_id": "worker-b", "public_key_hex": key}));
        assert_eq!(pin_resp.status, 200);
        let pin_body: Value = serde_json::from_slice(&pin_resp.body).unwrap();
        assert_eq!(pin_body["committed"], true);
        assert_eq!(pin_body["trusted_peers"], Value::Null);
        assert_eq!(pin_body["refresh_error"], "view_refresh_failed");
        assert_eq!(pin_body["audit_error"], crate::operator_outcomes::AUDIT_WRITE_FAILED_CODE);

        assert_eq!(send("/v1/peers/identity/host", json!({"action": "init", "peer_id": "host-b"})).status, 200);
        assert_eq!(send("/v1/peers/identity/host", json!({"action": "stage"})).status, 200);
        super::peer_identity_routes::FAIL_NEXT_REFRESH.set(true);
        crate::operator_outcomes::FAIL_APPEND.set(true);
        let discard_resp = send("/v1/peers/identity/host", json!({"action": "discard"}));
        assert_eq!(discard_resp.status, 200);
        let discard_body: Value = serde_json::from_slice(&discard_resp.body).unwrap();
        assert_eq!(discard_body["committed"], true);
        assert_eq!(discard_body["identity"], Value::Null);
        assert_eq!(discard_body["refresh_error"], "view_refresh_failed");
        assert_eq!(discard_body["audit_error"], crate::operator_outcomes::AUDIT_WRITE_FAILED_CODE);
    }
