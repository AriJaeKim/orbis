use super::*;
use crate::colab_routes::ColabSettingsRequest;
use serde_json::json;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

fn status_ready_to_start() -> ColabStatus {
    ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Stopped,
        gpu_tier: Some(GpuTier::L4),
        model: Some("qwen4-35b".into()),
        settled_cu: Some(10.0),
        daily_settled_cu: Some(10.0),
        cap_cu: Some(200.0),
        daily_cu_cap: Some(200.0),
        idle_timeout_s: Some(3600),
        always_active: true,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    }
}

#[test]
fn config_defaults_off_and_validates_bounds() {
    for cfg in [
        json!({}),
        json!({"daemon_colab_keepwarm": null}),
        json!({"daemon_colab_keepwarm": true}),
        json!({"daemon_colab_keepwarm": {}}),
        json!({"daemon_colab_keepwarm": {"enabled": false, "tick_interval_s": 1}}),
        json!({"daemon_colab_keepwarm": {"enabled": "true"}}),
        json!({"daemon_colab_keepwarm": {"enabled": 1}}),
    ] {
        let parsed = ColabKeepWarmConfig::from_config(&cfg).unwrap();
        assert!(!parsed.enabled, "{cfg}");
        assert_eq!(parsed.preferred_tiers, vec![GpuTier::L4, GpuTier::T4]);
        assert!((parsed.min_balance_cu - 25.0).abs() < f64::EPSILON);
        assert_eq!(parsed.tick_interval_s, DEFAULT_KEEPWARM_TICK_INTERVAL_S);
    }

    let enabled = ColabKeepWarmConfig::from_config(&json!({
        "daemon_colab_keepwarm": {"enabled": true}
    }))
    .unwrap();
    assert!(enabled.enabled);
    assert_eq!(enabled.tick_interval_s, 60);
    assert_eq!(enabled.preferred_tiers, vec![GpuTier::L4, GpuTier::T4]);
    assert!((enabled.min_balance_cu - 25.0).abs() < f64::EPSILON);

    let custom = ColabKeepWarmConfig::from_config(&json!({
        "daemon_colab_keepwarm": {
            "enabled": true,
            "tick_interval_s": 30,
            "preferred_tiers": ["t4", "l4", "t4"],
            "min_balance_cu": 40.5
        }
    }))
    .unwrap();
    assert!(custom.enabled);
    assert_eq!(custom.tick_interval_s, 30);
    assert_eq!(custom.preferred_tiers, vec![GpuTier::T4, GpuTier::L4]);
    assert!((custom.min_balance_cu - 40.5).abs() < f64::EPSILON);

    for bad in [
        json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 29}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 0}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": "30"}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "tick_interval_s": 86401}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": []}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": ["v100"]}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "preferred_tiers": "l4"}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "min_balance_cu": -1.0}}),
        json!({"daemon_colab_keepwarm": {"enabled": true, "min_balance_cu": "25"}}),
    ] {
        assert!(
            ColabKeepWarmConfig::from_config(&bad).is_err(),
            "expected invalid config for {bad}"
        );
    }
}

#[test]
fn evaluate_keepwarm_idle_when_always_active_off() {
    let mut st = status_ready_to_start();
    st.always_active = false;
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Idle("always_active_off")
    );

    // Even if Running, always_active=false fails closed to Idle.
    st.status = ColabRuntimeState::Running;
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Idle("always_active_off")
    );
}

#[test]
fn evaluate_keepwarm_healthy_and_wait_starting() {
    let mut st = status_ready_to_start();
    st.status = ColabRuntimeState::Running;
    assert_eq!(
        evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Healthy
    );

    st.status = ColabRuntimeState::Starting;
    assert_eq!(
        evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::WaitStarting
    );
}

