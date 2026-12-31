use super::*;

fn get(node: &WorkloadBalancer, query: &str, headers: &str) -> Response {
    let raw = format!(
        "GET /v1/peers?scope=config_sync{query} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n"
    );
    let head = fw_http_proto::parse_head(raw.as_bytes()).unwrap();
    node.serve_config_http(&head).unwrap()
}

fn body(bytes: Vec<u8>) -> ConfigSyncFetch {
    ConfigSyncFetch::Body {
        body: bytes,
        etag: None,
    }
}

#[test]
fn only_main_probes_can_discard_invalid_full_snapshots_for_repair() {
    let c = Cluster::new();
    let mut wire = c[MAIN].serve_config().unwrap();
    wire.snapshot.as_mut().unwrap().config_revision += 1;
    let reply = || body(serde_json::to_vec(&wire).unwrap());
    assert!(transfer::fetch(None, false, |_| Ok(reply())).is_err());
    let (probe, tag) = transfer::fetch(None, true, |_| Ok(reply())).unwrap();
    assert_eq!(probe.role, Main);
    assert!(probe.snapshot.is_none() && tag.is_none());
}

#[test]
fn zstd_round_trip_and_conditional_get_preserve_full_state() {
    let node = machine();
    node.set_sync_role(None, Main).unwrap();
    let plain = get(&node, "", "");
    assert_eq!(plain.status, 200);
    assert_eq!(plain.header("Content-Encoding"), None);
    assert_eq!(plain.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(
        get(&node, "", "Accept-Encoding: zstd;q=0\r\n").body,
        plain.body
    );
    let compressed = get(&node, "", "Accept-Encoding: zstd\r\n");
    assert_eq!(compressed.status, 200);
    assert_eq!(compressed.header("Content-Encoding"), Some("zstd"));
    assert_eq!(compressed.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(
        compressed
            .header("Content-Length")
            .unwrap()
            .parse::<usize>()
            .unwrap(),
        compressed.body.len()
    );
    let tag = compressed.header("ETag").unwrap();
    let (wire, _) = transfer::fetch(None, false, |_| Ok(body(compressed.body.clone()))).unwrap();
    assert_eq!(serde_json::to_vec(&wire).unwrap(), plain.body);
    let headers = format!("Accept-Encoding: zstd\r\nIf-None-Match: {tag}\r\n");
    let unchanged = get(&node, "", &headers);
    assert_eq!(unchanged.status, 304);
    assert_eq!(unchanged.header("ETag"), Some(tag));
    assert_eq!(unchanged.header("Vary"), Some("Accept-Encoding"));
    assert!(unchanged.body.is_empty());
}

#[test]
fn four_prior_revisions_are_available_on_main_and_backup() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let backup = &c[BACKUP];
    backup.sync_config();
    let base = snapshot(main);
    let query = format!("&ref_prefix={}", &base.sha256[..16]);
    for index in 1..=5 {
        set_model(main, &format!("org-model-{index}"));
        backup.sync_config();
        let current = snapshot(main);
        for node in [main, backup] {
            let reply = get(node, &query, "");
            let wire: Wire = serde_json::from_slice(&reply.body).unwrap();
            assert_eq!(wire.delta.is_some(), index <= 4);
            assert_eq!(
                wire.reconstruct(Some(&base)).unwrap().snapshot.as_ref(),
                Some(&current)
            );
            if index <= 4 {
                assert!(reply.body.len() < get(node, "", "").body.len());
            }
        }
    }
    for query in [
        "&ref_prefix=unknown",
        "&ref_prefix=0000000000000000",
        "&ref_prefix=",
    ] {
        assert_eq!(get(main, query, "").body, get(main, "", "").body);
    }
}

#[test]
fn backup_delta_removes_an_optional_setting_and_requires_the_exact_base() {
    let c = Cluster::new();
    let backup = &c[BACKUP];
    let initial = snapshot(&c[MAIN]);
    let mut config = initial.config.clone();
    config["slot_refill"] = json!(fw_core::slot_refill::SlotRefill::default());
    let base = Snapshot::seal(config, 2, 2, &initial.source_node_id).unwrap();
    backup.receive_config(MAIN, base.clone()).unwrap();
    let next = Snapshot::seal(initial.config.clone(), 3, 3, &initial.source_node_id).unwrap();
    backup.receive_config(MAIN, next.clone()).unwrap();
    let reply = get(backup, &format!("&ref_prefix={}", base.sha256), "");
    let delta: Wire = serde_json::from_slice(&reply.body).unwrap();
    assert!(delta.delta.is_some());
    assert_eq!(
        delta.clone().reconstruct(None).unwrap_err(),
        "invalid_delta_base"
    );
    assert_eq!(
        delta.clone().reconstruct(Some(&initial)).unwrap_err(),
        "invalid_delta_base"
    );
    assert_eq!(delta.reconstruct(Some(&base)).unwrap().snapshot, Some(next));
}

#[test]
fn compressed_delta_reconstructs_before_caching_and_then_revalidates() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let first = get(main, "", "");
    let cached = (
        first.header("ETag").unwrap().to_owned(),
        main.serve_config().unwrap(),
    );
    set_model(main, "org-next");
    let (wire, tag) = transfer::fetch(Some(&cached), false, |inm| {
        let headers = format!(
            "If-None-Match: {}\r\nAccept-Encoding: zstd\r\n",
            inm.unwrap()
        );
        let response = get(main, "", &headers);
        assert_eq!(response.header("Content-Encoding"), Some("zstd"));
        let json = zstd::bulk::decompress(&response.body, MAX_BYTES).unwrap();
        let delta: Wire = serde_json::from_slice(&json).unwrap();
        assert!(delta.delta.is_some());
        Ok(ConfigSyncFetch::Body {
            etag: response.header("ETag").map(str::to_owned),
            body: response.body,
        })
    })
    .unwrap();
    assert!(wire.delta.is_none());
    assert_eq!(wire.snapshot, Some(snapshot(main)));
    let updated = (tag.unwrap(), wire);
    let (same, _) = transfer::fetch(Some(&updated), false, |inm| {
        let response = get(main, "", &format!("If-None-Match: {}\r\n", inm.unwrap()));
        assert_eq!(response.status, 304);
        Ok(ConfigSyncFetch::NotModified { etag: None })
    })
    .unwrap();
    assert_eq!(same.snapshot, updated.1.snapshot);
}

