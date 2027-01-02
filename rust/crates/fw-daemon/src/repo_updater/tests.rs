    use super::*;
    use crate::{
        http::{
            BearerToken, LoopbackServer, Snapshot, route_with_repo_updater,
            route_with_repo_updater_and_schedules,
        },
        schedules::{CreateScheduleRequest, RecordOnlyDispatcher, ScheduleCadence, ScheduleService},
        storage::tests::{RedirectFixture, temp_root},
    };
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        sync::{Condvar, atomic::AtomicUsize},
    };

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn snap_values() -> (Value, Value) {
        (json!({"snapshot_at": "2026-12-09T00:00:00Z"}), json!({}))
    }

    fn at_now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-12-09T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn req_bytes(method: &str, target: &str, headers: &str, body: &[u8]) -> Vec<u8> {
        let mut raw =
            format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{headers}\r\n").into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn auth_hdr() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn parsed_body(resp: &Response) -> Value {
        serde_json::from_slice(&resp.body).unwrap()
    }

    fn seed_schedule_with_id(
        schedules_path: &Path,
        id: &str,
        name: &str,
        prompt: &str,
        now_ms: i64,
    ) -> ScheduleRecord {
        let created = {
            let store = ScheduleStore::open(schedules_path).unwrap();
            store
                .create(
                    CreateScheduleRequest {
                        monitor: None,
                        read_only: false, target_node: None,
                        route: Default::default(),
                        actions_mode: Default::default(),
                        backlog_repo: None,
                        core_id: None,
                        name: name.into(),
                        prompt: prompt.into(),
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
                .unwrap()
        };
        let mut persisted: Value =
            serde_json::from_slice(&fs::read(schedules_path).unwrap()).unwrap();
        let items = persisted["items"].as_array_mut().unwrap();
        let entry = items
            .iter_mut()
            .find(|item| item["id"] == created.id)
            .unwrap();
        entry["id"] = Value::String(id.into());
        let updated: ScheduleRecord = serde_json::from_value(entry.clone()).unwrap();
        fs::write(schedules_path, serde_json::to_vec_pretty(&persisted).unwrap()).unwrap();
        updated
    }

    struct CountingTransport {
        calls: AtomicUsize,
        last_url: Mutex<Option<String>>,
        response: Mutex<Result<TransportResponse, String>>,
    }

    impl CountingTransport {
        fn ok_release(tag_name: &str) -> Arc<Self> {
            let body = serde_json::to_vec(&json!({
                "tag_name": tag_name,
                "name": format!("Orbis {tag_name}"),
                "html_url": format!("https://github.com/AriJaeKim/orbis/releases/tag/{tag_name}"),
                "draft": false,
                "prerelease": false,
            }))
            .unwrap();
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                last_url: Mutex::new(None),
                response: Mutex::new(Ok(TransportResponse { status: 200, body })),
            })
        }

        fn with_response(res: Result<TransportResponse, String>) -> Arc<Self> {
            Arc::new(Self {
                calls: AtomicUsize::new(0),
                last_url: Mutex::new(None),
                response: Mutex::new(res),
            })
        }

        fn call_count(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn last_url(&self) -> Option<String> {
            self.last_url.lock().unwrap().clone()
        }
    }

    impl GitHubReleaseTransport for CountingTransport {
        fn get_latest_release(&self, url: &str) -> Result<TransportResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            *self.last_url.lock().unwrap() = Some(url.to_owned());
            self.response.lock().unwrap().clone()
        }
    }

    #[test]
    fn status_returns_defaults_without_network_or_file_writes() {
        let root = temp_root("fw-repo-updater-defaults");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.2.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s.into(),
            providers: &l,
        };

        let resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(resp.status, 200);
        let body = parsed_body(&resp);
        assert_eq!(body["schema_version"], SCHEMA_VERSION);
        assert_eq!(body["enabled"], true);
        assert_eq!(body["removed"], false);
        assert_eq!(body["repo"], DEFAULT_UPDATER_REPO);
        assert_eq!(body["current_version"], env!("CARGO_PKG_VERSION"));
        assert!(body["latest_version"].is_null());
        assert!(body["last_checked_at"].is_null());
        assert!(body["rollback_sha"].is_null());
        assert_eq!(transport.call_count(), 0);
        assert!(!updater.tombstone_path().exists());
        assert!(!updater.state_path().exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn managed_updater_rejects_off_and_unavailable_before_transport() {
        let root = temp_root("managed-updater");
        let transport = CountingTransport::ok_release("v0.4.2");
        let mut updater = RepoUpdater::with_transport(&root, transport.clone());
        updater.policy_path = root.join("policy.json");
        std::fs::write(&updater.policy_path, r#"{"schema_version":1,"organization":"Org","limits":{"updates":{"mode":"off"}}}"#).unwrap();
        assert!(!updater.background_checks_enabled());
        assert!(updater.background_check(at_now()).unwrap().is_none());
        assert!(matches!(updater.check(at_now()), Err(RepoUpdaterError::Managed)));
        updater.remove(None, at_now()).unwrap();
        let restored = updater.restore().unwrap();
        assert!(!restored.removed && !restored.enabled);
        let status = updater.status().unwrap();
        assert!(!status.removed && !status.enabled);
        std::fs::write(&updater.policy_path, "{bad").unwrap();
        assert!(matches!(updater.check(at_now()), Err(RepoUpdaterError::StoreUnavailable(_))));
        assert_eq!(transport.call_count(), 0);
    }

    #[test]
    fn check_parses_latest_release_persists_state_and_hits_github_url() {
        let root = temp_root("fw-repo-updater-check");
        let state_dir = root.join("state");
        let transport = CountingTransport::ok_release("v0.4.2");
        let updater = Arc::new(
            RepoUpdater::with_transport(&state_dir, transport.clone())
                .with_repo_and_version(DEFAULT_UPDATER_REPO, "0.1.0"),
        );
        let rollback = "0123456789abcdef0123456789abcdef01234567";
        updater.set_rollback_sha(Some(rollback)).unwrap();
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s.into(),
            providers: &l,
        };

        let resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(transport.call_count(), 1);
        assert_eq!(
            transport.last_url().as_deref(),
            Some(GITHUB_RELEASES_LATEST_URL)
        );
        let body = parsed_body(&resp);
        assert_eq!(body["enabled"], true);
        assert_eq!(body["removed"], false);
        assert_eq!(body["repo"], DEFAULT_UPDATER_REPO);
        assert_eq!(body["current_version"], "0.1.0");
        assert_eq!(body["latest_version"], "0.4.2");
        assert_eq!(body["last_checked_at"], "2026-12-09T12:00:00Z");
        assert_eq!(body["rollback_sha"], rollback);
        assert_eq!(body["update_available"], true);
        assert_eq!(
            body["release_url"],
            "https://github.com/AriJaeKim/orbis/releases/tag/v0.4.2"
        );

        // Fresh RepoUpdater instance (simulating daemon restart) reads persisted metadata.
        let reloaded = Arc::new(RepoUpdater::with_transport(
            &state_dir,
            CountingTransport::ok_release("v9.9.9"),
        ));
        let status_resp = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&reloaded),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(status_resp.status, 200);
        let status_body = parsed_body(&status_resp);
        assert_eq!(status_body["latest_version"], "0.4.2");
        assert_eq!(status_body["last_checked_at"], "2026-12-09T12:00:00Z");
        assert_eq!(status_body["rollback_sha"], rollback);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn remove_writes_tombstone_clears_update_schedules_and_blocks_all_network_calls() {
        let root = temp_root("fw-repo-updater-remove");
        let state_dir = root.join("state");
        fs::create_dir_all(&state_dir).unwrap();

        // Seed schedules store with an updater-owned schedule and an unrelated user schedule.
        let schedules_path = state_dir.join(SCHEDULES_FILE_NAME);
        let now_ms = at_now().timestamp_millis();
        let updater_sched = seed_schedule_with_id(
            &schedules_path,
            "fw-updater",
            "Fleet-Watch auto-update check",
            "Run POST /v1/updater/check daily",
            now_ms,
        );
        let schedule_store = ScheduleStore::open(&schedules_path).unwrap();
        let keep_sched = schedule_store
            .create(
                CreateScheduleRequest {
                    monitor: None,
                    read_only: false, target_node: None,
                    route: Default::default(),
                    actions_mode: Default::default(),
                    backlog_repo: None,
                    core_id: None,
                    name: "Morning pacing digest".into(),
                    prompt: "Summarize provider pacing".into(),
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
        let schedules = ScheduleAccess::Ready(Arc::new(ScheduleService::new(
            schedule_store,
            Box::new(RecordOnlyDispatcher),
        )));

        let transport = CountingTransport::ok_release("v0.5.0");
        let updater = Arc::new(RepoUpdater::with_transport(&state_dir, transport.clone()));
        let (s, l) = snap_values();
        let snap = Snapshot {
            status: &s.into(),
            providers: &l,
        };

        // 1-button complete removal.
        let remove_resp = route_with_repo_updater_and_schedules(
            &req_bytes("POST", UPDATER_REMOVE_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&schedules),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(remove_resp.status, 200);
        let remove_body = parsed_body(&remove_resp);
        assert_eq!(remove_body["ok"], true);
        assert_eq!(remove_body["enabled"], false);
        assert_eq!(remove_body["removed"], true);
        assert_eq!(remove_body["removed_at"], "2026-12-09T12:00:00Z");
        assert_eq!(remove_body["cleared_schedules"], 1);
        assert_eq!(remove_body["deleted_schedule_ids"], json!(["fw-updater"]));
        assert_eq!(transport.call_count(), 0);

        // Tombstone persisted atomically at <state_dir>/updater-removed.json.
        let tombstone_raw = fs::read(updater.tombstone_path()).unwrap();
        let tombstone: UpdaterTombstone = serde_json::from_slice(&tombstone_raw).unwrap();
        assert_eq!(
            tombstone,
            UpdaterTombstone {
                removed: true,
                removed_at: "2026-12-09T12:00:00Z".into(),
            }
        );

        // Updater schedule cleared while unrelated schedule remains intact.
        let remaining = schedules.service().unwrap().store().list().unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, keep_sched.id);
        assert_ne!(remaining[0].id, updater_sched.id);

        // POST /v1/updater/check MUST return 410 Gone (updater_removed) with ZERO network calls.
        let check_resp = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&updater),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(check_resp.status, 410);
        assert!(
            String::from_utf8_lossy(&check_resp.to_bytes())
                .starts_with("HTTP/1.1 410 Gone\r\n")
        );
        let check_body = parsed_body(&check_resp);
        assert_eq!(check_body["error"]["code"], "updater_removed");
        assert_eq!(transport.call_count(), 0);

        // Background checks MUST also perform ZERO network calls.
        assert!(!updater.background_checks_enabled());
        assert_eq!(updater.background_check(at_now()).unwrap(), None);
        assert_eq!(transport.call_count(), 0);

        // Simulated daemon restart with a brand-new RepoUpdater instance & fresh transport.
        let restart_transport = CountingTransport::ok_release("v0.9.0");
        let restarted = Arc::new(RepoUpdater::with_transport(
            &state_dir,
            restart_transport.clone(),
        ));
        assert!(restarted.is_removed());
        assert!(!restarted.background_checks_enabled());
        assert_eq!(restarted.background_check(at_now()).unwrap(), None);

        let restart_status = route_with_repo_updater(
            &req_bytes("GET", UPDATER_STATUS_PATH, &auth_hdr(), b""),
            &snap,
            Some(&restarted),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(restart_status.status, 200);
        let restart_status_body = parsed_body(&restart_status);
        assert_eq!(restart_status_body["enabled"], false);
        assert_eq!(restart_status_body["removed"], true);
        assert_eq!(restart_status_body["removed_at"], "2026-12-09T12:00:00Z");

        let restart_check = route_with_repo_updater(
            &req_bytes("POST", UPDATER_CHECK_PATH, &auth_hdr(), b""),
            &snap,
            Some(&restarted),
            Some(&bearer()),
            at_now(),
        );
        assert_eq!(restart_check.status, 410);
        assert_eq!(parsed_body(&restart_check)["error"]["code"], "updater_removed");
        assert_eq!(restart_transport.call_count(), 0);

        let _ = fs::remove_dir_all(root);
    }

include!("schedules_tests.rs");

include!("restore_tests.rs");

#[test]
fn channel_policy_rejects_prerelease_malformed_flags_and_dev_tags_on_stable() {
    for body in [
        json!({"tag_name": "v2.0.0-rc.1", "draft": false, "prerelease": false}),
        json!({"tag_name": "v2.0.0", "draft": false, "prerelease": true}),
        json!({"tag_name": "v2.0.0", "draft": true, "prerelease": false}),
        json!({"tag_name": "v2.0.0", "draft": "false", "prerelease": false}),
        json!({"tag_name": "v2.0.0", "draft": false, "prerelease": 1}),
        json!({"tag_name": "dev-nightly", "draft": false, "prerelease": false}),
        json!({"tag_name": "not-semver", "draft": false, "prerelease": false}),
    ] {
        let bytes = serde_json::to_vec(&body).unwrap();
        assert!(
            matches!(
                parse_github_release(&bytes),
                Err(RepoUpdaterError::InvalidReleasePayload(_))
            ),
            "stable feed must reject {body}"
        );
    }

    // Valid stable succeeds.
    let ok = serde_json::to_vec(&json!({
        "tag_name": "v1.9.0",
        "draft": false,
        "prerelease": false,
    }))
    .unwrap();
    assert_eq!(parse_github_release(&ok).unwrap().version, "1.9.0");

    // Explicit dev channel accepts prerelease SemVer but still rejects drafts.
    let rc = serde_json::to_vec(&json!({
        "tag_name": "v2.0.0-rc.1",
        "draft": false,
        "prerelease": true,
    }))
    .unwrap();
    assert_eq!(
        parse_github_release_for_channel(&rc, ReleaseChannel::Dev)
            .unwrap()
            .version,
        "2.0.0-rc.1"
    );
}

#[test]
fn channel_policy_isolates_dev_cache_and_hides_ineligible_cached_notice() {
    let root = temp_root("fw-repo-updater-channel-cache");
    let state_dir = root.join("state");

    // Seed a legacy top-level stable notice with an RC version (simulates polluted cache).
    fs::create_dir_all(&state_dir).unwrap();
    fs::write(
        state_dir.join(UPDATER_STATE_FILE_NAME),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "latest_version": "2.0.0-rc.1",
            "last_checked_at": "2026-12-09T12:00:00Z",
            "release_url": "https://github.com/AriJaeKim/orbis/releases/tag/v2.0.0-rc.1"
        }))
        .unwrap(),
    )
    .unwrap();
    let stable = RepoUpdater::with_transport(&state_dir, CountingTransport::ok_release("v1.9.0"))
        .with_repo_and_version(DEFAULT_UPDATER_REPO, "1.0.0");
    let initial = stable.status().unwrap();
    assert!(initial.latest_version.is_none(), "stable must hide cached RC");
    assert!(initial.update_available.is_none());

    // Record a stable 1.9.0 check.
    assert_eq!(stable.check(at_now()).unwrap().latest_version.as_deref(), Some("1.9.0"));

    // Run a dev check on shared state with 2.0.0-rc.1.
    let dev_body = serde_json::to_vec(&json!({
        "tag_name": "v2.0.0-rc.1",
        "draft": false,
        "prerelease": true,
        "html_url": "https://github.com/AriJaeKim/orbis/releases/tag/v2.0.0-rc.1"
    }))
    .unwrap();
    let dev = RepoUpdater::with_transport(
        &state_dir,
        CountingTransport::with_response(Ok(TransportResponse { status: 200, body: dev_body })),
    )
    .with_repo_and_version(DEFAULT_UPDATER_REPO, "1.0.0")
    .with_channel(ReleaseChannel::Dev);
    assert_eq!(dev.check(at_now()).unwrap().latest_version.as_deref(), Some("2.0.0-rc.1"));

    // Stable cache remains untouched at 1.9.0 on shared state.
    assert_eq!(stable.status().unwrap().latest_version.as_deref(), Some("1.9.0"));
    assert_eq!(dev.status().unwrap().latest_version.as_deref(), Some("2.0.0-rc.1"));

    // updater-state.json must deserialize cleanly into a strict v1-only struct (rollback safety).
    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct StrictV1UpdaterState {
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        schema_version: u8,
        latest_version: Option<String>,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        last_checked_at: Option<String>,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        rollback_sha: Option<String>,
        #[allow(dead_code, reason = "frozen legacy schema: unread fields still enforce deny_unknown_fields rollback compatibility")]
        release_url: Option<String>,
    }
    let state_bytes = fs::read(stable.state_path()).unwrap();
    let v1: StrictV1UpdaterState = serde_json::from_slice(&state_bytes)
        .expect("updater-state.json must remain strictly v1-compatible");
    assert_eq!(v1.latest_version.as_deref(), Some("1.9.0"));
    assert!(stable.channel_notices_path().is_file());

    // remove() and restore() must filter ineligible cached notices for the active channel.
    let rc_only_root = temp_root("fw-repo-updater-remove-restore-filter");
    let rc_only_state = rc_only_root.join("state");
    fs::create_dir_all(&rc_only_state).unwrap();
    fs::write(
        rc_only_state.join(UPDATER_STATE_FILE_NAME),
        serde_json::to_vec_pretty(&json!({
            "schema_version": 1,
            "latest_version": "2.0.0-rc.1",
            "last_checked_at": "2026-12-09T12:00:00Z",
            "release_url": "https://github.com/AriJaeKim/orbis/releases/tag/v2.0.0-rc.1"
        }))
        .unwrap(),
    )
    .unwrap();
    let stable_rc = RepoUpdater::with_transport(&rc_only_state, CountingTransport::ok_release("v1.9.0"))
        .with_repo_and_version(DEFAULT_UPDATER_REPO, "1.0.0");
    let removed = stable_rc.remove(None, at_now()).unwrap();
    assert!(removed.latest_version.is_none(), "remove() must hide ineligible RC notice");
    assert!(removed.last_checked_at.is_none());
    let restored = stable_rc.restore().unwrap();
    assert!(restored.latest_version.is_none(), "restore() must hide ineligible RC notice");
    assert!(restored.last_checked_at.is_none());

    let _ = fs::remove_dir_all(rc_only_root);
    let _ = fs::remove_dir_all(root);
}