#[test]
fn evaluate_keepwarm_holds_on_unknown_or_below_floor_balance() {
    let st = status_ready_to_start();
    // Unknown balance (None) must hold, never coerce to 0.
    assert_eq!(
        evaluate_keepwarm(&st, None, &[GpuTier::L4, GpuTier::T4], 0.0),
        KeepWarmDecision::Hold("balance_below_floor_or_unknown")
    );
    // Non-finite or negative balance must hold.
    for bad_balance in [Some(f64::NAN), Some(f64::INFINITY), Some(-5.0), Some(24.99)] {
        assert_eq!(
            evaluate_keepwarm(&st, bad_balance, &[GpuTier::L4, GpuTier::T4], 25.0),
            KeepWarmDecision::Hold("balance_below_floor_or_unknown"),
            "balance={bad_balance:?}"
        );
    }
    // Invalid min_balance_cu floor fails closed.
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4], f64::NAN),
        KeepWarmDecision::Hold("balance_below_floor_or_unknown")
    );
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4], -1.0),
        KeepWarmDecision::Hold("balance_below_floor_or_unknown")
    );
    // Exact floor passes.
    assert_eq!(
        evaluate_keepwarm(&st, Some(25.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::StartTier(GpuTier::L4)
    );
}

#[test]
fn evaluate_keepwarm_holds_on_cu_cap_or_unknown_cu() {
    let mut st = status_ready_to_start();
    st.daily_settled_cu = Some(200.0);
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );

    // daily_cu_cap exceeded even if cap_cu is higher.
    st.settled_cu = Some(50.0);
    st.daily_settled_cu = Some(50.0);
    st.cap_cu = Some(200.0);
    st.daily_cu_cap = Some(50.0);
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );

    // Invalid daily_cu_cap (<= 0 or NaN) fails closed.
    st.settled_cu = Some(5.0);
    st.daily_settled_cu = Some(5.0);
    st.daily_cu_cap = Some(0.0);
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );

    // Unknown settled_cu or cap_cu fails closed.
    st.daily_cu_cap = Some(200.0);
    st.settled_cu = None;
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );
    st.settled_cu = Some(5.0);
    st.cap_cu = None;
    assert_eq!(
        evaluate_keepwarm(&st, Some(100.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );
}

#[test]
fn evaluate_keepwarm_wakes_when_lifetime_settled_exceeds_daily_cap_with_banked_balance() {
    // Lifetime settled_cu (1709.4) > daily_cu_cap (500.0), daily_settled_cu is Some(10.0)
    // below daily cap, colab_balance.json has 2891.27 CU banked, and always_active is true
    // -> must wake Colab instead of holding.
    let mut st = ColabStatus {
        fleet: None,
        status: ColabRuntimeState::Stopped,
        gpu_tier: Some(GpuTier::L4),
        model: Some("qwen4-35b".into()),
        settled_cu: Some(1709.4),
        daily_settled_cu: Some(10.0),
        cap_cu: Some(500.0),
        daily_cu_cap: Some(500.0),
        idle_timeout_s: Some(3600),
        always_active: true,
        lock_held: false,
        per_runtime_cu_cap: None,
        last_error: None,
    };
    assert_eq!(
        evaluate_keepwarm(&st, Some(2891.27), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::StartTier(GpuTier::L4)
    );

    // Unknown daily_settled_cu when daily_cu_cap is Some must fail closed (Hold).
    st.daily_settled_cu = None;
    assert_eq!(
        evaluate_keepwarm(&st, Some(2891.27), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::Hold("cu_cap_reached_or_unknown")
    );
}

#[test]
fn evaluate_keepwarm_selects_preferred_or_fallback_tier() {
    let st = status_ready_to_start();
    assert_eq!(
        evaluate_keepwarm(&st, Some(120.0), &[GpuTier::L4, GpuTier::T4], 25.0),
        KeepWarmDecision::StartTier(GpuTier::L4)
    );
    assert_eq!(
        evaluate_keepwarm(&st, Some(120.0), &[GpuTier::T4], 25.0),
        KeepWarmDecision::StartTier(GpuTier::T4)
    );
    // Empty slice falls back safely to L4.
    assert_eq!(
        evaluate_keepwarm(&st, Some(120.0), &[], 25.0),
        KeepWarmDecision::StartTier(GpuTier::L4)
    );
}

#[test]
fn compute_backoff_is_exponential_and_bounded() {
    let base = Duration::from_secs(30);
    let max = Duration::from_secs(900);
    assert_eq!(compute_backoff(base, 0, max), Duration::from_secs(30));
    assert_eq!(compute_backoff(base, 1, max), Duration::from_secs(60));
    assert_eq!(compute_backoff(base, 2, max), Duration::from_secs(120));
    assert_eq!(compute_backoff(base, 3, max), Duration::from_secs(240));
    assert_eq!(compute_backoff(base, 4, max), Duration::from_secs(480));
    assert_eq!(compute_backoff(base, 5, max), Duration::from_secs(900));
    assert_eq!(compute_backoff(base, 20, max), Duration::from_secs(900));
}

#[test]
fn read_colab_balance_for_dir_is_fail_closed() {
    let root = crate::storage::tests::temp_root("fw-keepwarm-balance");
    let daemon = root.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    assert_eq!(read_colab_balance_for_dir(&daemon), None);

    fs::write(root.join(COLAB_BALANCE_FILE_NAME), br#"{"balance_cu": 42}"#).unwrap();
    assert_eq!(read_colab_balance_for_dir(&daemon), Some(42.0));

    fs::write(daemon.join(COLAB_BALANCE_FILE_NAME), b"{corrupt").unwrap();
    assert_eq!(read_colab_balance_for_dir(&daemon), None);

    fs::write(
        daemon.join(COLAB_BALANCE_FILE_NAME),
        br#"{"balance_cu": -1.0}"#,
    )
    .unwrap();
    assert_eq!(read_colab_balance_for_dir(&daemon), None);

    fs::write(
        daemon.join(COLAB_BALANCE_FILE_NAME),
        br#"{"balance_cu": 142.5}"#,
    )
    .unwrap();
    assert_eq!(read_colab_balance_for_dir(&daemon), Some(142.5));

    let _ = fs::remove_dir_all(&root);
}

struct LiveMockColabController {
    dir: Option<PathBuf>,
    state: Mutex<ColabStatus>,
    start_calls: Mutex<Vec<ColabStartRequest>>,
    fail_start_remaining: Mutex<usize>,
    fail_with: Mutex<Option<ColabError>>,
}

impl LiveMockColabController {
    fn new(initial: ColabStatus) -> Arc<Self> {
        Arc::new(Self {
            dir: None,
            state: Mutex::new(initial),
            start_calls: Mutex::new(Vec::new()),
            fail_start_remaining: Mutex::new(0),
            fail_with: Mutex::new(None),
        })
    }
}

impl ColabController for LiveMockColabController {
    fn state_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    fn status(&self) -> Result<ColabStatus, ColabError> {
        Ok(self.state.lock().unwrap().clone())
    }

    fn start(&self, req: &ColabStartRequest) -> Result<ColabStatus, ColabError> {
        self.start_calls.lock().unwrap().push(req.clone());
        let mut rem = self.fail_start_remaining.lock().unwrap();
        if *rem > 0 {
            *rem -= 1;
            let err = self
                .fail_with
                .lock()
                .unwrap()
                .clone()
                .unwrap_or_else(|| ColabError::Unavailable("gpu unavailable".into()));
            return Err(err);
        }
        let mut st = self.state.lock().unwrap();
        st.status = ColabRuntimeState::Running;
        if let Some(tier) = req.tier {
            st.gpu_tier = Some(tier);
        }
        Ok(st.clone())
    }

    fn stop(&self) -> Result<ColabStatus, ColabError> {
        let mut st = self.state.lock().unwrap();
        st.status = ColabRuntimeState::Stopped;
        Ok(st.clone())
    }

    fn update_settings(&self, req: &ColabSettingsRequest) -> Result<ColabStatus, ColabError> {
        let mut st = self.state.lock().unwrap();
        if let Some(always_active) = req.always_active {
            st.always_active = always_active;
        }
        if let Some(daily_cu_cap) = req.daily_cu_cap {
            st.daily_cu_cap = Some(daily_cu_cap);
        }
        Ok(st.clone())
    }
}

fn wait_until(timeout: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        thread::sleep(Duration::from_millis(5));
    }
    cond()
}

#[test]
fn estop_missing_directory_holds_keepwarm() {
    let mock = LiveMockColabController::new(status_ready_to_start());
    let mut worker = ColabKeepWarmWorker::spawn_with_balance_reader(
        mock.clone(),
        ColabKeepWarmConfig::default(),
        Arc::new(|| Some(100.0)),
    ).unwrap();
    assert!(wait_until(Duration::from_secs(2), || worker.snapshot().ticks > 0));
    worker.shutdown();
    assert_eq!(worker.snapshot().last_decision, Some(KeepWarmDecision::Hold(crate::estop::BLOCKED)));
    assert!(mock.start_calls.lock().unwrap().is_empty());
}

#[test]
fn estop_custom_balance_reader_uses_controller_directory() {
    let tmp = crate::storage::tests::TempDir::new("estop-keepwarm");
    crate::estop::engage(tmp.path(), None, chrono::Utc::now()).unwrap();
    let mut mock = LiveMockColabController::new(status_ready_to_start());
    Arc::get_mut(&mut mock).unwrap().dir = Some(tmp.path().to_owned());
    let mut worker = ColabKeepWarmWorker::spawn_with_balance_reader(
        mock.clone(),
        ColabKeepWarmConfig::default(),
        Arc::new(|| Some(100.0)),
    ).unwrap();
    assert!(wait_until(Duration::from_secs(2), || worker.snapshot().ticks > 0));
    worker.shutdown();
    assert_eq!(worker.snapshot().last_decision, Some(KeepWarmDecision::Hold(crate::estop::BLOCKED)));
    assert!(mock.start_calls.lock().unwrap().is_empty());
    crate::estop::clear(tmp.path()).unwrap();
}

#[test]
fn worker_auto_starts_when_stopped_and_shuts_down_cleanly() {
    let mock = LiveMockColabController::new(status_ready_to_start());
    let balance_reads = Arc::new(AtomicUsize::new(0));
    let reads_clone = Arc::clone(&balance_reads);
    let reader: BalanceReader = Arc::new(move || {
        reads_clone.fetch_add(1, Ordering::Relaxed);
        Some(100.0)
    });

    let dir = crate::storage::tests::TempDir::new("keepwarm-start");
    let mut worker = ColabKeepWarmWorker::spawn_inner(
        Arc::clone(&mock) as Arc<dyn ColabController>,
        vec![GpuTier::L4, GpuTier::T4],
        25.0,
        Duration::from_millis(15),
        Duration::from_millis(60),
        reader,
        Some(dir.path().to_owned()),
    )
    .unwrap();

    assert!(wait_until(Duration::from_secs(2), || {
        let snap = worker.snapshot();
        snap.ticks >= 2 && snap.last_decision == Some(KeepWarmDecision::Healthy)
    }));

    let calls = mock.start_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].tier, Some(GpuTier::L4));
    assert!(balance_reads.load(Ordering::Relaxed) >= 1);

    let started_at = Instant::now();
    worker.shutdown();
    assert!(started_at.elapsed() < Duration::from_secs(1));
}

#[test]
fn worker_applies_backoff_and_fallback_tier_on_start_failures() {
    let mock = LiveMockColabController::new(status_ready_to_start());
    *mock.fail_start_remaining.lock().unwrap() = 2;
    *mock.fail_with.lock().unwrap() = Some(ColabError::Unavailable("L4 capacity full".into()));

    let reader: BalanceReader = Arc::new(|| Some(100.0));
    let dir = crate::storage::tests::TempDir::new("keepwarm-start");
    let mut worker = ColabKeepWarmWorker::spawn_inner(
        Arc::clone(&mock) as Arc<dyn ColabController>,
        vec![GpuTier::L4, GpuTier::T4],
        25.0,
        Duration::from_millis(20),
        Duration::from_millis(80),
        reader,
        Some(dir.path().to_owned()),
    )
    .unwrap();

    // Wait until the two initial failures recover on the 3rd attempt.
    assert!(wait_until(Duration::from_secs(3), || {
        mock.status().unwrap().status == ColabRuntimeState::Running
    }));

    let calls = mock.start_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].tier, Some(GpuTier::L4));
    assert_eq!(calls[1].tier, Some(GpuTier::T4));
    assert_eq!(calls[2].tier, Some(GpuTier::L4));

    // Verify consecutive failures never spin-loop when persistently failing.
    *mock.state.lock().unwrap() = status_ready_to_start();
    *mock.fail_start_remaining.lock().unwrap() = 100;
    assert!(wait_until(Duration::from_secs(2), || {
        worker.snapshot().consecutive_failures >= 2
    }));
    let snap = worker.snapshot();
    assert!(snap.last_delay >= Duration::from_millis(40));

    worker.shutdown();
}

