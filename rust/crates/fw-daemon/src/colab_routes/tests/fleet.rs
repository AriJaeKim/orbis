use super::*;

#[derive(Default)]
struct Record(Mutex<Vec<(ColabAction, String)>>, Mutex<Vec<f64>>);

impl ColabProcessRunner for Record {
    fn run_multi(
        &self,
        spec: &ColabCommandSpec,
        _cap: f64,
        _limit: u8,
        runtime_cap: f64,
        _label: Option<&str>,
    ) -> Result<ColabCommandOutput, ColabError> {
        self.1.lock().unwrap().push(runtime_cap);
        self.run(spec)
    }
    fn run(&self, spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        self.0
            .lock()
            .unwrap()
            .push((spec.action, spec.profile.into()));
        Ok(ColabCommandOutput::default())
    }
}

const PIN: &str = "t4-qwen4-abliterated";
const WORKER: &str = "l4-abliterated";

fn profile(root: &Path, tier: &str, lease: &str, rate: f64, committed: f64) {
    let dir = root.join(format!("qwen4-abliterated-colab-{tier}-warm"));
    fs::create_dir_all(&dir).unwrap();
    let active = (!lease.is_empty()).then(
        || json!({"lease_id":lease,"job":"build","cu_per_hour":rate,"committed_cu":committed}),
    );
    fs::write(
        dir.join("budget.json"),
        json!({"spent":10.,"daily_spent":4.,
        "daily_date":Utc::now().date_naive(),"active":active})
        .to_string(),
    )
    .unwrap();
    fs::write(
        dir.join("status.json"),
        json!({"status":if lease.is_empty(){"stopped"}else{"ready"},
        "lease_id":lease,"busy":true,"idle_timeout_s":60})
        .to_string(),
    )
    .unwrap();
}

fn setup() -> (PathBuf, Arc<LocalColabController>, Arc<Record>) {
    let root = crate::storage::tests::temp_root("colab-fleet");
    let runner = Arc::new(Record::default());
    let c = Arc::new(LocalColabController::new(
        &root,
        root.join("toggles.json"),
        runner.clone(),
    ));
    profile(&root, "t4", "standing", 1.32, 6.);
    (root, c, runner)
}

fn settings(c: &LocalColabController, limit: u8, cap: f64) -> Result<ColabStatus, ColabError> {
    c.update_settings(&ColabSettingsRequest {
        max_concurrent_runtimes: Some(limit),
        daily_cu_cap: Some(cap),
        ..Default::default()
    })
}

#[test]
fn runtime_cap_defaults_and_persisted_override_reach_single_and_pool_starts() {
    use GpuTier::*;
    assert_eq!(
        [T4, L4, A100, G4, H100].map(GpuTier::runtime_cap),
        [10., 25., 50., 50., 50.]
    );
    let (root, c, runner) = setup();
    profile(&root, "t4", "", 0., 0.);
    let request = ColabStartRequest {
        tier: Some(L4),
        project: None,
    };
    for bad in [0., f64::NAN, 3001.] {
        assert!(
            c.update_settings(&ColabSettingsRequest {
                per_runtime_cu_cap: Some(Some(bad)),
                ..Default::default()
            })
            .is_err()
        );
    }
    for limit in [1, 2] {
        settings(&c, limit, 100.).unwrap();
        for value in [json!(12.5), Value::Null] {
            let patch = serde_json::from_value(json!({"per_runtime_cu_cap":value})).unwrap();
            c.update_settings(&patch).unwrap();
            assert_eq!(c.status().unwrap().per_runtime_cu_cap, value.as_f64());
            c.start(&request).unwrap();
            wait_until(|| !c.is_in_flight());
        }
    }
    assert_eq!(*runner.1.lock().unwrap(), [12.5, 25., 12.5, 25.]);
}

