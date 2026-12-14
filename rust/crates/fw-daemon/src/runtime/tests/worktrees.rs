use super::*;

/// Runs the real daemon loop with the HTTP API on and `worktrees`, then POSTs an
/// authenticated (and an unauthenticated) worktree create to the live listener.
fn live_worktree_create(worktrees: WorktreeConfig, name: &str) -> ((u16, Value), (u16, Value)) {
    let dir = temp_root(name);
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        providers: json!({}),
        worktrees,
        ..Options::default()
    };
    let body = r#"{"id":"wt_live","branch":"feat/live"}"#;
    let exchanges = with_live_daemon(&dir, options, |port, token| {
        (
            http_exchange(port, "POST", "/v1/worktrees", None, body),
            http_exchange(port, "POST", "/v1/worktrees", Some(token), body),
        )
    });
    let _ = fs::remove_dir_all(&dir);
    exchanges
}

#[test]
fn live_daemon_serves_authenticated_worktree_create_only_when_enabled() {
    let fixture = crate::worktrees::tests::TempGitFixture::new("fw-live-wt");

    // Off path: the live loop answers 503 worktrees_unavailable.
    let (anonymous, (status, body)) =
        live_worktree_create(WorktreeConfig::default(), "fw-live-wt-off");
    assert_eq!(anonymous.0, 401);
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["error"]["code"], "worktrees_unavailable");
    assert!(!fixture.worktree_root.join("wt_live").exists());

    // On path: the configured service is wired into the live serve loop.
    let enabled = WorktreeConfig {
        worktree_root: Some(fixture.worktree_root.clone()),
        default_repo: Some(fixture.repo.clone()),
        ..WorktreeConfig::default()
    };
    let (anonymous, (status, body)) = live_worktree_create(enabled, "fw-live-wt-on");
    assert_eq!(anonymous.0, 401, "unauthenticated create must be rejected");
    assert_eq!(status, 201, "{body}");
    assert_eq!(body["worktree"]["id"], "wt_live");
    assert_eq!(body["worktree"]["branch"], "feat/live");
    assert!(
        fixture
            .worktree_root
            .join("wt_live")
            .join("README.md")
            .is_file()
    );
}

