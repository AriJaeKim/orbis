#[test]
fn remove_clears_persisted_schedules_file_even_when_scheduler_disabled() {
    let root = temp_root("fw-repo-updater-disk-sched");
    let state_dir = root.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    let now_ms = at_now().timestamp_millis();
    seed_schedule_with_id(
        &schedules_path,
        "fw-repo-updater",
        "Auto Update",
        "Check for fleet-watch updates",
        now_ms,
    );
    let disk_store = ScheduleStore::open(&schedules_path).unwrap();
    disk_store
        .create(
            CreateScheduleRequest {
                monitor: None,
                read_only: false,
                target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: "Backup".into(),
                prompt: "Back up state".into(),
                cadence: ScheduleCadence::Interval {
                    interval_secs: 3600,
                },
                category: None,
                execution_mode: crate::schedules::ExecutionMode::Direct,
                use_schedule_provider: false,
                target_thread_id: None,
                provider: None,
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
                status: None,
                timezone: None,
            },
            now_ms,
        )
        .unwrap();
    drop(disk_store);

    let updater = RepoUpdater::with_transport(&state_dir, CountingTransport::ok_release("v0.2.0"));
    let res = updater.remove(None, at_now()).unwrap();
    assert_eq!(res.cleared_schedules, 1);
    assert_eq!(
        res.deleted_schedule_ids,
        vec!["fw-repo-updater".to_string()]
    );

    let reopened = ScheduleStore::open(state_dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let items = reopened.list().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "Backup");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn restore_removes_tombstone_and_reenables_checks() {
    let root = temp_root("fw-repo-updater-restore");
    let state_dir = root.join("state");
    let transport = CountingTransport::ok_release("v0.6.0");
    let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
    let (s, l) = snap_values();
    let snap = Snapshot {
        status: &s.into(),
        providers: &l,
    };

    // Remove -> check blocked (410, 0 calls).
    let rm = route_with_repo_updater(
        &req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(rm.status, 200);
    assert!(updater.tombstone_path().exists());

    let blocked = route_with_repo_updater(
        &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(blocked.status, 410);
    assert_eq!(transport.call_count(), 0);

    // Explicit opt-in restore (0 network calls on restore itself).
    let restored = route_with_repo_updater(
        &req_bytes("POST", UPDATER_RESTORE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(restored.status, 200);
    let restored_body = parsed_body(&restored);
    assert_eq!(restored_body["ok"], true);
    assert_eq!(restored_body["enabled"], true);
    assert_eq!(restored_body["removed"], false);
    assert!(!updater.tombstone_path().exists());
    assert_eq!(transport.call_count(), 0);

    // Subsequent check succeeds and invokes transport once.
    let after_restore = route_with_repo_updater(
        &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(after_restore.status, 200);
    let after_body = parsed_body(&after_restore);
    assert_eq!(after_body["enabled"], true);
    assert_eq!(after_body["removed"], false);
    assert_eq!(after_body["latest_version"], "0.6.0");
    assert_eq!(transport.call_count(), 1);

    // Background check is also re-enabled.
    assert!(updater.background_checks_enabled());
    assert!(updater.background_check(at_now()).unwrap().is_some());
    assert_eq!(transport.call_count(), 2);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn corrupt_or_redirected_tombstone_fails_closed_with_zero_network_calls() {
    let root = temp_root("fw-repo-updater-corrupt");
    let state_dir = root.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(state_dir.join(UPDATER_TOMBSTONE_FILE_NAME), b"{not json").unwrap();

    let transport = CountingTransport::ok_release("v0.7.0");
    let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
    assert!(updater.is_removed());
    assert!(!updater.background_checks_enabled());
    assert_eq!(updater.background_check(at_now()).unwrap(), None);

    let (s, l) = snap_values();
    let snap = Snapshot {
        status: &s.into(),
        providers: &l,
    };
    let status_resp = route_with_repo_updater(
        &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(status_resp.status, 503);
    assert_eq!(
        parsed_body(&status_resp)["error"]["code"],
        "updater_store_unavailable"
    );

    let check_resp = route_with_repo_updater(
        &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(check_resp.status, 503);
    assert_eq!(transport.call_count(), 0);
    let _ = fs::remove_dir_all(root);

    // Redirected state directory also fails closed with zero network calls.
    let redirect = RedirectFixture::new("fw-repo-updater-redirect");
    let redir_transport = CountingTransport::ok_release("v0.8.0");
    let redir_updater = RepoUpdater::with_transport(&redirect.link, redir_transport.clone());
    assert!(redir_updater.is_removed());
    assert!(redir_updater.check(at_now()).is_err());
    assert!(redir_updater.remove(None, at_now()).is_err());
    assert_eq!(redir_transport.call_count(), 0);
}

#[test]
fn release_parsing_handles_valid_draft_malformed_and_upstream_errors() {
    // Valid with v-prefix and html_url.
    let parsed = parse_github_release(
            br#"{"tag_name":"v1.2.3","html_url":"https://github.com/AriJaeKim/orbis/releases/tag/v1.2.3","draft":false}"#,
        )
        .unwrap();
    assert_eq!(parsed.tag_name, "v1.2.3");
    assert_eq!(parsed.version, "1.2.3");
    assert_eq!(
        parsed.html_url.as_deref(),
        Some("https://github.com/AriJaeKim/orbis/releases/tag/v1.2.3")
    );
    assert_eq!(
        compute_update_available("0.1.0", &parsed.version),
        Some(true)
    );
    assert_eq!(
        compute_update_available("1.2.3", &parsed.version),
        Some(false)
    );
    assert_eq!(
        compute_update_available("2.0.0", &parsed.version),
        Some(false)
    );

    // Rejects non-GitHub html_url by dropping it, keeps valid tag.
    let untrusted_url =
        parse_github_release(br#"{"tag_name":"1.3.0","html_url":"https://evil.example/payload"}"#)
            .unwrap();
    assert_eq!(untrusted_url.version, "1.3.0");
    assert!(untrusted_url.html_url.is_none());

    // Rejects draft release and missing tag_name.
    assert!(parse_github_release(br#"{"tag_name":"v1.4.0","draft":true}"#).is_err());
    assert!(parse_github_release(br#"{"name":"no tag"}"#).is_err());
    assert!(parse_github_release(br#"{"tag_name":"bad tag with spaces"}"#).is_err());
    assert!(parse_github_release(b"not-json").is_err());

    // Upstream 404 / 429 / 500 map to distinct HTTP responses.
    let root = temp_root("fw-repo-updater-upstream");
    let state_dir = root.join("state");
    let (s, l) = snap_values();
    let snap = Snapshot {
        status: &s.into(),
        providers: &l,
    };

    for (upstream_status, expected_status, expected_code) in [
        (404u16, 404u16, "release_not_found"),
        (429, 429, "upstream_rate_limited"),
        (500, 502, "updater_upstream_unavailable"),
    ] {
        let transport = CountingTransport::with_response(Ok(TransportResponse {
            status: upstream_status,
            body: b"{}".to_vec(),
        }));
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport));
        let resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(resp.status, expected_status);
        assert_eq!(parsed_body(&resp)["error"]["code"], expected_code);
    }

    // URL validator and curl status trailer parser.
    assert!(validate_github_release_url(GITHUB_RELEASES_LATEST_URL));
    assert!(!validate_github_release_url(
        "http://api.github.com/repos/AriJaeKim/orbis/releases/latest"
    ));
    assert!(!validate_github_release_url(
        "https://evil.example/repos/AriJaeKim/orbis/releases/latest"
    ));
    assert!(!validate_github_release_url(
        "https://api.github.com/repos/a/b/c/releases/latest"
    ));
    let split = split_curl_status_trailer(b"{\"tag_name\":\"v0.2.0\"}\n200\n").unwrap();
    assert_eq!(split.status, 200);
    assert_eq!(split.body, b"{\"tag_name\":\"v0.2.0\"}");
    assert!(split_curl_status_trailer(b"no-newline-status").is_err());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn updater_routes_enforce_auth_methods_and_loopback_server_roundtrip() {
    let root = temp_root("fw-repo-updater-http");
    let state_dir = root.join("state");
    let transport = CountingTransport::ok_release("v0.3.0");
    let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
    let (s, l) = snap_values();
    let snap = Snapshot {
        status: &s.into(),
        providers: &l,
    };

    // Missing or wrong token rejected with 401 before touching transport.
    for (method, path) in [
        ("GET", UPDATER_STATUS_PATH),
        ("POST", UPDATER_CHECK_PATH),
        ("POST", UPDATER_REMOVE_PATH),
        ("POST", UPDATER_RESTORE_PATH),
    ] {
        let unauth = route_with_repo_updater(
            &req_bytes(method, path, "", b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(unauth.status, 401);
        let no_cfg = route_with_repo_updater(
            &req_bytes(method, path, "", b""),
            &snap,
            Some(&updater),
            None,
            at_now(),
        );
        assert_eq!(no_cfg.status, 401);
    }

    // Wrong methods get 405 Method Not Allowed.
    assert_eq!(
        route_with_repo_updater(
            &req_bytes("POST", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        )
        .status,
        405
    );
    assert_eq!(
        route_with_repo_updater(
            &req_bytes("GET", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        )
        .status,
        405
    );
    assert_eq!(transport.call_count(), 0);

    // Real LoopbackServer end-to-end socket test: remove -> check returns HTTP/1.1 410 Gone.
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_repo_updater(Arc::clone(&updater));
    let addr = server.local_addr().unwrap();

    let send_http = |req: Vec<u8>| -> String {
        let mut client = TcpStream::connect(addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        client.write_all(&req).unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !server.serve_one(&snap).unwrap() {
            assert!(Instant::now() < deadline, "server timed out");
            thread::sleep(Duration::from_millis(5));
        }
        let mut out = Vec::new();
        client.read_to_end(&mut out).unwrap();
        String::from_utf8(out).unwrap()
    };

    let rm_wire = send_http(req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""));
    assert!(rm_wire.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(rm_wire.contains("\"removed\":true"));

    let check_wire = send_http(req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""));
    assert!(check_wire.starts_with("HTTP/1.1 410 Gone\r\n"));
    assert!(check_wire.contains("\"updater_removed\""));
    assert_eq!(transport.call_count(), 0);

    let _ = fs::remove_dir_all(root);
}
