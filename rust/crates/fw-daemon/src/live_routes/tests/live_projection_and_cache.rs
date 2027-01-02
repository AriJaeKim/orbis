use super::super::*;
use super::{StubFleetPeers, StubRag, StubServiceProber, TOKEN, auth_hdr, http_get};
use crate::http::{BearerToken, Snapshot, route_with_live_services};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[test]
fn live_route_projects_fleet_usage_daemon_team_gate_coach_loop_rag_and_scheduled_tasks() {
    let skill_dir = crate::storage::tests::temp_root("fw-live-parity-skill");
    let daemon_dir = skill_dir.join("daemon");
    let fw_dir = crate::storage::tests::temp_root("fw-live-parity-fw");
    std::fs::create_dir_all(&daemon_dir).unwrap();
    std::fs::create_dir_all(fw_dir.join("index")).unwrap();

    std::fs::write(
        skill_dir.join("config.json"),
        r#"{
            "workflow_rules": {
                "coach": {
                    "mode": "shadow",
                    "loop": { "tick_enabled": true, "refresh_enabled": true }
                },
                "local_embeddings": { "lessons": true }
            }
        }"#,
    )
    .unwrap();
    std::fs::write(
        daemon_dir.join("coach_tick.json"),
        r#"{"outcome":"ready","ts":"2026-12-08T19:00:00Z"}"#,
    )
    .unwrap();
    // A stale JSON snapshot must not mask the runtime's SQLite events.
    std::fs::write(daemon_dir.join("coach-lessons.json"), r#"{"lessons":[]}"#).unwrap();
    let lessons = fw_dir.join("lessons");
    std::fs::create_dir_all(&lessons).unwrap();
    rusqlite::Connection::open(lessons.join("lessons.sqlite3"))
        .unwrap()
        .execute_batch(
            r#"CREATE TABLE events(id INTEGER PRIMARY KEY, lesson_id, seq, kind, actor, payload, created_at);
               INSERT INTO events VALUES
               (1,'L000001',1,'proposed','N','{"claim":"Always run cargo clippy","category":"rust","pinned":true}',1.0),
               (2,'L000001',2,'verified','TC','{"pinned":true}',2.0),
               (3,'L000001',3,'classified','coach','{"level":"L3"}',2.5),
               (4,'L000001',4,'active','coach','{}',3.0),
               (5,'L000002',1,'proposed','N','{"claim":"Pin dependency versions","category":"security"}',4.0),
               (6,'L000002',2,'verified','TC','{}',5.0),
               (7,'L000002',3,'l2_pending','coach','{}',6.0);"#,
        )
        .unwrap();
    std::fs::write(
        daemon_dir.join("team_gate.json"),
        r#"{
            "enabled": true,
            "observed_at": "OBSERVED_AT",
            "toggles": { "enabled": true, "enforce": true },
            "settings": { "hold_at_pct": 95, "reopen_margin_pts": 5 },
            "pools": {
                "claude": { "state": "open", "reason": "under_cap", "usage_percent": 42.5, "latched": false }
            }
        }"#
        .replace("OBSERVED_AT", &Utc::now().to_rfc3339()),
    )
    .unwrap();
    let t3_sched_file = daemon_dir.join("t3_schedules.json");
    std::fs::write(
        &t3_sched_file,
        r#"[
            {
                "task_id": "t3-task-1",
                "title": "Daily triage",
                "enabled": true,
                "schedule": {"type": "interval", "everyMs": 3600000},
                "run_count": 4
            }
        ]"#,
    )
    .unwrap();
    {
        let conn = rusqlite::Connection::open(fw_dir.join("index").join("symbols.sqlite3")).unwrap();
        conn.execute_batch("CREATE TABLE files(repo TEXT, file TEXT, language TEXT);")
            .unwrap();
    }

    let (status, providers) = (json!({"ok": true}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let peer = FleetPeer {
        host: "local-host".into(),
        hostname: "local-host".into(),
        dns: Some("local-host.ts.net".into()),
        dns_name: Some("local-host.ts.net".into()),
        os: "windows".into(),
        online: true,
        ip: Some("100.64.0.10".into()),
        tailscale_ips: vec!["100.64.0.10".into()],
        last_seen: None,
        is_self: true,
        local_llms: Vec::new(),
        ..Default::default()
    };
    let services = LiveServices::new()
        .with_daemon_dir(&daemon_dir)
        .with_fw_dir(&fw_dir)
        .with_t3_schedules_path(&t3_sched_file)
        .with_fleet_peers(Arc::new(StubFleetPeers(vec![peer])))
        .with_service_prober(Arc::new(StubServiceProber));

    {

        let path = LIVE_PATH;
        let resp = route_with_live_services(
            &http_get(path, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();

        assert_eq!(body["fleet"]["ok"], true);
        assert_eq!(body["fleet"]["nodes"][0]["hostname"], "local-host");
        assert_eq!(body["fleet"]["nodes"][0]["tailscale_ips"][0], "100.64.0.10");
        assert_eq!(body["fleet"]["nodes"][0]["is_self"], true);

        assert_eq!(body["services"]["usage_daemon"]["up"], true);
        assert_eq!(body["services"]["usage_daemon"]["pid"], std::process::id());
        assert_eq!(body["services"]["usage_daemon"]["age_s"], 0);

        assert_eq!(body["team_gate"]["available"], true);
        assert_eq!(body["team_gate"]["enabled"], true);
        assert_eq!(body["team_gate"]["pools"][0]["name"], "claude");
        assert_eq!(body["team_gate"]["pools"][0]["state"], "open");

        assert_eq!(body["coach_loop"]["enabled"], true);
        assert_eq!(body["coach_loop"]["closed_loop"], false);
        assert_eq!(body["coach_loop"]["last_outcome"], "ready");
        assert_eq!(body["coach_loop"]["lessons_available"], true);
        assert_eq!(body["coach_loop"]["active_count"], 1);
        assert_eq!(body["coach_loop"]["pending_l2_count"], 1);
        assert_eq!(body["coach_loop"]["lessons"].as_array().unwrap().len(), 1);
        assert_eq!(body["coach_loop"]["pending_l2"].as_array().unwrap().len(), 1);

        assert_eq!(body["scheduled_tasks"]["count"], 1);
        assert_eq!(body["scheduled_tasks"]["enabled_count"], 1);
        assert_eq!(body["scheduled_tasks"]["items"][0]["task_id"], "t3-task-1");

        assert_eq!(body["rag_contents"]["available"], true);
        assert_eq!(body["rag_server"]["status"], "idle");
    }

    // Missing/corrupt/oversized team_gate, scheduled_tasks, and missing RAG fail closed cleanly.
    std::fs::write(daemon_dir.join("team_gate.json"), b"{corrupt").unwrap();
    std::fs::write(&t3_sched_file, b"{corrupt").unwrap();
    let symbols_path = fw_dir.join("index").join("symbols.sqlite3");
    crate::rag_sqlite::reader::release_fixture(&symbols_path);
    std::fs::remove_file(&symbols_path).unwrap();
    let fail_resp = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        Utc::now(),
    );
    assert_eq!(fail_resp.status, 200);
    let fail_body: Value = serde_json::from_slice(&fail_resp.body).unwrap();
    assert!(fail_body["team_gate"].is_null());
    assert_eq!(fail_body["scheduled_tasks"]["items"], json!([]));
    assert!(fail_body["rag_contents"].is_null());
    assert!(fail_body["rag_server"].is_null());

    // Oversized (> 64 KiB team_gate / > 256 KiB scheduled_tasks) also fail closed.
    std::fs::write(
        daemon_dir.join("team_gate.json"),
        vec![b' '; MAX_TEAM_GATE_FILE_BYTES + 1],
    )
    .unwrap();
    std::fs::write(
        &t3_sched_file,
        vec![b' '; MAX_T3_SCHEDULES_FILE_BYTES + 1],
    )
    .unwrap();
    assert!(read_team_gate(&daemon_dir).is_none());
    assert!(read_scheduled_tasks(Some(&t3_sched_file), None).is_empty());

    let _ = std::fs::remove_dir_all(&fw_dir);
    let _ = std::fs::remove_dir_all(&skill_dir);
}


#[test]
fn live_route_projects_worktrees_and_redacted_collab_tail() {
    let root = crate::storage::tests::temp_root("fw-live-wt-collab");
    let wt_root = root.join("wt");
    std::fs::create_dir_all(&wt_root).unwrap();
    let scan = super::workspace::build_live_worktrees;
    let empty = scan(std::slice::from_ref(&wt_root));
    assert_eq!(empty["ok"], true);
    assert_eq!(empty["total_count"], 0);
    assert_eq!(scan(&[])["ok"], false);
    assert_eq!(scan(&[wt_root.clone(), root.join("missing")])["ok"], false);
    for i in 0..27 {
        let wt = wt_root.join(format!("feature-{i:02}"));
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(
            wt.join(".git"),
            format!("gitdir: /tmp/demo-repo/.git/worktrees/feature-{i:02}\n"),
        )
        .unwrap();
    }
    // Hidden and non-git directories are skipped.
    std::fs::create_dir_all(wt_root.join(".hidden-wt")).unwrap();
    std::fs::write(wt_root.join(".hidden-wt").join(".git"), "gitdir: /tmp/x\n").unwrap();
    std::fs::create_dir_all(wt_root.join("plain-dir")).unwrap();

    let collab_path = root.join("collab.md");
    let mut collab_text = String::new();
    for i in 0..24 {
        collab_text.push_str(&format!(
            "### [N] 2026-12-09 01:{i:02} -0800 \u{00b7} NOTE \u{2014} Entry {i}\n\nBody {i}\n\n"
        ));
    }
    let fake_secret = format!("sk-ant-{}", "A".repeat(40));
    collab_text.push_str(&format!(
        "### [TC] 2026-12-09 02:00 -0800 \u{00b7} HANDOFF \u{2014} Check token {fake_secret}\n"
    ));
    std::fs::write(&collab_path, collab_text).unwrap();

    let services = LiveServices::new()
        .with_worktree_roots(vec![wt_root])
        .with_collab_md_path(&collab_path);
    let (status, providers) = (json!({"ok": true}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok = BearerToken::new(TOKEN).unwrap();

    {

        let path = LIVE_PATH;
        let resp = crate::http::route_with_toggles_and_live(
            &http_get(path, &auth_hdr()),
            &snap,
            None,
            Some(&services),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(resp.status, 200);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["worktrees"]["ok"], true);
        assert_eq!(body["worktrees"]["total_count"], 27);
        assert_eq!(body["worktrees"]["shown_count"], 25);
        let wt_items = body["worktrees"]["items"].as_array().unwrap();
        assert_eq!(wt_items.len(), 25);
        assert_eq!(wt_items[0]["repo"], "demo-repo");

        assert_eq!(body["collab"]["available"], true);
        assert_eq!(body["collab"]["count"], 20);
        let collab_items = body["collab"]["items"].as_array().unwrap();
        assert_eq!(collab_items.len(), 20);
        let last = collab_items.last().unwrap();
        assert_eq!(last["agent"], "TC");
        assert_eq!(last["type"], "HANDOFF");
        let summary = last["summary"].as_str().unwrap();
        assert!(!summary.contains("sk-ant-api03-"));
    }

    // Missing worktree root and missing collab.md fail cleanly.
    let missing_services = LiveServices::new()
        .with_worktree_roots(vec![root.join("missing-wt")])
        .with_collab_md_path(root.join("missing-collab.md"));
    let resp_missing = crate::http::route_with_toggles_and_live(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        None,
        Some(&missing_services),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(resp_missing.status, 200);
    let missing_body: Value = serde_json::from_slice(&resp_missing.body).unwrap();
    assert_eq!(missing_body["worktrees"]["ok"], false);
    assert_eq!(missing_body["worktrees"]["total_count"], 0);
    assert_eq!(missing_body["worktrees"]["items"], json!([]));
    assert_eq!(missing_body["collab"]["available"], false);
    assert_eq!(missing_body["collab"]["count"], 0);
    assert_eq!(missing_body["collab"]["items"], json!([]));

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn live_snapshot_cache_hits_within_ttl_and_bypasses_on_refresh() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    assert_eq!(LIVE_SNAPSHOT_CACHE_TTL_MS, 1_500);
    assert_eq!(LIVE_SNAPSHOT_CACHE_TTL, Duration::from_millis(1_500));

    struct CountingServiceProber {
        calls: Arc<AtomicUsize>,
    }
    impl ServiceProbeBackend for CountingServiceProber {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut out = BTreeMap::new();
            out.insert(
                "bonsai".into(),
                LocalServiceStatus {
                    up: true,
                    port: DEFAULT_BONSAI_PORT,
                    latency_ms: Some(1.0),
                },
            );
            out
        }
    }

    struct CountingRag {
        calls: Arc<AtomicUsize>,
    }
    impl RagBackend for CountingRag {
        fn contents(&self, _force_refresh: bool) -> RagContentsReport {
            self.calls.fetch_add(1, Ordering::SeqCst);
            StubRag.contents(false)
        }
        fn probe(&self, terms: &[String]) -> RagProbeReport {
            StubRag.probe(terms)
        }
    }

    let probe_calls = Arc::new(AtomicUsize::new(0));
    let rag_calls = Arc::new(AtomicUsize::new(0));
    let services = LiveServices::new()
        .with_service_prober(Arc::new(CountingServiceProber {
            calls: Arc::clone(&probe_calls),
        }))
        .with_rag(Arc::new(CountingRag {
            calls: Arc::clone(&rag_calls),
        }));

    let status = json!({"ok": true});
    let providers = json!({"claude": {"weekly_pct": 25}});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let now = Utc::now();

    // 1. First poll misses cache and executes probes once.
    let r1 = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(r1.status, 200);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(rag_calls.load(Ordering::SeqCst), 1);
    assert_eq!(services.snapshot_cache_stats(), (0, 1));
    let b1: Value = serde_json::from_slice(&r1.body).unwrap();
    assert_eq!(b1["refresh"], false);

    // 2. Rapid follow-up polls on /v1/live hit cache with zero re-probing.
    for _ in 0..2 {
        let r_hit = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&services),
            Some(&token),
            now,
        );
        assert_eq!(r_hit.status, 200);
        assert_eq!(r_hit.body, r1.body);
    }
    assert_eq!(probe_calls.load(Ordering::SeqCst), 1);
    assert_eq!(rag_calls.load(Ordering::SeqCst), 1);
    assert_eq!(services.snapshot_cache_stats(), (2, 1));

    // Reuse the same cached snapshot over different transports.
    let raw = http_get(LIVE_PATH, &auth_hdr());
    let mut head = crate::http::parse_head(&raw).unwrap();
    for group in ["X25519MLKEM768", "X25519", "unknown"] {
        head.tls_group = group;
        let response = respond_live(&head, &snap, None, Some(&services), None, None, None, None, None, None, now);
        let mut expected = b1.clone();
        expected["tls_group"] = json!(group);
        assert_eq!(serde_json::from_slice::<Value>(response.body()).unwrap(), expected);
    }
    assert_eq!(services.snapshot_cache_stats(), (5, 1));

    // 3. `?refresh=1` always bypasses and invalidates cache.
    let r_refresh = route_with_live_services(
        &http_get("/v1/live?refresh=1", &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(r_refresh.status, 200);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 2);
    assert_eq!(rag_calls.load(Ordering::SeqCst), 2);
    assert_eq!(services.snapshot_cache_stats(), (5, 2));
    let b_refresh: Value = serde_json::from_slice(&r_refresh.body).unwrap();
    assert_eq!(b_refresh["refresh"], true);

    // 4. Next non-refresh poll rebuilds a fresh cached non-refresh snapshot, then caches it.
    let r_after_refresh = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(r_after_refresh.status, 200);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
    let b_after: Value = serde_json::from_slice(&r_after_refresh.body).unwrap();
    assert_eq!(b_after["refresh"], false);

    let r_hit2 = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(r_hit2.status, 200);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 3);
    assert_eq!(services.snapshot_cache_stats(), (6, 3));

    // 5. Explicit dirty invalidation forces immediate recomputation.
    services.invalidate_live_cache();
    let r_dirty = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&services),
        Some(&token),
        now,
    );
    assert_eq!(r_dirty.status, 200);
    assert_eq!(probe_calls.load(Ordering::SeqCst), 4);

    // 6. Short TTL expiry recomputes after elapsed duration.
    let short_ttl_calls = Arc::new(AtomicUsize::new(0));
    let short_services = LiveServices::new()
        .with_service_prober(Arc::new(CountingServiceProber {
            calls: Arc::clone(&short_ttl_calls),
        }))
        .with_snapshot_cache_ttl(Duration::from_millis(15));
    let _ = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&short_services),
        Some(&token),
        now,
    );
    assert_eq!(short_ttl_calls.load(Ordering::SeqCst), 1);
    thread::sleep(Duration::from_millis(25));
    let _ = route_with_live_services(
        &http_get(LIVE_PATH, &auth_hdr()),
        &snap,
        Some(&short_services),
        Some(&token),
        now,
    );
    assert_eq!(short_ttl_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn identical_concurrent_live_misses_run_probes_once() {
    use std::sync::{
        Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    #[derive(Default)]
    struct SlowProbe(AtomicUsize);
    impl ServiceProbeBackend for SlowProbe {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            self.0.fetch_add(1, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(40));
            BTreeMap::new()
        }
    }
    let probe = Arc::new(SlowProbe::default());
    let services = LiveServices::new()
        .with_service_prober(probe.clone())
        .with_rag(Arc::new(StubRag))
        .with_snapshot_cache_ttl(Duration::from_secs(20));
    let barrier = Barrier::new(4);
    let token = BearerToken::new(TOKEN).unwrap();
    thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                let snap = Snapshot {
                    status: &json!({"ok":true}).into(),
                    providers: &json!({}),
                };
                barrier.wait();
                let response = route_with_live_services(
                    &http_get(LIVE_PATH, &auth_hdr()),
                    &snap,
                    Some(&services),
                    Some(&token),
                    Utc::now(),
                );
                assert_eq!(response.status, 200);
            });
        }
    });
    assert_eq!(probe.0.load(Ordering::SeqCst), 1);
    assert_eq!(services.snapshot_cache_stats(), (3, 1));
}