#[test]
fn verify_worker_preserves_heartbeat_status_capacity_and_receipts() {
    use crate::worktrees::{VerifyBackend, VerifyReceipt, WorktreeError};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Condvar, Mutex, mpsc};

    struct BlockingVerifier {
        service: crate::worktrees::WorktreeService,
        gate: Arc<(Mutex<bool>, Condvar)>,
        started: mpsc::Sender<()>,
        calls: AtomicUsize,
        active: Arc<AtomicUsize>,
        peak: Arc<AtomicUsize>,
    }
    impl VerifyBackend for BlockingVerifier {
        fn verify(
            &self,
            worktree_id: &str,
            head_sha: &str,
            max_bytes: usize,
            timeout: Duration,
        ) -> Result<VerifyReceipt, WorktreeError> {
            let current = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(current, Ordering::SeqCst);
            if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
                let _ = self.started.send(());
                let (lock, ready) = &*self.gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = ready.wait(released).unwrap();
                }
            }
            let result = self
                .service
                .verify(worktree_id, head_sha, max_bytes, timeout);
            self.active.fetch_sub(1, Ordering::SeqCst);
            result
        }
    }

    let fixture = crate::worktrees::tests::TempGitFixture::new("fw-verify-worker-live");
    let service =
        crate::worktrees::WorktreeService::new(&fixture.worktree_root, &fixture.repo).unwrap();
    service
        .create("wt_verify", "feat/verify", None, None)
        .unwrap();
    let sha = crate::worktrees::tests::run_test_git(
        &fixture.worktree_root.join("wt_verify"),
        &["rev-parse", "HEAD"],
    )
    .trim()
    .to_owned();
    let (started_tx, started_rx) = mpsc::channel();
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let verifier = Arc::new(BlockingVerifier {
        service,
        gate: Arc::clone(&gate),
        started: started_tx,
        calls: AtomicUsize::new(0),
        active: Arc::clone(&active),
        peak: Arc::clone(&peak),
    });
    let ticks = Arc::new(Mutex::new(Vec::new()));
    let options = Options {
        http: HttpConfig {
            enabled: true,
            port: 0,
        },
        verify_endpoint_enabled: true,
        worktrees: WorktreeConfig {
            worktree_root: Some(fixture.worktree_root.clone()),
            default_repo: Some(fixture.repo.clone()),
            ..WorktreeConfig::default()
        },
        ..Options::default()
    };
    let dir = temp_root("fw-verify-worker-daemon");
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let (dir, stop, ticks) = (dir.clone(), Arc::clone(&stop), Arc::clone(&ticks));
        let verifier = verifier.clone() as Arc<dyn crate::worktrees::VerifyBackend>;
        thread::spawn(move || {
            run_with_options_and_verifier(
                &dir,
                Duration::from_millis(40),
                &stop,
                move || {
                    ticks.lock().unwrap().push(Instant::now());
                    Ok(json!({"weekly_pct": 20.0}))
                },
                &options,
                verifier,
            )
        })
    };
    let endpoint = loop {
        let parsed = fs::read(dir.join("local-api.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .filter(|value| value["http_port"].is_u64() && value["token"].is_string());
        if let Some(endpoint) = parsed {
            break endpoint;
        }
        assert!(!handle.is_finished(), "daemon exited before publishing API");
        thread::sleep(Duration::from_millis(5));
    };
    let port = u16::try_from(endpoint["http_port"].as_u64().unwrap()).unwrap();
    let token = endpoint["token"].as_str().unwrap().to_owned();
    let verify_body = format!(r#"{{"worktree_id":"wt_verify","head_sha":"{sha}"}}"#);
    let first = {
        let token = token.clone();
        let verify_body = verify_body.clone();
        thread::spawn(move || http_exchange(port, "POST", "/v1/verify", Some(&token), &verify_body))
    };
    started_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("verifier did not enter blocking section");

    // The HTTP worker must reserve before entering even a custom backend.
    use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind};
    assert!(GLOBAL_COORDINATOR
        .reserve_paths(&[&fixture.worktree_root.join("wt_verify")], ReservationKind::Restore, true)
        .is_none());

    // Verify `/v1/status` stays responsive (well under a second) while `/v1/verify`
    // is blocked on its condvar gate, allowing for shared CI runner scheduler jitter.
    const STATUS_P95_BUDGET: Duration = Duration::from_millis(500);
    let mut status_latencies = Vec::new();
    for _ in 0..20 {
        let began = Instant::now();
        let (status, _) = http_exchange(port, "GET", "/v1/status", Some(&token), "");
        assert_eq!(status, 200);
        status_latencies.push(began.elapsed());
    }
    status_latencies.sort();
    let p95 = status_latencies[(status_latencies.len() * 95 / 100).min(status_latencies.len() - 1)];
    assert!(p95 < STATUS_P95_BUDGET, "status p95 was {p95:?}");

    let (busy_status, busy_body) =
        http_exchange(port, "POST", "/v1/verify", Some(&token), &verify_body);
    assert_eq!(busy_status, 503);
    assert_eq!(busy_body["error"]["code"], "verify_at_capacity");
    let (remove_status, remove_body) =
        http_exchange(port, "DELETE", "/v1/worktrees/wt_verify", Some(&token), "");
    assert_eq!(remove_status, 409);
    assert_eq!(remove_body["error"]["code"], "verification_in_progress");

    thread::sleep(Duration::from_millis(260));
    let (release, ready) = &*gate;
    *release.lock().unwrap() = true;
    ready.notify_all();
    let (success_status, success_body) = first.join().unwrap();
    assert_eq!(success_status, 200, "{success_body}");
    assert_eq!(success_body["receipt"]["head_sha"], sha);
    assert_eq!(success_body["receipt"]["worktree_id"], "wt_verify");
    assert_eq!(success_body["schema_version"], 1);

    let mismatched_sha = if sha.starts_with('f') {
        "0".repeat(40)
    } else {
        "f".repeat(40)
    };
    let failed_body = format!(r#"{{"worktree_id":"wt_verify","head_sha":"{mismatched_sha}"}}"#,);
    let (failed_status, failed_response) =
        http_exchange(port, "POST", "/v1/verify", Some(&token), &failed_body);
    assert_eq!(failed_status, 409);
    assert_eq!(failed_response["error"]["code"], "conflict");
    assert_eq!(peak.load(Ordering::SeqCst), 1);

    let observations = ticks.lock().unwrap().clone();
    let max_gap = observations
        .windows(2)
        .map(|pair| pair[1].duration_since(pair[0]))
        .max()
        .unwrap();
    const HEARTBEAT_MAX_GAP_BUDGET: Duration = Duration::from_millis(500);
    assert!(
        max_gap < HEARTBEAT_MAX_GAP_BUDGET,
        "heartbeat max gap {max_gap:?}"
    );
    stop.store(true, Ordering::Relaxed);
    assert_eq!(handle.join().unwrap().unwrap(), RunOutcome::Finished);
    let _ = fs::remove_dir_all(&dir);
}
