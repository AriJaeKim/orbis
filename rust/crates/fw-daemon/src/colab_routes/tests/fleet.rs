use super::*;

#[derive(Default)]
struct Record(Mutex<Vec<(ColabAction, String)>>);

impl ColabProcessRunner for Record {
    fn run_multi(
        &self,
        spec: &ColabCommandSpec,
        _cap: f64,
        _limit: u8,
        _label: Option<&str>,
    ) -> Result<ColabCommandOutput, ColabError> {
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
    assert_eq!(keepwarm(&status), KeepWarmDecision::StartTier(GpuTier::A100));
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
        status: &s,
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
