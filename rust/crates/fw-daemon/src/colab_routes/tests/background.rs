use super::*;

use super::super::handlers::COLAB_NO_CONTROLLER_MESSAGE;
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
    fs::create_dir_all(toggles_path.parent().unwrap()).unwrap();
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
fn estop_blocks_direct_local_controller_start() {
    let dir = crate::storage::tests::TempDir::new("estop-local-start");
    let runner = SlowMockProcessRunner::new(Duration::ZERO, Ok(ColabCommandOutput::default()));
    let ctrl = LocalColabController::new(dir.path(), dir.path().join("toggles.json"), runner);
    crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
    assert!(matches!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::Unavailable(reason)) if reason == crate::estop::BLOCKED
    ));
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
    assert_eq!(stopped.status, ColabRuntimeState::Stopping);

    let t1 = Instant::now();
    let live = ctrl.status().expect("status should not block");
    let status_elapsed = t1.elapsed();
    assert!(
        status_elapsed < Duration::from_millis(50),
        "status() blocked for {status_elapsed:?} while stop was in-flight"
    );
    assert_eq!(live.status, ColabRuntimeState::Stopping);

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
        status: &s.into(),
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

#[test]
fn async_start_keeps_admitted_cap_across_settings_change_and_stop_has_none() {
    struct CapturingRunner {
        resume: Mutex<std::sync::mpsc::Receiver<()>>,
        calls: Mutex<Vec<(ColabAction, Option<f64>)>>,
    }

    impl ColabProcessRunner for CapturingRunner {
        fn first_start_cap(&self, _fw_dir: &Path) -> Option<f64> {
            Some(75.25)
        }

        fn run_with_daily_cap(
            &self,
            spec: &ColabCommandSpec,
            expected_daily_cap: Option<f64>,
        ) -> Result<ColabCommandOutput, ColabError> {
            if spec.action == ColabAction::Start {
                self.resume
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap();
            }
            assert_eq!(spec.args.len(), 7);
            self.calls
                .lock()
                .unwrap()
                .push((spec.action, expected_daily_cap));
            Ok(ColabCommandOutput::default())
        }

        fn run(&self, _: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
            panic!("controller bypassed cap-aware dispatch")
        }
    }

    let root = crate::storage::tests::temp_root("colab-pinned-start");
    let (resume, rx) = std::sync::mpsc::channel();
    let runner = Arc::new(CapturingRunner {
        resume: Mutex::new(rx),
        calls: Mutex::new(Vec::new()),
    });
    let ctrl = LocalColabController::new(&root, root.join("toggles.json"), runner.clone());
    let set_cap = |cap| {
        ctrl.update_settings(&ColabSettingsRequest {
            per_runtime_cu_cap: None,
            max_concurrent_runtimes: None,
            daily_cu_cap: Some(cap),
            always_active: None,
        })
        .unwrap();
    };
    fs::write(root.join("colab_balance.json"), br#"{"balance_cu":300}"#).unwrap();
    set_cap(75.25);
    ctrl.start(&ColabStartRequest::default()).unwrap();
    set_cap(250.0);
    resume.send(()).unwrap();
    wait_until(|| !ctrl.is_in_flight());
    ctrl.stop().unwrap();
    wait_until(|| !ctrl.is_in_flight());
    assert_eq!(
        *runner.calls.lock().unwrap(),
        [(ColabAction::Start, Some(75.25)), (ColabAction::Stop, None)]
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn standard_command_requires_matching_explicit_cap_only_for_start() {
    let home = crate::storage::tests::temp_root("colab-command-cap");
    let fw = home.join(".fleet-watch");
    let script = fw.join(COLAB_WARM_SCRIPT_REL);
    let toggles = home.join("Documents/Skills/usage-ledger/daemon/toggles.json");
    fs::create_dir_all(script.parent().unwrap()).unwrap();
    fs::create_dir_all(toggles.parent().unwrap()).unwrap();
    fs::write(&script, "# fixture only").unwrap();
    let mut spec = start_spec("t4-qwen4-abliterated");
    spec.args = vec![
        "-I".into(),
        "-X".into(),
        "utf8".into(),
        script.to_str().unwrap().into(),
        "start".into(),
        "--profile".into(),
        spec.profile.into(),
    ];
    let prepare = |spec: &ColabCommandSpec, cap| {
        StdColabProcessRunner::prepare_command(spec, cap, Some(&home))
    };
    let refused = |cap| {
        assert!(matches!(
            prepare(&spec, cap),
            Err(ColabError::CuBudgetUnknown)
        ));
    };
    refused(Some(DEFAULT_COLAB_DAILY_CU_CAP));
    fs::write(
        &toggles,
        r#"{"provider_pacing":{"colab":{"daily_cu_cap":75.25}}}"#,
    )
    .unwrap();
    refused(None);
    for cap in [0.0, 3001.0, f64::NAN, f64::INFINITY, 75.0, 76.0] {
        refused(Some(cap));
    }
    let start = prepare(&spec, Some(75.25)).unwrap();
    assert_eq!(
        start.get_args().skip(7).collect::<Vec<_>>(),
        ["--expected-daily-cap", "75.25"]
    );
    fs::write(&toggles, "{broken").unwrap();
    refused(Some(75.25));
    spec.action = ColabAction::Stop;
    spec.args[4] = "stop".into();
    let stop = prepare(&spec, None).unwrap();
    assert_eq!(stop.get_args().count(), 7);
    let _ = fs::remove_dir_all(&home);
}

fn start_spec(profile: &'static str) -> ColabCommandSpec {
    ColabCommandSpec {
        program: "python".into(),
        args: Vec::new(),
        action: ColabAction::Start,
        profile,
        tier: GpuTier::T4,
    }
}

#[test]
fn runner_failure_message_surfaces_the_runner_reason_and_log_path() {
    let spec = start_spec("t4-qwen4-abliterated");
    // GuardError JSON on stdout (the warm-server's own failure line).
    let msg = runner_failure_message(
        &spec,
        "1",
        "noise\n{\"error\": \"Verified idle Colab and 1 CU available balance required\"}\n",
        "",
    );
    assert_eq!(
        msg,
        "colab start failed (exit 1): Verified idle Colab and 1 CU available balance required; \
         see ~/.fleet-watch/qwen4-abliterated-colab-t4-warm/last-error.txt"
    );
    // Non-ready result JSON -> status and reason.
    let msg = runner_failure_message(
        &spec,
        "1",
        r#"{"status": "unverified", "reason": "Teardown unverified; admission remains locked"}"#,
        "",
    );
    assert!(
        msg.contains("runtime unverified: Teardown unverified; admission remains locked"),
        "{msg}"
    );
    // A ready result never counts as the reason; stderr Error line is used, URLs redacted.
    let msg = runner_failure_message(
        &spec,
        "1",
        r#"{"status": "ready"}"#,
        "trace\nColabRequestError: Failed POST https://colab.research.google.com/tun/m/assign?nbh=abc: Service Unavailable\n",
    );
    assert!(
        msg.contains("ColabRequestError: Failed POST <url> Service Unavailable"),
        "{msg}"
    );
    assert!(!msg.contains("nbh=") && !msg.contains("https://"), "{msg}");
    // No reason at all -> exit code and log path only.
    assert_eq!(
        runner_failure_message(&spec, "signal", "", "plain text\n"),
        "colab start failed (exit signal); see ~/.fleet-watch/qwen4-abliterated-colab-t4-warm/last-error.txt"
    );
    // A long reason is clipped so the log hint survives sanitize truncation.
    let long = format!("{{\"error\": \"{}\"}}", "x".repeat(400));
    let msg = runner_failure_message(&spec, "1", &long, "");
    let clipped = sanitize_colab_error_detail(&msg).expect("non-empty");
    assert!(clipped.ends_with("last-error.txt"), "{clipped}");
}

#[test]
fn colab_error_bodies_carry_actionable_messages_and_keep_codes() {
    let body = |resp: Response| (resp.status, parse_body(&resp));
    let (status, b) = body(map_colab_error(ColabError::CuBudgetUnknown));
    assert_eq!(status, 503);
    assert_eq!(b["error"]["code"], "cu_budget_unknown");
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("budget.json")
    );

    let (status, b) = body(map_colab_error(ColabError::CuCapReached {
        settled_cu: 30.0,
        cap_cu: 25.0,
    }));
    assert_eq!(status, 409);
    assert_eq!(b["error"]["code"], "cu_cap_reached");
    assert_eq!(b["error"]["settled_cu"], 30.0);
    assert!(
        b["error"]["message"]
            .as_str()
            .unwrap()
            .contains("30.00/25.00 CU")
    );

    let (status, b) = body(map_colab_error(ColabError::Conflict(
        "colab stop already in progress".into(),
    )));
    assert_eq!(status, 409);
    assert_eq!(b["error"]["code"], "colab_state_conflict");
    assert_eq!(b["error"]["message"], "colab stop already in progress");

    let (status, b) = body(map_colab_error(ColabError::InvalidRequest(
        "disallowed colab profile".into(),
    )));
    assert_eq!(status, 400);
    assert_eq!(b["error"]["message"], "disallowed colab profile");

    let (status, b) = body(map_colab_error(ColabError::Internal(" \n ".into())));
    assert_eq!(status, 500);
    assert_eq!(b["error"]["code"], "colab_internal_error");
    assert!(b["error"].get("message").is_none());

    // No controller attached: start explains how to recover, not just a bare code.
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = test_token();
    let auth = format!("Bearer {TEST_TOKEN}");
    let dir = crate::storage::tests::TempDir::new("no-colab-controller");
    let resp = crate::http::route_with_toggles(
        &req_bytes("POST", COLAB_START_PATH, Some(&auth), r#"{"tier":"t4"}"#),
        &snap,
        Some(&crate::toggles::ToggleStore::new(dir.path())),
        Some(&tok),
        Utc::now(),
    );
    let (status, b) = body(resp);
    assert_eq!(status, 503);
    assert_eq!(b["error"]["code"], "colab_controller_unavailable");
    assert_eq!(b["error"]["message"], COLAB_NO_CONTROLLER_MESSAGE);
}
