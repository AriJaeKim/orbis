#[test]
fn remove_restore_idempotency_body_validation_and_pending_journal_rollback_sha() {
    let root = temp_root("fw-repo-updater-edge");
    let state_dir = root.join("state");
    let install_dir = root.join("install");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&install_dir).unwrap();
    let pending_sha = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789";
    // A pending journal in state_dir MUST NOT be misreported as rollback_sha or rollback_binary_sha256.
    fs::write(
        state_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME),
        format!(r#"{{"original_sha256":"{pending_sha}"}}"#),
    )
    .unwrap();

    let transport = CountingTransport::ok_release("v0.2.0");
    let updater_no_install = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
    let (s, l) = snap_values();
    let snap = Snapshot {
        status: &s.into(),
        providers: &l,
    };

    let no_install_resp = route_with_repo_updater(
        &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater_no_install),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(no_install_resp.status, 200);
    let no_install_body = parsed_body(&no_install_resp);
    assert!(no_install_body["rollback_sha"].is_null());
    assert!(no_install_body.get("rollback_binary_sha256").is_none());

    // When install_dir is explicitly configured, pending journal exposes rollback_binary_sha256
    // without conflating it with git commit rollback_sha.
    fs::write(
        install_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME),
        format!(r#"{{"original_sha256":"{pending_sha}"}}"#),
    )
    .unwrap();
    let updater = Arc::new(
        RepoUpdater::with_transport(&state_dir, transport.clone()).with_install_dir(&install_dir),
    );

    // GET and HEAD expose rollback_binary_sha256 from install_dir pending journal; HEAD omits body.
    let get_resp = route_with_repo_updater(
        &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(get_resp.status, 200);
    let get_body = parsed_body(&get_resp);
    assert!(get_body["rollback_sha"].is_null());
    assert_eq!(get_body["rollback_binary_sha256"], pending_sha);

    let head_resp = route_with_repo_updater(
        &req_bytes("HEAD", UPDATER_STATUS_PATH, &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(head_resp.status, 200);
    assert!(head_resp.body.is_empty());

    // Query params and non-empty JSON bodies are rejected with 400.
    let bad_query = route_with_repo_updater(
        &req_bytes("GET", "/v1/updater/status?extra=1", &auth_hdr(), b""),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(bad_query.status, 400);
    assert_eq!(
        parsed_body(&bad_query)["error"]["code"],
        "unknown_query_parameter"
    );

    let extra_body = b"{\"unexpected\":true}";
    let extra_hdr = format!("{}Content-Length: {}\r\n", auth_hdr(), extra_body.len());
    let bad_body = route_with_repo_updater(
        &req_bytes("POST", UPDATER_CHECK_PATH, &extra_hdr, extra_body),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(bad_body.status, 400);
    assert_eq!(parsed_body(&bad_body)["error"]["code"], "invalid_request");

    // Empty JSON object `{}` is accepted for POST endpoints, and remove/restore are idempotent.
    let empty_obj = b"{}";
    let empty_hdr = format!("{}Content-Length: {}\r\n", auth_hdr(), empty_obj.len());
    let rm1 = route_with_repo_updater(
        &req_bytes("POST", UPDATER_REMOVE_PATH, &empty_hdr, empty_obj),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    let rm2 = route_with_repo_updater(
        &req_bytes("POST", UPDATER_REMOVE_PATH, &empty_hdr, empty_obj),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(rm1.status, 200);
    assert_eq!(rm2.status, 200);
    assert_eq!(parsed_body(&rm2)["cleared_schedules"], 0);

    let rs1 = route_with_repo_updater(
        &req_bytes("POST", UPDATER_RESTORE_PATH, &empty_hdr, empty_obj),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    let rs2 = route_with_repo_updater(
        &req_bytes("POST", UPDATER_RESTORE_PATH, &empty_hdr, empty_obj),
        &snap,
        Some(&updater),
        Some(&bearer()),
        at_now(),
    );
    assert_eq!(rs1.status, 200);
    assert_eq!(rs2.status, 200);
    assert_eq!(transport.call_count(), 0);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn remove_preserves_lookalike_user_schedules() {
    let root = temp_root("fw-repo-updater-lookalike");
    let state_dir = root.join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
    let now_ms = at_now().timestamp_millis();

    seed_schedule_with_id(
        &schedules_path,
        "fw-updater",
        "Owned updater",
        "Run POST /v1/updater/check",
        now_ms,
    );
    seed_schedule_with_id(
        &schedules_path,
        "auto-updates-weekly",
        "Auto update docs",
        "Auto update docs weekly",
        now_ms,
    );
    seed_schedule_with_id(
        &schedules_path,
        "updater-custom",
        "Updater check notes",
        "Review repo_updater and /v1/updater/check docs",
        now_ms,
    );
    seed_schedule_with_id(
        &schedules_path,
        "fw-updater-notes",
        "Fleet-Watch update notes",
        "Summarize fw-updater release notes",
        now_ms,
    );

    let store = ScheduleStore::open(&schedules_path).unwrap();
    let access = ScheduleAccess::Ready(Arc::new(ScheduleService::new(
        store,
        Box::new(RecordOnlyDispatcher),
    )));
    let updater = RepoUpdater::with_transport(&state_dir, CountingTransport::ok_release("v0.2.0"));

    let res = updater.remove(Some(&access), at_now()).unwrap();
    assert_eq!(res.cleared_schedules, 1);
    assert_eq!(res.deleted_schedule_ids, vec!["fw-updater".to_string()]);

    let remaining_ids: Vec<String> = access
        .service()
        .unwrap()
        .store()
        .list()
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(
        remaining_ids,
        vec![
            "auto-updates-weekly".to_string(),
            "fw-updater-notes".to_string(),
            "updater-custom".to_string(),
        ]
    );

    let _ = fs::remove_dir_all(root);
}

#[test]
fn remove_does_not_block_behind_slow_check_and_prevents_stale_state_write() {
    struct BlockingTransport {
        state: Mutex<(bool, bool)>, // (entered, released)
        cvar: Condvar,
    }

    impl GitHubReleaseTransport for BlockingTransport {
        fn get_latest_release(&self, _url: &str) -> Result<TransportResponse, String> {
            let mut guard = self.state.lock().unwrap();
            guard.0 = true;
            self.cvar.notify_all();
            while !guard.1 {
                guard = self.cvar.wait(guard).unwrap();
            }
            let body = serde_json::to_vec(&json!({
                "tag_name": "v9.9.9",
                "name": "Orbis v9.9.9",
                "html_url": "https://github.com/AriJaeKim/orbis/releases/tag/v9.9.9",
                "draft": false,
                "prerelease": false,
            }))
            .unwrap();
            Ok(TransportResponse { status: 200, body })
        }
    }

    let root = temp_root("fw-repo-updater-concurrent");
    let state_dir = root.join("state");
    fs::create_dir_all(&state_dir).unwrap();

    let transport = Arc::new(BlockingTransport {
        state: Mutex::new((false, false)),
        cvar: Condvar::new(),
    });
    let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));

    let updater_bg = Arc::clone(&updater);
    let handle = thread::spawn(move || updater_bg.check(at_now()));

    // Wait until check() is inside the blocking transport call (with lock released).
    {
        let mut guard = transport.state.lock().unwrap();
        while !guard.0 {
            guard = transport.cvar.wait(guard).unwrap();
        }
    }

    // remove() must complete immediately without waiting for the blocked transport.
    let remove_res = updater.remove(None, at_now()).unwrap();
    assert!(remove_res.removed);
    assert!(!remove_res.enabled);

    // Unblock the in-flight transport call; check() must re-check tombstone and fail with Removed.
    {
        let mut guard = transport.state.lock().unwrap();
        guard.1 = true;
        transport.cvar.notify_all();
    }

    let check_res = handle.join().unwrap();
    assert!(matches!(check_res, Err(RepoUpdaterError::Removed)));
    assert!(!updater.state_path().exists());

    let _ = fs::remove_dir_all(root);
}

#[test]
fn loopback_server_with_rw_options_wires_install_dir_for_rollback_binary_sha256() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::{Duration, Instant};

    let root = temp_root("fw-repo-updater-rw-install-dir");
    let daemon_dir = root.join("daemon");
    let skill_dir = root.join("skill");
    let bin_dir = skill_dir.join("bin");
    fs::create_dir_all(&daemon_dir).unwrap();
    fs::create_dir_all(&bin_dir).unwrap();

    let pending_sha = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    fs::write(
        bin_dir.join(UPDATER_PENDING_JOURNAL_FILE_NAME),
        format!(r#"{{"original_sha256":"{pending_sha}"}}"#),
    )
    .unwrap();

    let server = crate::http::LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon_dir, skill_dir);
    let addr = server.local_addr().unwrap();
    let request = req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b"");
    let client = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        stream.write_all(&request).unwrap();
        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).unwrap();
        bytes
    });
    let (s, l) = snap_values();
    let snap = Snapshot { status: &s.into(), providers: &l };
    let until = Instant::now() + Duration::from_secs(2);
    while !client.is_finished() && Instant::now() < until {
        server.serve_one(&snap).unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    let raw = String::from_utf8(client.join().unwrap()).unwrap();
    let (_, body_str) = raw.split_once("\r\n\r\n").unwrap();
    let body: Value = serde_json::from_str(body_str).unwrap();
    assert_eq!(body["rollback_binary_sha256"], pending_sha);

    let _ = fs::remove_dir_all(root);
}
