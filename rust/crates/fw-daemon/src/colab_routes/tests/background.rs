use super::*;

use super::super::handlers::map_colab_error;
struct SlowMockProcessRunner {
    delay: Duration,
    calls: AtomicUsize,
    result: Mutex<Result<ColabCommandOutput, ColabError>>,
}

impl SlowMockProcessRunner {
    fn new(delay: Duration, result: Result<ColabCommandOutput, ColabError>) -> Arc<Self> {
        Arc::new(Self {
            delay,
            calls: AtomicUsize::new(0),
            result: Mutex::new(result),
        })
    }
}

impl ColabProcessRunner for SlowMockProcessRunner {
    fn run(&self, _spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        thread::sleep(self.delay);
        self.result.lock().unwrap().clone()
    }
}

fn setup_headroom_fw_dir(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = crate::storage::tests::temp_root(label);
    let fw_dir = root.join("fw");
    let toggles_path = fw_dir.join("personal-live").join("toggles.json");
    let l4_dir = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    fs::create_dir_all(&l4_dir).unwrap();
    let today_str = chrono::Utc::now().format("%Y-%m-%d").to_string();
    fs::write(
        l4_dir.join("budget.json"),
        format!(
            r#"{{"spent": 10.0, "daily_date": "{today_str}", "daily_spent": 10.0, "active": null}}"#
        ),
    )
    .unwrap();
    fs::write(
            l4_dir.join("last-result.json"),
            r#"{"status": "stopped", "model": "qwen4-35b-abliterated-ud-iq4-xs", "cap_cu": 200.0, "settled_cu": 10.0, "idle_timeout_s": 3600}"#,
        )
        .unwrap();
    (root, fw_dir, toggles_path)
}