#[test]
fn worker_interrupts_long_sleep_on_shutdown() {
    let mut st = status_ready_to_start();
    st.always_active = false;
    let mock = LiveMockColabController::new(st);
    let reader: BalanceReader = Arc::new(|| None);

    let mut worker = ColabKeepWarmWorker::spawn_with_balance_reader(
        Arc::clone(&mock) as Arc<dyn ColabController>,
        ColabKeepWarmConfig {
            enabled: true,
            tick_interval_s: 3600,
            preferred_tiers: vec![GpuTier::L4, GpuTier::T4],
            min_balance_cu: 25.0,
        },
        reader,
    )
    .unwrap();

    assert!(wait_until(Duration::from_secs(1), || {
        worker.snapshot().ticks >= 1
    }));
    let t0 = Instant::now();
    worker.shutdown();
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert!(mock.start_calls.lock().unwrap().is_empty());
}

#[test]
fn estop_holds_keepwarm_until_clear() {
    let dir = crate::storage::tests::TempDir::new("estop-keepwarm");
    let mock = LiveMockColabController::new(status_ready_to_start());
    crate::estop::engage(dir.path(), None, chrono::Utc::now()).unwrap();
    let mut worker = ColabKeepWarmWorker::spawn_inner(
        Arc::clone(&mock) as Arc<dyn ColabController>,
        vec![GpuTier::L4],
        25.0,
        Duration::from_millis(15),
        Duration::from_millis(60),
        Arc::new(|| Some(100.0)),
        Some(dir.path().to_owned()),
    ).unwrap();
    assert!(wait_until(Duration::from_secs(2), ||
        worker.snapshot().last_decision == Some(KeepWarmDecision::Hold(crate::estop::BLOCKED))));
    assert!(mock.start_calls.lock().unwrap().is_empty());
    crate::estop::clear(dir.path()).unwrap();
    assert!(wait_until(Duration::from_secs(2), || worker.snapshot().last_started_tier.is_some()
        || mock.status().unwrap().status == ColabRuntimeState::Running));
    worker.shutdown();
    assert_eq!(mock.start_calls.lock().unwrap().len(), 1);
}