#[test]
fn corrupted_delta_never_reaches_the_store_and_retries_only_a_full_get() {
    let c = Cluster::new();
    let main = &c[MAIN];
    let worker = &c[WORKER];
    worker.sync_config();
    let before = snapshot(worker);
    let cached = ("\"old\"".to_owned(), main.serve_config().unwrap());
    set_model(main, "org-new");
    let response = get(main, &format!("&ref_prefix={}", before.sha256), "");
    let mut bad: Wire = serde_json::from_slice(&response.body).unwrap();
    assert!(bad.delta.is_some());
    bad.snapshot.as_mut().unwrap().config["pace_models"]["org-new"] = json!(false);
    assert_eq!(
        bad.clone().reconstruct(Some(&before)).unwrap_err(),
        "snapshot_hash_mismatch"
    );

    for recover in [false, true] {
        let mut calls = 0;
        let result = transfer::fetch(Some(&cached), false, |inm| {
            calls += 1;
            if calls == 1 {
                assert!(inm.is_some());
                return Ok(body(serde_json::to_vec(&bad).unwrap()));
            }
            assert!(inm.is_none());
            assert_eq!(snapshot(worker), before);
            assert!(!has_model(worker, "org-new"));
            if recover {
                Ok(body(get(main, "", "").body))
            } else {
                Err(Failure::Unreachable)
            }
        });
        assert_eq!(calls, 2);
        if recover {
            let next = result.unwrap().0.snapshot.unwrap();
            worker.receive_config(MAIN, next).unwrap();
            assert!(has_model(worker, "org-new"));
        } else {
            assert_eq!(result.unwrap_err(), Failure::Refused);
            assert_eq!(snapshot(worker), before);
        }
    }
}

#[test]
fn zstd_rejects_oversized_output_even_without_a_frame_content_size() {
    let node = machine();
    let mut json = get(&node, "", "").body;
    json.resize(256 * 1024, b' ');
    let fetch = |bytes: &[u8]| {
        let compressed = zstd::stream::encode_all(bytes, 1).unwrap();
        assert!(compressed.len() < 1024);
        transfer::fetch(None, false, |_| Ok(body(compressed.clone())))
    };
    assert!(fetch(&json).is_ok());
    json.push(b' ');
    assert_eq!(fetch(&json).unwrap_err(), Failure::Refused);
}