#[test]
fn local_controller_start_returns_immediately_without_blocking_http_or_status() {
    let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-async-start");
    let runner = SlowMockProcessRunner::new(
        Duration::from_millis(500),
        Ok(ColabCommandOutput::default()),
    );
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

    let t0 = Instant::now();
    let started = ctrl
        .start(&ColabStartRequest {
            tier: Some(GpuTier::A100),
            project: None,
        })
        .expect("start should return immediately");
    let start_elapsed = t0.elapsed();
    assert!(
        start_elapsed < Duration::from_millis(150),
        "start() blocked for {start_elapsed:?}"
    );
    assert_eq!(started.status, ColabRuntimeState::Starting);
    assert_eq!(started.gpu_tier, Some(GpuTier::A100));

    // While the runner is still sleeping, status() must return immediately without blocking.
    let t1 = Instant::now();
    let live = ctrl.status().expect("status should not block");
    let status_elapsed = t1.elapsed();
    assert!(
        status_elapsed < Duration::from_millis(50),
        "status() blocked for {status_elapsed:?} while start was in-flight"
    );
    assert_eq!(live.status, ColabRuntimeState::Starting);
    assert_eq!(live.gpu_tier, Some(GpuTier::A100));

    wait_until(|| !ctrl.is_in_flight());
    assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_controller_stop_returns_immediately_without_blocking() {
    let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-async-stop");
    let runner = SlowMockProcessRunner::new(
        Duration::from_millis(500),
        Ok(ColabCommandOutput::default()),
    );
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

    let t0 = Instant::now();
    let stopped = ctrl.stop().expect("stop should return immediately");
    let stop_elapsed = t0.elapsed();
    assert!(
        stop_elapsed < Duration::from_millis(150),
        "stop() blocked for {stop_elapsed:?}"
    );
    assert_eq!(stopped.status, ColabRuntimeState::Stopped);

    let t1 = Instant::now();
    let live = ctrl.status().expect("status should not block");
    let status_elapsed = t1.elapsed();
    assert!(
        status_elapsed < Duration::from_millis(50),
        "status() blocked for {status_elapsed:?} while stop was in-flight"
    );
    assert_eq!(live.status, ColabRuntimeState::Stopped);

    wait_until(|| !ctrl.is_in_flight());
    assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_controller_rejects_or_coalesces_concurrent_start_while_in_flight() {
    let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-coalesce");
    let runner = SlowMockProcessRunner::new(
        Duration::from_millis(500),
        Ok(ColabCommandOutput::default()),
    );
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

    let first = ctrl
        .start(&ColabStartRequest {
            tier: Some(GpuTier::L4),
            project: None,
        })
        .expect("first start succeeds");
    assert_eq!(first.status, ColabRuntimeState::Starting);

    // Concurrent duplicate start coalesces without spawning a second runner.
    let second = ctrl
        .start(&ColabStartRequest {
            tier: Some(GpuTier::A100),
            project: None,
        })
        .expect("duplicate start coalesces");
    assert_eq!(second.status, ColabRuntimeState::Starting);
    assert_eq!(second.gpu_tier, Some(GpuTier::L4));

    // Conflicting stop while start is in-flight is rejected with Conflict.
    assert!(matches!(ctrl.stop(), Err(ColabError::Conflict(_))));

    wait_until(|| !ctrl.is_in_flight());
    assert_eq!(
        runner.calls.load(Ordering::SeqCst),
        1,
        "duplicate start must not spawn a second runner"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_controller_records_and_clears_background_error_and_surfaces_unavailable_detail() {
    let (root, fw_dir, toggles_path) = setup_headroom_fw_dir("fw-local-colab-bg-err");
    let runner = SlowMockProcessRunner::new(
        Duration::from_millis(30),
        Err(ColabError::Unavailable(
            "admission lock active:\n  retry later\r\n".into(),
        )),
    );
    let ctrl = LocalColabController::new(&fw_dir, &toggles_path, runner.clone());

    ctrl.start(&ColabStartRequest::default())
        .expect("start accepted asynchronously");
    wait_until(|| !ctrl.is_in_flight());

    let failed_status = ctrl.status().expect("status after failed start");
    assert_eq!(
        failed_status.last_error.as_deref(),
        Some("admission lock active: retry later")
    );

    // Verify GET /v1/colab/status JSON includes last_error.
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s,
        providers: &p,
    };
    let ctrl_dyn: Arc<dyn ColabController> = Arc::new(ctrl);
    let resp = route_with_colab(
        &req_bytes("GET", COLAB_STATUS_PATH, None, ""),
        &snap,
        Some(&ctrl_dyn),
        None,
        Utc::now(),
    );
    assert_eq!(resp.status, 200);
    assert_eq!(
        parse_body(&resp)["last_error"],
        "admission lock active: retry later"
    );

    // Next successful run clears last_error.
    *runner.result.lock().unwrap() = Ok(ColabCommandOutput::default());
    ctrl_dyn
        .start(&ColabStartRequest::default())
        .expect("second start accepted");
    wait_until(|| runner.calls.load(Ordering::SeqCst) == 2);
    // Give the background thread a moment to clear in_flight after runner.run returns.
    wait_until(|| ctrl_dyn.status().unwrap().status != ColabRuntimeState::Starting);
    assert_eq!(ctrl_dyn.status().unwrap().last_error, None);

    // map_colab_error surfaces sanitized message for Unavailable(detail) while keeping code.
    let resp_detail = map_colab_error(ColabError::Unavailable(
        "  admission lock held by pid 42\n\ttry again  ".into(),
    ));
    assert_eq!(resp_detail.status, 503);
    let body_detail = parse_body(&resp_detail);
    assert_eq!(body_detail["error"]["code"], "colab_controller_unavailable");
    assert_eq!(
        body_detail["error"]["message"],
        "admission lock held by pid 42 try again"
    );

    let resp_empty = map_colab_error(ColabError::Unavailable("   \r\n  ".into()));
    assert_eq!(resp_empty.status, 503);
    let body_empty = parse_body(&resp_empty);
    assert_eq!(body_empty["error"]["code"], "colab_controller_unavailable");
    assert!(body_empty["error"].get("message").is_none());

    let _ = fs::remove_dir_all(&root);
}
