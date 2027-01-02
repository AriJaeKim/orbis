    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_standalone_cutover_paths};
    use chrono::Duration as ChronoDuration;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};

    const TEST_TOKEN: &str = "fw-test-cutover-token-0123456789abcdef01";
    const WRONG_TOKEN: &str = "fw-wrong-cutover-token-0123456789abcdef0";
    const EXPECTED_PROVIDER_COUNT: usize = 3;
    const EXPECTED_ACTIVE_SCHEDULES: usize = 2;
    const EXPECTED_TOTAL_SCHEDULES: usize = 3;
    const EXPECTED_UNMIGRATED_SCHEDULES: usize = 2;
    const STALE_OFFSET_SECS: i64 = 600;
    const FRESH_OFFSET_SECS: i64 = 10;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "fw-standalone-cutover-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn write_file(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(path, content).expect("write fixture file");
    }

    fn fresh_snapshot(now: DateTime<Utc>) -> Value {
        let stamp = (now - ChronoDuration::seconds(FRESH_OFFSET_SECS)).to_rfc3339();
        json!({
            "snapshot_at": stamp,
            "updated_at": stamp,
            "pid": 1234
        })
    }

    fn stale_snapshot(now: DateTime<Utc>) -> Value {
        let stamp = (now - ChronoDuration::seconds(STALE_OFFSET_SECS)).to_rfc3339();
        json!({
            "snapshot_at": stamp,
            "updated_at": stamp,
            "pid": 1234
        })
    }

    fn http_req(method: &str, path: &str, auth_header: &str) -> Vec<u8> {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth_header}\r\n").into_bytes()
    }

    fn populate_clean_native_auth(home: &Path) {
        // Secret-looking content inside auth files must NEVER be read or leaked.
        write_file(
            &home.join(".claude/.credentials.json"),
            concat!(r#"{"token":"sk-ant-"#, r#"api03-supersecretvalue1234567890"}"#),
        );
        write_file(
            &home.join(".codex/auth.json"),
            concat!(
                r#"{"access_token":""#,
                r#"sk-proj-"#,
                r#"supersecretvalue1234567890"}"#,
            ),
        );
        write_file(
            &home.join(".antigravity/auth.json"),
            concat!(
                r#"{"api_key":""#,
                r#"AIzaSy"#,
                r#"SuperSecretValue1234567890"}"#,
            ),
        );
    }

    #[test]
    fn all_ready_temp_env_returns_ready_true_and_redacts_home_paths() {
        let tmp = TempDirGuard::new("all-ready");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({
                "version": 1,
                "items": [
                    {
                        "id": "sched-clean-1",
                        "name": "Morning Brief",
                        "prompt": "Summarize git status and open PRs via fw-daemon.",
                        "status": "active"
                    },
                    {
                        "id": "sched-clean-2",
                        "name": "Quota Poll",
                        "prompt": "Check /v1/pacing and log status.",
                        "status": "active"
                    },
                    {
                        "id": "sched-paused-legacy",
                        "name": "Old Paused",
                        "prompt": "Uses delegate_task but is paused.",
                        "status": "paused"
                    }
                ]
            }))
            .expect("serialize schedules"),
        );

        let web_ui = home.join(".fleet-watch/web/index.html");
        write_file(&web_ui, "<!doctype html><html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home.clone()),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert_eq!(report.schema_version, SCHEMA_VERSION);
        assert!(report.ready, "expected ready, blockers: {:?}", report.blockers);
        assert_eq!(report.verdict, "ready");
        assert!(report.blockers.is_empty());

        assert_eq!(report.providers.status, "pass");
        assert_eq!(report.providers.audited_count, EXPECTED_PROVIDER_COUNT);
        assert_eq!(
            report.providers.independent_count,
            Some(EXPECTED_PROVIDER_COUNT)
        );

        assert_eq!(report.schedules.status, "pass");
        assert_eq!(report.schedules.file_present, Some(true));
        assert_eq!(report.schedules.total_schedules, Some(EXPECTED_TOTAL_SCHEDULES));
        assert_eq!(
            report.schedules.active_schedules,
            Some(EXPECTED_ACTIVE_SCHEDULES)
        );
        assert_eq!(
            report.schedules.migrated_active_schedules,
            Some(EXPECTED_ACTIVE_SCHEDULES)
        );
        assert_eq!(report.schedules.unmigrated_active_schedules, Some(ZERO_COUNT));
        assert!(report.schedules.unmigrated_schedule_ids.is_empty());
        assert!(report.schedules.detected_t3_markers.is_empty());

        assert_eq!(report.daemon.status, "pass");
        assert_eq!(report.daemon.heartbeat_fresh, Some(true));
        assert_eq!(report.daemon.web_ui_present, Some(true));
        assert_eq!(
            report.daemon.web_ui_path.as_deref(),
            Some("~/.fleet-watch/web/index.html")
        );

        // Verify neither raw home directory nor any secret content appears in serialized JSON.
        let serialized = serde_json::to_string(&report).expect("serialize report");
        let home_str = home.to_string_lossy();
        assert!(!serialized.contains(home_str.as_ref()));
        assert!(!serialized.contains("sk-ant-api03"));
        assert!(!serialized.contains("sk-proj-"));
        assert!(!serialized.contains("AIzaSy"));
    }

    #[test]
    fn t3_userdata_auth_detected_blocks_cutover() {
        let tmp = TempDirGuard::new("t3-auth");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);
        // Simulate codex still having auth inside ~/.t3/userdata.
        write_file(
            &home.join(".t3/userdata/providers/codex/auth.json"),
            r#"{"token":"secret"}"#,
        );

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({ "version": 1, "items": [] })).expect("schedules"),
        );
        let web_ui = home.join(".fleet-watch/index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.providers.status, "fail");
        assert_eq!(report.providers.independent_count, Some(2));

        let codex = report
            .providers
            .items
            .iter()
            .find(|p| p.provider_id == "codex")
            .expect("codex item");
        assert_eq!(codex.status, "fail");
        assert_eq!(codex.t3_userdata_auth_detected, Some(true));
        assert_eq!(codex.t3_independent, Some(false));
        assert_eq!(
            codex.t3_userdata_path.as_deref(),
            Some("~/.t3/userdata/providers/codex")
        );

        assert!(
            report
                .blockers
                .iter()
                .any(|b| b.subject.as_deref() == Some("codex")
                    && (b.code == "provider_uses_t3_userdata"
                        || b.code == "provider_inspected_path_depends_on_t3_userdata")),
            "expected codex T3 userdata blocker, got: {:?}",
            report.blockers
        );
    }

    #[test]
    fn unmigrated_t3_schedule_prompts_detected_and_reported() {
        let tmp = TempDirGuard::new("unmigrated-schedules");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);

        let schedules_path = tmp.path.join("daemon").join(SCHEDULES_FILE_NAME);
        write_file(
            &schedules_path,
            &serde_json::to_string(&json!({
                "version": 1,
                "items": [
                    {
                        "id": "sched-legacy-1",
                        "name": "T3 Relay",
                        "prompt": "Call t3_thread_send to mcp:launch:abc123 and delegate_task.",
                        "status": "active"
                    },
                    {
                        "id": "sched-legacy-2",
                        "name": "T3 Scheduler",
                        "prompt": "Inspect list_scheduled_tasks and schedule_task.",
                        "status": "active"
                    },
                    {
                        "id": "sched-clean",
                        "name": "Native",
                        "prompt": "Run fw-daemon verify.",
                        "status": "active"
                    }
                ]
            }))
            .expect("serialize schedules"),
        );
        let web_ui = home.join(".fleet-watch/index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: Some(home),
            schedules_path: Some(schedules_path),
            web_ui_index_path: Some(web_ui),
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "blocked");
        assert_eq!(report.schedules.status, "fail");
        assert_eq!(
            report.schedules.active_schedules,
            Some(EXPECTED_TOTAL_SCHEDULES)
        );
        assert_eq!(report.schedules.migrated_active_schedules, Some(1));
        assert_eq!(
            report.schedules.unmigrated_active_schedules,
            Some(EXPECTED_UNMIGRATED_SCHEDULES)
        );
        assert_eq!(
            report.schedules.unmigrated_schedule_ids,
            vec!["sched-legacy-1".to_owned(), "sched-legacy-2".to_owned()]
        );
        for marker in T3_ONLY_SCHEDULE_MARKERS {
            assert!(
                report
                    .schedules
                    .detected_t3_markers
                    .iter()
                    .any(|m| m == marker),
                "expected marker {marker} in {:?}",
                report.schedules.detected_t3_markers
            );
        }
        assert!(
            report
                .blockers
                .iter()
                .any(|b| b.code == "unmigrated_schedules_remaining")
        );
    }

    #[test]
    fn missing_files_and_unread_probes_fail_closed_with_unknown_not_zero() {
        let tmp = TempDirGuard::new("missing-unknown");
        let missing_schedules = tmp.path.join("does-not-exist").join(SCHEDULES_FILE_NAME);
        let now = Utc::now();
        let empty_status = json!({});
        let providers_val = json!({});
        let snap = Snapshot {
            status: &empty_status.into(),
            providers: &providers_val,
        };
        let paths = StandaloneCutoverPaths {
            home_dir: None,
            schedules_path: Some(missing_schedules),
            web_ui_index_path: None,
        };

        let report = collect_cutover_readiness(&snap, &paths, now);
        assert!(!report.ready);
        assert_eq!(report.verdict, "unknown");
        assert!(!report.blockers.is_empty());

        // Unknown probes must NEVER be coerced to 0 or false.
        assert_eq!(report.providers.status, "unknown");
        assert_eq!(report.providers.independent_count, None);
        for item in &report.providers.items {
            assert_eq!(item.status, "unknown");
            assert_eq!(item.native_auth_present, None);
            assert_eq!(item.t3_userdata_auth_detected, None);
            assert_eq!(item.t3_independent, None);
        }

        assert_eq!(report.schedules.status, "unknown");
        assert_eq!(report.schedules.file_present, Some(false));
        assert_eq!(report.schedules.total_schedules, None);
        assert_eq!(report.schedules.active_schedules, None);
        assert_eq!(report.schedules.migrated_active_schedules, None);
        assert_eq!(report.schedules.unmigrated_active_schedules, None);
        assert_eq!(
            report.schedules.error.as_deref(),
            Some(ERR_SCHEDULES_MISSING)
        );

        assert_eq!(report.daemon.status, "unknown");
        assert_eq!(report.daemon.heartbeat_fresh, None);
        assert_eq!(report.daemon.heartbeat_age_secs, None);
        assert_eq!(report.daemon.web_ui_present, None);

        // Stale heartbeat + missing web UI file fails closed as blocked.
        let stale = stale_snapshot(now);
        let stale_snap = Snapshot {
            status: &stale.into(),
            providers: &providers_val,
        };
        let stale_paths = StandaloneCutoverPaths {
            home_dir: None,
            schedules_path: None,
            web_ui_index_path: Some(tmp.path.join("missing-ui.html")),
        };
        let stale_report = collect_cutover_readiness(&stale_snap, &stale_paths, now);
        assert!(!stale_report.ready);
        assert_eq!(stale_report.verdict, "blocked");
        assert_eq!(stale_report.daemon.heartbeat_fresh, Some(false));
        assert_eq!(stale_report.daemon.web_ui_present, Some(false));
        assert!(
            stale_report
                .blockers
                .iter()
                .any(|b| b.code == "web_ui_file_missing")
        );
    }

    #[test]
    fn malformed_schedules_json_fails_closed() {
        let tmp = TempDirGuard::new("malformed-schedules");
        let home = tmp.path.join("home");
        fs::create_dir_all(&home).expect("home");
        populate_clean_native_auth(&home);
        let web_ui = home.join("index.html");
        write_file(&web_ui, "<html></html>");

        let now = Utc::now();
        let status = fresh_snapshot(now);
        let providers_val = json!({});
        let snap = Snapshot {
            status: &status.into(),
            providers: &providers_val,
        };

        for (idx, bad_payload) in ["{broken", r#"{"version":1}"#, r#"{"version":1,"items":[42]}"#]
            .into_iter()
            .enumerate()
        {
            let schedules_path = tmp.path.join(format!("bad-{idx}.json"));
            write_file(&schedules_path, bad_payload);
            let paths = StandaloneCutoverPaths {
                home_dir: Some(home.clone()),
                schedules_path: Some(schedules_path),
                web_ui_index_path: Some(web_ui.clone()),
            };
            let report = collect_cutover_readiness(&snap, &paths, now);
            assert!(!report.ready);
            assert_eq!(report.verdict, "blocked");
            assert_eq!(report.schedules.status, "fail");
            assert_eq!(report.schedules.total_schedules, None);
            assert_eq!(report.schedules.active_schedules, None);
            assert_eq!(
                report.schedules.error.as_deref(),
                Some(ERR_SCHEDULES_MALFORMED)
            );
            assert!(
                report
                    .blockers
                    .iter()
                    .any(|b| b.code == ERR_SCHEDULES_MALFORMED)
            );
        }
    }

include!("routes_tests.rs");