#[test]
fn admission_defaults_to_one_and_uses_persisted_limit() {
    let (root, c, runner) = setup();
    let req = ColabStartRequest {
        tier: Some(GpuTier::L4),
        project: None,
    };
    assert!(matches!(c.start(&req), Err(ColabError::Conflict(_))));
    for n in [0, 6] {
        assert!(settings(&c, n, 80.).is_err());
    }
    assert_eq!(
        settings(&c, 2, 80.)
            .unwrap()
            .fleet
            .unwrap()
            .max_concurrent_runtimes,
        2
    );
    c.start(&req).unwrap();
    wait_until(|| !c.is_in_flight());
    assert_eq!(
        runner.0.lock().unwrap()[0],
        (ColabAction::Start, WORKER.to_owned())
    );
    profile(&root, "l4", "worker", 2., 4.);
    assert!(matches!(c.start(&req), Err(ColabError::Conflict(_))));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn fully_reserved_colab_endpoints_still_serve_inference() {
    use crate::colab_keepwarm::{KeepWarmDecision, evaluate_keepwarm};
    let (root, c, _) = setup();
    profile(&root, "t4", "standing", 1.32, 50.);
    profile(&root, "l4", "worker", 2., 50.);
    let mut status = settings(&c, 3, 100.).unwrap();
    status.daily_settled_cu = Some(0.);
    status.always_active = true;
    let fleet = status.fleet.as_ref().unwrap();
    assert_eq!(fleet.committed_cu, Some(100.));
    assert!(!fleet.has_headroom(&status));
    assert!(check_cu_cap(&status).is_ok());
    for runtime in fleet.runtimes.iter().filter(|r| r.active()) {
        assert!(fleet.can_dispatch(&status, runtime.endpoint_url.as_deref().unwrap()));
    }
    assert!(!fleet.can_dispatch(&status, "unknown"));
    let keepwarm = |s: &ColabStatus| evaluate_keepwarm(s, Some(200.), &[GpuTier::A100], 1.);
    assert_eq!(keepwarm(&status), KeepWarmDecision::Healthy);
    status.daily_settled_cu = Some(1.);
    assert!(!fleet.can_dispatch(&status, ""));
    status.daily_cu_cap = Some(120.);
    assert_eq!(
        keepwarm(&status),
        KeepWarmDecision::StartTier(GpuTier::A100)
    );
    status.fleet.as_mut().unwrap().max_concurrent_runtimes = 2;
    assert_eq!(keepwarm(&status), KeepWarmDecision::Healthy);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn all_active_commitments_and_daily_spend_gate_third_runtime() {
    let (root, c, runner) = setup();
    profile(&root, "l4", "worker", 2., 4.);
    let status = settings(&c, 3, 18.).unwrap();
    assert_eq!(status.daily_settled_cu, Some(8.));
    assert_eq!(status.settled_cu, Some(20.));
    let f = status.fleet.unwrap();
    assert_eq!(f.active_workers, Some(1));
    assert_eq!(f.committed_cu, Some(10.));
    assert_eq!(f.cu_per_hour, Some(1.32 + 2.));
    let req = ColabStartRequest {
        tier: Some(GpuTier::A100),
        project: None,
    };
    assert!(matches!(
        c.start(&req),
        Err(ColabError::CuCapReached {
            settled_cu: 18.,
            ..
        })
    ));
    profile(&root, "l4", "worker", 0., 4.);
    assert_eq!(c.status().unwrap().fleet.unwrap().cu_per_hour, None);
    assert_eq!(c.start(&req), Err(ColabError::CuBudgetUnknown));
    assert!(runner.0.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn aggregate_rate_caps_dispatch_and_admission_independently_of_daily_budget() {
    let (root, c, runner) = setup();
    settings(&c, 3, 100.).unwrap();
    let req = ColabStartRequest {
        tier: Some(GpuTier::A100),
        project: None,
    };
    for (rate, allowed) in [(18.68, true), (18.69, false)] {
        profile(&root, "l4", "worker", rate, 4.);
        let status = c.status().unwrap();
        let fleet = status.fleet.as_ref().unwrap();
        assert_eq!(fleet.can_dispatch(&status, ""), allowed);
        assert!(!fleet.has_headroom(&status));
        assert!(c.start(&req).is_err());
    }
    assert!(runner.0.lock().unwrap().is_empty());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn idle_probe_leaves_surviving_worker_unlocked() {
    let (root, c, _) = setup();
    settings(&c, 2, 100.).unwrap();
    profile(&root, "l4", "worker", 2., 4.);
    assert!(matches!(c.verify_idle(), Err(ColabError::Conflict(_))));
    assert!(!root.join(crate::colab_clear_lock::TEARDOWN_MARKER).exists());
    let status = c.status().unwrap();
    assert!(!status.lock_held);
    assert!(status.fleet.unwrap().target(WORKER, "worker").is_ok());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn failed_stop_survives_restart_and_requires_explicit_clear_with_new_proof() {
    struct Idle(bool);
    impl ColabProcessRunner for Idle {
        fn idle_balance(&self, _: &str) -> Option<f64> {
            self.0.then_some(50.)
        }
        fn run(&self, _: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
            panic!("locked controller attempted a launch")
        }
    }
    let (root, c, _) = setup();
    settings(&c, 2, 100.).unwrap();
    profile(&root, "t4", "", 0., 0.);
    let controller = |idle| {
        LocalColabController::new(&root, root.join("toggles.json"), Arc::new(Idle(idle)))
            .with_admission_lock_path(Some(root.join("admission.lock")))
    };
    let marker = root.join(crate::colab_clear_lock::TEARDOWN_MARKER);
    let failed = controller(false);
    profile(&root, "l4", "worker", 2., 4.);
    // Idle lacks managed stop support, so teardown fails in the runner.
    failed.stop_runtime(WORKER, "worker").unwrap();
    wait_until(|| !failed.is_in_flight());
    profile(&root, "l4", "", 0., 0.);
    assert!(marker.is_file());
    assert!(
        failed
            .clear_lock(&ColabClearLockRequest::default())
            .is_err()
    );
    let recovered = controller(true);
    recovered.verify_idle().unwrap();
    assert!(recovered.status().unwrap().lock_held);
    assert!(matches!(
        recovered.start(&ColabStartRequest::default()),
        Err(ColabError::Conflict(_))
    ));
    recovered
        .clear_lock(&ColabClearLockRequest::default())
        .unwrap();
    assert!(!marker.exists());
    assert!(!recovered.status().unwrap().lock_held);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn stop_binds_current_lease_and_never_targets_standing() {
    let (root, c, runner) = setup();
    profile(&root, "l4", "worker", 2., 4.);
    settings(&c, 2, 80.).unwrap();
    assert!(c.stop().is_err());
    assert!(c.stop_runtime(PIN, "standing").is_err());
    assert!(c.stop_runtime(WORKER, "old").is_err());
    c.stop_runtime(WORKER, "worker").unwrap();
    wait_until(|| !c.is_in_flight());
    assert_eq!(
        *runner.0.lock().unwrap(),
        [(ColabAction::Stop, WORKER.to_owned())]
    );
    let f = c.status().unwrap().fleet.unwrap();
    assert_eq!(
        f.active_workers,
        Some(1),
        "process exit cannot verify teardown"
    );
    assert!(
        f.runtimes
            .iter()
            .any(|r| r.pinned && r.endpoint_url.as_deref().unwrap().contains(":8099"))
    );
    let _ = fs::remove_dir_all(root);
}

#[test]
fn verified_worker_zero_leaves_standing_rate_and_lease() {
    let (root, c, _) = setup();
    profile(&root, "l4", "", 0., 0.);
    let path = root.join("qwen4-abliterated-colab-l4-warm/status.json");
    for (count, rate, verified) in [(1, 0., false), (0, 0.01, false), (0, 0., true)] {
        fs::write(
            &path,
            json!({"status":"stopped","teardown_verified":true,"target_assignments":count,
            "target_cu_per_hour":rate})
            .to_string(),
        )
        .unwrap();
        let f = c.status().unwrap().fleet.unwrap();
        assert_eq!(f.active_workers, verified.then_some(0));
        assert_eq!(f.cu_per_hour, verified.then_some(1.32));
        assert_eq!(
            f.runtimes
                .iter()
                .find(|r| r.runtime_id == WORKER)
                .unwrap()
                .teardown_verified,
            verified
        );
        assert_eq!(
            f.runtimes
                .iter()
                .find(|r| r.pinned)
                .unwrap()
                .lease_id
                .as_deref(),
            Some("standing")
        );
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn settings_and_targeted_stop_over_authenticated_routes() {
    let (root, c, _) = setup();
    let ctrl: Arc<dyn ColabController> = c;
    let (s, p) = empty_snap();
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let send = |method, path, body| {
        route_with_colab(
            &req_bytes(method, path, Some(&format!("Bearer {TEST_TOKEN}")), body),
            &snap,
            Some(&ctrl),
            Some(&test_token()),
            Utc::now(),
        )
    };
    let resp = send(
        "PATCH",
        COLAB_SETTINGS_PATH,
        r#"{"max_concurrent_runtimes":2}"#,
    );
    assert_eq!(resp.status, 200);
    assert_eq!(parse_body(&resp)["fleet"]["max_concurrent_runtimes"], 2);
    let resp = send(
        "POST",
        COLAB_STOP_PATH,
        r#"{"runtime_id":"t4-qwen4-abliterated","lease_id":"standing"}"#,
    );
    assert_eq!(resp.status, 409);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn can_dispatch_accepts_healthy_funded_and_fails_closed_on_unhealthy_or_unfunded() {
    let (root, c, _) = setup();
    let mut status = settings(&c, 2, 20.).unwrap();
    status.daily_settled_cu = Some(4.);
    let url = status.fleet.as_ref().unwrap().runtimes[0]
        .endpoint_url
        .clone()
        .unwrap();

    // Baseline fresh managed runtime ("ready") dispatches.
    assert!(status.fleet.as_ref().unwrap().can_dispatch(&status, &url));

    // Live-probed "healthy" funded managed runtime also dispatches.
    status.fleet.as_mut().unwrap().runtimes[0].endpoint_health = "healthy".into();
    assert!(status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    assert!(status.fleet.as_ref().unwrap().can_dispatch(&status, ""));

    // Unauthorized, stale, unknown, and probe-error health states fail closed.
    for health in [
        "authorization required",
        "stale",
        "unknown",
        "unreachable",
        "unavailable",
        "unverified",
    ] {
        status.fleet.as_mut().unwrap().runtimes[0].endpoint_health = health.into();
        assert!(
            !status.fleet.as_ref().unwrap().can_dispatch(&status, &url),
            "expected fail-closed for health={health}"
        );
    }

    // Restore healthy, then verify funding, commitment, and lease guards fail closed.
    status.fleet.as_mut().unwrap().runtimes[0].endpoint_health = "healthy".into();
    status.daily_cu_cap = Some(9.); // 4 settled + 6 committed > 9
    assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    status.daily_cu_cap = None;
    assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    status.daily_cu_cap = Some(20.);
    status.fleet.as_mut().unwrap().runtimes[0].committed_cu = None;
    assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    status.fleet.as_mut().unwrap().runtimes[0].committed_cu = Some(6.);
    status.fleet.as_mut().unwrap().runtimes[0].lease_id = None;
    assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_dispatch_requires_known_rate_and_blocks_bad_health() {
    let url = probe::endpoint(GpuTier::T4).to_owned();
    let mut status = ColabStatus {
        status: ColabRuntimeState::Running,
        gpu_tier: Some(GpuTier::T4),
        fleet: Some(RuntimeFleet {
            max_concurrent_runtimes: 1,
            runtimes: vec![RuntimeInfo {
                runtime_id: PIN.into(),
                tier: GpuTier::T4,
                status: ColabRuntimeState::Running,
                endpoint_url: Some(url.clone()),
                endpoint_health: "unknown".into(),
                pinned: true,
                lease_id: None,
                job: None,
                busy: None,
                idle_timeout_s: None,
                settled_cu: 0.,
                committed_cu: None,
                cu_per_hour: None,
                teardown_verified: false,
            }],
            cu_per_hour: None,
            committed_cu: None,
            active_workers: None,
        }),
        ..ColabStatus::unknown()
    };

    assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, &url));
    let fleet = status.fleet.as_mut().unwrap();
    fleet.cu_per_hour = Some(1.32);
    fleet.runtimes[0].cu_per_hour = Some(1.32);
    for health in ["unknown", "ready", "healthy"] {
        status.fleet.as_mut().unwrap().runtimes[0].endpoint_health = health.into();
        assert!(
            status.fleet.as_ref().unwrap().can_dispatch(&status, &url),
            "expected legacy dispatch for health={health}"
        );
    }
    for health in [
        "authorization required",
        "stale",
        "unreachable",
        "unavailable",
        "unverified",
    ] {
        status.fleet.as_mut().unwrap().runtimes[0].endpoint_health = health.into();
        assert!(
            !status.fleet.as_ref().unwrap().can_dispatch(&status, &url),
            "expected legacy fail-closed for health={health}"
        );
    }
}