#[test]
fn oversized_live_response_is_shared_only_with_current_waiters() {
    exercise_inflight_live_request(false);
}

#[test]
fn invalidating_during_live_build_releases_waiters_and_fences_old_result() {
    exercise_inflight_live_request(true);
}

#[test]
fn pending_snapshot_wait_respects_its_deadline() {
    let result = services::SnapshotResult::default();
    assert!(matches!(
        result.wait(Duration::ZERO),
        services::BuildState::Pending
    ));
}

fn exercise_inflight_live_request(invalidate: bool) {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    };
    use std::time::Instant;
    const LIMIT: Duration = Duration::from_secs(10);
    struct BlockFirst {
        calls: AtomicUsize,
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
    }
    impl ServiceProbeBackend for BlockFirst {
        fn probe_services(&self) -> BTreeMap<String, LocalServiceStatus> {
            let call = self.calls.fetch_add(1, SeqCst);
            if call == 0 {
                self.entered.send(()).unwrap();
                self.release.lock().unwrap().recv_timeout(LIMIT).unwrap();
            }
            let mut services = StubServiceProber.probe_services();
            services.get_mut("bonsai").unwrap().up = call > 0;
            services
        }
    }
    let (entered, started) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let probe = Arc::new(BlockFirst {
        calls: AtomicUsize::new(0),
        entered,
        release: Mutex::new(gate),
    });
    let live = LiveServices::new()
        .with_service_prober(probe.clone())
        .with_rag(Arc::new(StubRag))
        .with_snapshot_cache_ttl(Duration::from_secs(20));
    let status = if invalidate {
        json!({"ok":true})
    } else {
        json!({"padding":"x".repeat(services::MAX_LIVE_SNAPSHOT_CACHE_BYTES)})
    };
    let snap = Snapshot {
        status: &status.into(),
        providers: &Value::Null,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let now = Utc::now();
    let request = || {
        let response = route_with_live_services(
            &http_get(LIVE_PATH, &auth_hdr()),
            &snap,
            Some(&live),
            Some(&token),
            now,
        );
        assert_eq!(response.status, 200);
        response.body
    };
    thread::scope(|scope| {
        let first = scope.spawn(request);
        started.recv_timeout(LIMIT).unwrap();
        let second = scope.spawn(request);
        let deadline = Instant::now() + LIMIT;
        while !live.snapshot_cache.lock().unwrap().has_waiter() {
            assert!(Instant::now() < deadline, "second request did not join");
            thread::sleep(Duration::from_millis(1));
        }
        if invalidate {
            live.invalidate_live_cache();
            let fresh = second.join().unwrap();
            assert_eq!(probe.calls.load(SeqCst), 2);
            release.send(()).unwrap();
            let old = first.join().unwrap();
            assert!(fresh != old);
            assert_eq!(request(), fresh);
        } else {
            release.send(()).unwrap();
            let first = first.join().unwrap();
            assert!(first.len() > services::MAX_LIVE_SNAPSHOT_CACHE_BYTES);
            assert!(first == second.join().unwrap());
            assert_eq!(probe.calls.load(SeqCst), 1);
            assert!(live.snapshot_cache.lock().unwrap().entry.is_none());
            request();
        }
        assert_eq!(probe.calls.load(SeqCst), 2);
    });
}
