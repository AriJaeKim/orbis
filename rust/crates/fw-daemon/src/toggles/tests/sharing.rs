use super::*;

#[test]
fn share_tailscale_local_llms_defaults_true_on_fresh_and_legacy_toggles_json() {
    let root = temp_root("toggles-tailscale-llms-default");
    let store = ToggleStore::new(&root);

    // Fresh store without toggles.json defaults to true.
    let fresh = store.load().unwrap();
    assert!(fresh.share_tailscale_local_llms);

    // Legacy toggles.json without share_tailscale_local_llms deserializes with default true.
    let legacy = br#"{"schema_version":1,"auto_clear":true,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":true,"providers":{},"updated_at_ms":123}"#;
    fs::write(store.path(), legacy).unwrap();
    let loaded = store.load().unwrap();
    assert!(loaded.share_tailscale_local_llms);
    assert!(loaded.auto_clear);
    assert!(loaded.gate_queue_enabled);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn patch_toggles_persists_share_tailscale_local_llms_across_v1_and_api_routes() {
    let root = temp_root("toggles-tailscale-llms-patch");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st,
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // GET /v1/toggles and /api/toggles expose share_tailscale_local_llms: true initially.
    for path in [TOGGLES_PATH, "/api/toggles"] {
        let resp = route_with_toggles(
            &req_bytes("GET", path, &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 200);
        assert_eq!(
            parsed_body(&resp)["toggles"]["share_tailscale_local_llms"],
            true
        );
    }

    // PATCH /v1/toggles sets share_tailscale_local_llms: false and persists it.
    let disable_payload = br#"{"share_tailscale_local_llms":false}"#;
    let disable_hdr = format!("{hdr}Content-Length: {}\r\n", disable_payload.len());
    let patch_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &disable_hdr, disable_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(patch_resp.status, 200);
    assert_eq!(
        parsed_body(&patch_resp)["toggles"]["share_tailscale_local_llms"],
        false
    );

    let reloaded = ToggleStore::new(&root).load().unwrap();
    assert!(!reloaded.share_tailscale_local_llms);

    // PATCH /api/toggles re-enables share_tailscale_local_llms: true.
    let enable_payload = br#"{"share_tailscale_local_llms":true}"#;
    let enable_hdr = format!("{hdr}Content-Length: {}\r\n", enable_payload.len());
    let api_patch_resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &enable_hdr, enable_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(api_patch_resp.status, 200);
    assert_eq!(
        parsed_body(&api_patch_resp)["toggles"]["share_tailscale_local_llms"],
        true
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn fleet_sharing_defaults_on_legacy_toggles_json_and_syncs_legacy_local_llms() {
    let root = temp_root("toggles-fleet-sharing-legacy");
    let store = ToggleStore::new(&root);

    let fresh = store.load().unwrap();
    assert_eq!(fresh.fleet_sharing, FleetSharingConfig::default());
    assert!(fresh.fleet_sharing.local_llms);
    assert!(fresh.fleet_sharing.rag);
    assert!(fresh.fleet_sharing.skills);
    assert!(fresh.fleet_sharing.services);
    assert!(fresh.fleet_sharing.schedules);
    assert!(fresh.fleet_sharing.updates);
    assert!(fresh.fleet_sharing.peers.is_empty());

    // Legacy toggles.json without fleet_sharing defaults all 6 capabilities to true
    // and inherits local_llms from share_tailscale_local_llms.
    let legacy_false = concat!(
        r#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"#,
        r#""ad_hoc_mode":false,"gate_queue_enabled":false,"share_tailscale_local_llms":false,"#,
        r#""providers":{},"updated_at_ms":123}"#,
    )
    .as_bytes();
    fs::write(store.path(), legacy_false).unwrap();
    let loaded = store.load().unwrap();
    assert!(!loaded.share_tailscale_local_llms);
    assert!(!loaded.fleet_sharing.local_llms);
    assert!(loaded.fleet_sharing.rag);
    assert!(loaded.fleet_sharing.skills);
    assert!(loaded.fleet_sharing.services);
    assert!(loaded.fleet_sharing.schedules);
    assert!(loaded.fleet_sharing.updates);
    assert!(loaded.fleet_sharing.peers.is_empty());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn patch_api_toggles_updates_fleet_sharing_matrix_clears_overrides_and_syncs() {
    let root = temp_root("toggles-fleet-sharing-patch");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st,
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // 1. PATCH /api/toggles sets global flags + per-peer overrides + syncs local_llms -> share_tailscale_local_llms.
    let patch_payload = br#"{"fleet_sharing":{"local_llms":false,"rag":false,"peers":{"mac-studio.tailnet.ts.net":{"local_llms":true,"rag":false},"linux-box":{"skills":false}}}}"#;
    let patch_hdr = format!("{hdr}Content-Length: {}\r\n", patch_payload.len());
    let resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &patch_hdr, patch_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(resp.status, 200);
    let body = parsed_body(&resp);
    assert_eq!(body["toggles"]["share_tailscale_local_llms"], false);
    assert_eq!(body["toggles"]["fleet_sharing"]["local_llms"], false);
    assert_eq!(body["toggles"]["fleet_sharing"]["rag"], false);
    assert_eq!(body["toggles"]["fleet_sharing"]["skills"], true);
    assert_eq!(
        body["toggles"]["fleet_sharing"]["peers"]["mac-studio.tailnet.ts.net"]["local_llms"],
        true
    );

    let loaded = store.load().unwrap();
    assert!(
        loaded
            .fleet_sharing
            .effective_local_llms_for_peer("mac-studio.tailnet.ts.net")
    );
    assert!(
        !loaded
            .fleet_sharing
            .effective_local_llms_for_peer("linux-box")
    );
    assert!(
        !loaded
            .fleet_sharing
            .effective(&["mac-studio.tailnet.ts.net"], FleetCapability::Rag)
    );
    assert!(
        loaded
            .fleet_sharing
            .effective(&["mac-studio.tailnet.ts.net"], FleetCapability::Skills)
    );
    assert!(
        !loaded
            .fleet_sharing
            .effective(&["linux-box"], FleetCapability::Skills)
    );

    // 2. Clearing a single capability override with null reverts to global default,
    // and clearing the last override removes the empty peer entry.
    let clear_cap_payload = br#"{"fleet_sharing":{"peers":{"mac-studio.tailnet.ts.net":{"local_llms":null},"linux-box":{"skills":null}}}}"#;
    let clear_cap_hdr = format!("{hdr}Content-Length: {}\r\n", clear_cap_payload.len());
    let clear_resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &clear_cap_hdr, clear_cap_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(clear_resp.status, 200);
    let reloaded = store.load().unwrap();
    assert!(
        !reloaded
            .fleet_sharing
            .effective_local_llms_for_peer("mac-studio.tailnet.ts.net")
    );
    assert!(!reloaded.fleet_sharing.peers.contains_key("linux-box"));

    // 3. Clearing an entire peer entry with null removes it.
    let clear_peer_payload = br#"{"fleet_sharing":{"peers":{"mac-studio.tailnet.ts.net":null}}}"#;
    let clear_peer_hdr = format!("{hdr}Content-Length: {}\r\n", clear_peer_payload.len());
    let clear_peer_resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &clear_peer_hdr, clear_peer_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(clear_peer_resp.status, 200);
    assert!(store.load().unwrap().fleet_sharing.peers.is_empty());

    // 4. Updating legacy share_tailscale_local_llms syncs fleet_sharing.local_llms.
    let legacy_sync_payload = br#"{"share_tailscale_local_llms":true}"#;
    let legacy_sync_hdr = format!("{hdr}Content-Length: {}\r\n", legacy_sync_payload.len());
    let sync_resp = route_with_toggles(
        &req_bytes(
            "PATCH",
            "/api/toggles",
            &legacy_sync_hdr,
            legacy_sync_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(sync_resp.status, 200);
    let synced = store.load().unwrap();
    assert!(synced.share_tailscale_local_llms);
    assert!(synced.fleet_sharing.local_llms);

    // 5. Conflicting share_tailscale_local_llms and fleet_sharing.local_llms -> 400.
    let conflict_payload =
        br#"{"share_tailscale_local_llms":true,"fleet_sharing":{"local_llms":false}}"#;
    let conflict_hdr = format!("{hdr}Content-Length: {}\r\n", conflict_payload.len());
    let conflict_resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &conflict_hdr, conflict_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(conflict_resp.status, 400);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn patch_toggles_rejects_invalid_peer_ids_and_excess_peers() {
    let root = temp_root("toggles-fleet-sharing-bounds");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st,
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    let long_peer = "a".repeat(MAX_PEER_KEY_LEN + 1);
    for bad_peer in [
        "",
        "bad peer",
        "peer/slash",
        "../escape",
        ".leading",
        "trailing.",
        "ctrl\nchar",
        long_peer.as_str(),
    ] {
        let payload = serde_json::to_vec(&json!({
            "fleet_sharing": {
                "peers": {
                    bad_peer: { "local_llms": false }
                }
            }
        }))
        .unwrap();
        let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", "/api/toggles", &req_hdr, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 400, "expected 400 for bad peer {bad_peer:?}");
    }

    // Exceeding MAX_FLEET_SHARING_PEERS in a single patch -> 400.
    let mut too_many = serde_json::Map::new();
    for idx in 0..=MAX_FLEET_SHARING_PEERS {
        too_many.insert(format!("peer-{idx}"), json!({"local_llms": false}));
    }
    let too_many_payload = serde_json::to_vec(&json!({
        "fleet_sharing": {
            "peers": too_many
        }
    }))
    .unwrap();
    let too_many_hdr = format!("{hdr}Content-Length: {}\r\n", too_many_payload.len());
    let too_many_resp = route_with_toggles(
        &req_bytes("PATCH", "/api/toggles", &too_many_hdr, &too_many_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(too_many_resp.status, 400);

    let _ = fs::remove_dir_all(root);
}
