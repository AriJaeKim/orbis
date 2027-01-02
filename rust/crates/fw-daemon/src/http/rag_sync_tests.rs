#[test]
fn rag_sync_requires_auth_and_polls_the_same_job() {
    use crate::live_routes::{LiveServices, LocalRagBackend};
    let dir = crate::storage::tests::temp_root("sync-route");
    let path = dir.join("symbols.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    let fixture = crate::rag_indexer::Fixture::new();
    std::fs::write(fixture.0.join("source.rs"), "fn route_example() {}").unwrap();
    const ARTICLE: &str = "# Heading\r\nCafé example\r\n";
    std::fs::write(fixture.0.join("guide.md"), ARTICLE).unwrap();
    db.execute(
        "INSERT INTO repos VALUES ('demo', ?)",
        [fixture.0.to_str().unwrap()],
    )
    .unwrap();
    let live = LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(path)));
    let policy = RagPolicyStore::new(&dir);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                live_services: Some(&live),
                rag_policy: Some(&policy),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let url = "/v1/rag/sync";
    assert_eq!(send(&get(url, "")).status, 401);
    assert_eq!(send(&post(url, "", b"{}")).status, 401);
    assert_eq!(send(&post(url, &hdr, br#"{"root":"other"}"#)).status, 400);
    crate::estop::engage(&dir, None, at(NOW)).unwrap();
    let paused = send(&post(url, &hdr, b"{}"));
    assert_eq!(paused.status, 503);
    assert_eq!(body(&paused)["error"]["code"], crate::estop::BLOCKED);
    assert_eq!(send(&get(url, &hdr)).status, 200);
    crate::estop::clear(&dir).unwrap();
    let idle = body(&send(&get(url, &hdr)));
    assert_eq!(idle["state"], "idle");
    assert_eq!(idle["auto_sync_enabled"], false);
    assert_eq!(idle["auto_sync_interval_secs"], json!(null));
    assert_eq!(idle["last_auto_sync_skipped_reason"], json!(null));
    live.sync
        .set_auto_interval(Some(std::time::Duration::from_secs(300)));
    let auto = body(&send(&get(url, &hdr)));
    assert_eq!(
        (&auto["auto_sync_enabled"], &auto["auto_sync_interval_secs"]),
        (&json!(true), &json!(300))
    );
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    let start = body(&send(&post(url, &hdr, b"{}")));
    assert_eq!(start["state"], "running");
    assert_eq!(
        body(&send(&post("/v1/rag/sync", &hdr, b"{}")))["id"],
        start["id"]
    );
    db.execute_batch("ROLLBACK").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let report = body(&send(&get(url, &hdr)));
        assert_eq!(report["id"], start["id"]);
        if report["state"] != "running" {
            assert_eq!(report["state"], "complete", "{report}");
            assert_eq!(report["files_scanned"], 2);
            assert_eq!(report["files_updated"], 2);
            assert_eq!(report["files_skipped_unchanged"], 0);
            assert_eq!(report["symbols_indexed"], 2);
            assert_eq!(report["languages"], json!(["markdown", "rust"]));
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let route = "/v1/rag/document";
    let toc = br#"{"project_id":"demo","path":"guide.md"}"#;
    assert_eq!(send(&post(route, "", toc)).status, 401);
    assert_eq!(send(&get(route, &hdr)).status, 405);
    let read = |payload: &[u8]| send(&post(route, &hdr, payload));
    assert_eq!(
        read(br#"{"project_id":"demo","path":"../guide.md"}"#).status,
        400
    );
    assert_eq!(
        read(br#"{"project_id":"other","path":"guide.md"}"#).status,
        404
    );
    let result = body(&read(toc));
    assert_eq!(result["toc"][0]["breadcrumb"], "guide.md > Heading");
    assert!(result.get("text").is_none());
    let section = br#"{"project_id":"demo","path":"guide.md","section":0}"#;
    assert_eq!(body(&read(section))["text"], ARTICLE);
    std::fs::write(
        policy.policy_path(),
        json!({
            "schema_version":1, "excluded_paths":[fixture.0.join("guide.md")]
        })
        .to_string(),
    )
    .unwrap();
    assert_eq!(read(toc).status, 404);
    assert_eq!(read(section).status, 404);
}

#[test]
fn rag_sync_config_requires_auth_validates_and_persists() {
    use crate::live_routes::{LiveServices, LocalRagBackend};
    let dir = crate::storage::tests::temp_root("sync-config-route");
    let path = dir.join("symbols.sqlite3");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    let config = dir.join("config.json");
    let seed = r#"{"daemon_http":{"enabled":true},"daemon_rag_sync":{"interval_secs":600}}"#;
    std::fs::write(&config, seed).unwrap();
    let live = LiveServices::new()
        .with_rag(std::sync::Arc::new(LocalRagBackend::new(path)))
        .with_skill_dir(&dir);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                live_services: Some(&live),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let url = "/v1/rag/sync/config";
    let on = br#"{"enabled":true,"interval_secs":900}"#;
    assert_eq!(send(&post(url, "", on)).status, 401);
    assert_eq!(send(&get(url, &hdr)).status, 405);
    // Every rejection leaves config.json and the live cadence untouched.
    let big = format!(
        r#"{{"enabled":true,"interval_secs":900,"pad":"{}"}}"#,
        "x".repeat(512)
    );
    for (target, bad, status_code, error) in [
        (
            format!("{url}?enabled=false"),
            on.to_vec(),
            400,
            "invalid_request",
        ),
        (url.to_owned(), b"{}".to_vec(), 400, "invalid_request"),
        (
            url.to_owned(),
            br#"{"enabled":"yes"}"#.to_vec(),
            400,
            "invalid_request",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"extra":1}"#.to_vec(),
            400,
            "invalid_request",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"enabled":false}"#.to_vec(),
            400,
            "invalid_request",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"interval_secs":"90"}"#.to_vec(),
            400,
            "invalid_request",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"interval_secs":59}"#.to_vec(),
            400,
            "invalid_interval",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"interval_secs":0}"#.to_vec(),
            400,
            "invalid_interval",
        ),
        (
            url.to_owned(),
            br#"{"enabled":true,"interval_secs":86401}"#.to_vec(),
            400,
            "invalid_interval",
        ),
        (url.to_owned(), big.into_bytes(), 413, ""),
    ] {
        let r = send(&post(&target, &hdr, &bad));
        assert_eq!(
            r.status,
            status_code,
            "{target} {}",
            String::from_utf8_lossy(&bad)
        );
        if !error.is_empty() {
            assert_eq!(code(&r), error);
        }
    }
    assert_eq!(std::fs::read_to_string(&config).unwrap(), seed);
    assert_eq!(live.sync.report_interval_secs(), None);
    // Valid edits answer with the `GET /v1/rag/sync` shape and persist.
    let default = body(&send(&post(url, &hdr, br#"{"enabled":true}"#)));
    assert_eq!(
        (
            &default["auto_sync_enabled"],
            &default["auto_sync_interval_secs"]
        ),
        (&json!(true), &json!(300))
    );
    assert_eq!(default["state"], "idle");
    assert!(default["last_auto_sync_skipped_reason"].is_null());
    let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["daemon_http"], json!({"enabled": true}));
    assert_eq!(
        saved["daemon_rag_sync"],
        json!({"interval_secs": 300, "enabled": true})
    );
    let updated = body(&send(&post("/v1/rag/sync/config", &hdr, on)));
    assert_eq!(updated["auto_sync_interval_secs"], 900);
    assert_eq!(
        body(&send(&get("/v1/rag/sync", &hdr)))["auto_sync_interval_secs"],
        900
    );
    for edge in [60, 86_400] {
        let raw = format!(r#"{{"enabled":true,"interval_secs":{edge}}}"#);
        assert_eq!(
            body(&send(&post(url, &hdr, raw.as_bytes())))["auto_sync_interval_secs"],
            edge
        );
    }
    let off = body(&send(&post(
        url,
        &hdr,
        br#"{"enabled":false,"interval_secs":900}"#,
    )));
    assert_eq!(
        (&off["auto_sync_enabled"], &off["auto_sync_interval_secs"]),
        (&json!(false), &json!(null))
    );
    let saved: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(saved["daemon_rag_sync"], json!({"enabled": false}));
    // An env override wins over config.json, so edits are refused and nothing is written.
    live.sync.lock_auto_interval_to_env();
    let locked = send(&post(url, &hdr, on));
    assert_eq!(
        (locked.status, code(&locked).as_str()),
        (409, "auto_sync_env_override")
    );
    assert_eq!(
        body(&send(&get("/v1/rag/sync", &hdr)))["auto_sync_env_override"],
        true
    );
    let after: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
    assert_eq!(after, saved);
}

#[test]
fn rag_sync_config_fails_closed_without_an_index_or_a_readable_config() {
    use crate::live_routes::{LiveServices, LocalRagBackend};
    let dir = crate::storage::tests::temp_root("sync-config-closed");
    let path = dir.join("symbols.sqlite3");
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(crate::rag_sqlite::tests::SYMBOL_SCHEMA)
        .unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let run = |live: Option<&LiveServices>| {
        let r = route_full(
            &post("/v1/rag/sync/config", &hdr, br#"{"enabled":true}"#),
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                live_services: live,
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        );
        (r.status, code(&r))
    };
    assert_eq!(run(None), (503, "rag_unavailable".to_owned()));
    assert_eq!(
        run(Some(&LiveServices::new())),
        (503, "symbol_index_unavailable".to_owned())
    );
    let no_skill =
        LiveServices::new().with_rag(std::sync::Arc::new(LocalRagBackend::new(path.clone())));
    assert_eq!(run(Some(&no_skill)), (503, "config_unavailable".to_owned()));
    let live = LiveServices::new()
        .with_rag(std::sync::Arc::new(LocalRagBackend::new(path)))
        .with_skill_dir(&dir);
    std::fs::write(dir.join("config.json"), "{not json").unwrap();
    assert_eq!(run(Some(&live)), (500, "config_invalid".to_owned()));
    assert_eq!(
        std::fs::read_to_string(dir.join("config.json")).unwrap(),
        "{not json"
    );
    assert_eq!(
        live.sync.report_interval_secs(),
        None,
        "a failed save never retunes the worker"
    );
}
