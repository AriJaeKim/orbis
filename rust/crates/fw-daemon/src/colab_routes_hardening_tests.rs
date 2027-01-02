//! Regression tests for the Astra review of ad-hoc Colab start/stop and `POST /v1/colab/clear-lock`.

use super::*;
use crate::http::{BearerToken, Snapshot, route_with_colab};
use chrono::Utc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
/// A pid no live process can hold on any supported platform.
const DEAD_PID: u32 = 4_000_000_000;

/// Open/close latch so a test can hold a runner in flight without relying on wall-clock sleeps.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let guard = self.open.lock().unwrap();
        // Bounded so a failing test cannot hang the suite.
        let _ = self
            .cv
            .wait_timeout_while(guard, Duration::from_secs(30), |open| !*open)
            .unwrap();
    }
}

struct SlowRunner {
    delay: Duration,
    gate: Option<Arc<Gate>>,
    calls: AtomicUsize,
    idle_balance: Option<f64>,
    result: Result<ColabCommandOutput, ColabError>,
}

impl ColabProcessRunner for SlowRunner {
    fn idle_balance(&self, _: &str) -> Option<f64> {
        self.idle_balance
    }

    fn run(&self, _spec: &ColabCommandSpec) -> Result<ColabCommandOutput, ColabError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match &self.gate {
            Some(gate) => gate.wait(),
            None => thread::sleep(self.delay),
        }
        self.result.clone()
    }
}

fn runner(delay_ms: u64, result: Result<ColabCommandOutput, ColabError>) -> Arc<SlowRunner> {
    Arc::new(SlowRunner {
        delay: Duration::from_millis(delay_ms),
        gate: None,
        calls: AtomicUsize::new(0),
        idle_balance: Some(96.5),
        result,
    })
}

fn fw_dir_with_headroom(label: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = crate::storage::tests::temp_root(label);
    let fw_dir = root.join("fw");
    let toggles = fw_dir.join("personal-live").join("toggles.json");
    fs::create_dir_all(toggles.parent().unwrap()).unwrap();
    let l4 = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    fs::create_dir_all(&l4).unwrap();
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    fs::write(
        l4.join("budget.json"),
        format!(
            r#"{{"spent": 10.0, "daily_date": "{today}", "daily_spent": 10.0, "active": null}}"#
        ),
    )
    .unwrap();
    fs::write(
        l4.join("last-result.json"),
        r#"{"status": "stopped", "model": "m", "cap_cu": 200.0, "settled_cu": 10.0, "idle_timeout_s": 3600}"#,
    )
    .unwrap();
    (root, fw_dir, toggles)
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if predicate() {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(predicate(), "condition was not met before timeout");
}

fn post_clear_lock(
    ctrl: Option<&Arc<dyn ColabController>>,
    auth: bool,
    body: &str,
) -> (u16, Value) {
    let (s, p) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let tok = BearerToken::new(TOKEN).expect("token");
    let mut raw = format!("POST {COLAB_CLEAR_LOCK_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n");
    if auth {
        raw.push_str(&format!("Authorization: Bearer {TOKEN}\r\n"));
    }
    raw.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
    let resp = route_with_colab(raw.as_bytes(), &snap, ctrl, Some(&tok), Utc::now());
    let value = serde_json::from_slice(&resp.body).unwrap_or(Value::Null);
    (resp.status, value)
}

// P1: secrets never reach `last_error`.
#[test]
fn runner_failure_message_scrubs_bearer_and_token_secrets() {
    let spec = ColabCommandSpec {
        program: "python".into(),
        args: Vec::new(),
        action: ColabAction::Start,
        profile: "t4-qwen4-abliterated",
        tier: GpuTier::T4,
    };
    let stderr = "trace\nRuntimeError: Authorization: Bearer SECRET token=SECRET\n";
    let msg = runner_failure_message(&spec, "1", "", stderr);
    assert!(!msg.contains("SECRET"), "{msg}");
    assert!(msg.contains("RuntimeError:"), "{msg}");
    assert!(msg.ends_with("last-error.txt"), "{msg}");

    let json_reason = r#"{"error": "denied key=SECRET Authorization: Bearer SECRET"}"#;
    let msg = runner_failure_message(&spec, "1", json_reason, "");
    assert!(!msg.contains("SECRET"), "{msg}");

    // Any other path into `last_error` is scrubbed by the status sanitizer too.
    let mut status = ColabStatus::unknown();
    status.last_error = Some("boom token=SECRET https://colab.example/x?k=SECRET".into());
    let clean = status.sanitized().last_error.expect("kept");
    assert!(
        !clean.contains("SECRET") && !clean.contains("https://"),
        "{clean}"
    );
}

// P1: `Stopping`, never `Stopped`, until the stop runner has finished.
#[test]
fn stop_reports_stopping_until_runner_finishes() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-stopping");
    // The runner executes on a spawned thread, so hold it on a latch (not a sleep) until released.
    let gate = Arc::new(Gate::default());
    let slow = Arc::new(SlowRunner {
        delay: Duration::ZERO,
        gate: Some(gate.clone()),
        calls: AtomicUsize::new(0),
        idle_balance: Some(96.5),
        result: Ok(ColabCommandOutput::default()),
    });
    let ctrl = LocalColabController::new(&fw_dir, &toggles, slow.clone());

    assert_eq!(ctrl.stop().unwrap().status, ColabRuntimeState::Stopping);
    assert_eq!(ctrl.status().unwrap().status, ColabRuntimeState::Stopping);
    // A repeated stop while in flight coalesces and still reports Stopping.
    assert_eq!(ctrl.stop().unwrap().status, ColabRuntimeState::Stopping);
    // Wait for the spawned runner thread to actually start before counting calls.
    wait_until(|| slow.calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(slow.calls.load(Ordering::SeqCst), 1);
    assert_eq!(ctrl.status().unwrap().status, ColabRuntimeState::Stopping);

    gate.release();
    wait_until(|| !ctrl.is_in_flight());
    assert_eq!(ctrl.status().unwrap().status, ColabRuntimeState::Stopped);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn stopping_serializes_as_snake_case_and_keepwarm_waits() {
    assert_eq!(
        serde_json::to_value(ColabRuntimeState::Stopping).unwrap(),
        "stopping"
    );
    let mut status = ColabStatus::unknown();
    status.status = ColabRuntimeState::Stopping;
    status.always_active = true;
    assert_eq!(
        crate::colab_keepwarm::evaluate_keepwarm(&status, Some(100.0), &[GpuTier::L4], 1.0),
        crate::colab_keepwarm::KeepWarmDecision::WaitStarting
    );
}

// Clear Lock: a stale lock is cleared, last_error is reset, and the refreshed status returns.
#[test]
fn clear_lock_route_clears_stale_lock_and_last_error() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-ok");
    let lock = root.join("admission.lock");
    fs::write(&lock, format!(r#"{{"token":"t","pid":{DEAD_PID}}}"#)).unwrap();
    let failing = runner(
        0,
        Err(ColabError::Unavailable("admission lock held".into())),
    );
    let ctrl = Arc::new(
        LocalColabController::new(&fw_dir, &toggles, failing)
            .with_admission_lock_path(Some(lock.clone())),
    );
    ctrl.start(&ColabStartRequest::default()).unwrap();
    wait_until(|| !ctrl.is_in_flight());
    assert!(ctrl.status().unwrap().last_error.is_some());
    fs::write(fw_dir.join(".colab-run-unverified"), "x").unwrap();
    assert!(matches!(
        ctrl.start(&ColabStartRequest::default()),
        Err(ColabError::Conflict(_))
    ));

    let dynamic: Arc<dyn ColabController> = ctrl.clone();
    let (status, body) = post_clear_lock(Some(&dynamic), true, r#"{"tier":"l4"}"#);
    assert_eq!(status, 200, "{body}");
    assert!(body.get("last_error").is_none(), "{body}");
    assert!(!lock.exists() && !fw_dir.join(".colab-run-unverified").exists());
    assert!(ctrl.status().unwrap().last_error.is_none());
    // Idempotent with an empty object body.
    assert_eq!(post_clear_lock(Some(&dynamic), true, "{}").0, 200);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn pinned_lock_requires_dead_owner_and_confirmed_remote_absence() {
    let (root, fw, toggles) = fw_dir_with_headroom("colab-pinned-recovery");
    let lock = root.join("admission.lock");
    let dir = fw.join("qwen4-abliterated-colab-t4-warm");
    fs::create_dir_all(&dir).unwrap();
    let budget = dir.join("budget.json");
    let pool = fw.join("colab-pool");
    fs::create_dir_all(&pool).unwrap();
    let meter = pool.join("meter.json");
    let today = Utc::now().date_naive().to_string();
    let original = json!({"spent":6,"daily_date":today,"daily_spent":2,
        "active":{"lease_id":"test","pinned":true,"session":"managed-test",
                  "lock":"pool-token","committed_cu":10}});
    fs::write(&budget, original.to_string()).unwrap();
    fs::write(dir.join("last-error.txt"), "launch failed token=SECRET").unwrap();
    for (pid, absent, baseline, expected) in [
        (std::process::id(), true, 100, 409),
        (DEAD_PID, false, 100, 409),
        (DEAD_PID, true, 95, 409),
        (DEAD_PID, true, 100, 200),
    ] {
        fs::write(&lock, json!({"pid":pid,"token":"pool-token"}).to_string()).unwrap();
        fs::write(
            &meter,
            json!({"balance":baseline,"lock":"pool-token"}).to_string(),
        )
        .unwrap();
        let mut probe = runner(0, Ok(ColabCommandOutput::default()));
        Arc::get_mut(&mut probe).unwrap().idle_balance = absent.then_some(96.5);
        let ctrl: Arc<dyn ColabController> = Arc::new(
            LocalColabController::new(&fw, &toggles, probe)
                .with_admission_lock_path(Some(lock.clone())),
        );
        let state = ctrl.status().unwrap();
        assert!(state.lock_held);
        let detail = state.last_error.unwrap();
        assert!(detail.contains("launch failed") && !detail.contains("SECRET"));
        let (code, body) = post_clear_lock(Some(&ctrl), true, "{}");
        assert_eq!(code, expected, "{body}");
        assert_eq!(lock.exists(), expected == 409);
        let ledger = serde_json::from_slice::<Value>(&fs::read(&budget).unwrap()).unwrap();
        let balance = crate::colab_keepwarm::read_colab_balance_for_dir(toggles.parent().unwrap());
        if expected == 200 {
            assert_eq!(balance, Some(96.5));
            assert_eq!(body["lock_held"], false);
            assert!(ledger["active"].is_null());
            assert_eq!(ledger["spent"], 9.5);
            assert_eq!(ledger["daily_spent"], 5.5);
            assert_eq!(body["daily_settled_cu"], 15.5);
        } else {
            assert_eq!(balance, None);
            assert_eq!(ledger, original);
        }
    }
}

#[test]
fn clear_lock_route_repairs_warm_ledgers_and_retry_consumes_cleared_receipts() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-warm");
    let t4 = fw_dir.join("qwen4-abliterated-colab-t4-warm");
    let legacy = fw_dir.join("qwen4-colab-warm");
    let other = fw_dir.join("unrelated-warm");
    let date = Utc::now().format("%Y-%m-%d").to_string();
    let mut budget = json!({"active":{"session":"old"}, "spent":12.5,
        "daily_date":date, "daily_spent":1.25});
    let result = json!({"status":"unverified", "model":"m", "settled_cu":12.5});
    for dir in [&t4, &legacy, &other] {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("budget.json"), budget.to_string()).unwrap();
        fs::write(dir.join("last-result.json"), result.to_string()).unwrap();
        fs::write(dir.join("last-error.txt"), "teardown failed").unwrap();
    }
    let read = |path: PathBuf| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
    let local = Arc::new(
        LocalColabController::new(
            &fw_dir,
            &toggles,
            runner(0, Ok(ColabCommandOutput::default())),
        )
        .with_admission_lock_path(None),
    );
    let ctrl: Arc<dyn ColabController> = local.clone();
    for _ in 0..2 {
        let (status, body) = post_clear_lock(Some(&ctrl), true, r#"{"tier":"t4"}"#);
        assert_eq!(status, 200, "{body}");
    }
    assert_eq!(read(other.join("budget.json")), budget);
    assert!(other.join("last-error.txt").exists());
    budget["active"] = Value::Null;
    let mut cleared = result;
    cleared["status"] = json!("cleared");
    for dir in [&t4, &legacy] {
        assert_eq!(read(dir.join("budget.json")), budget);
        assert_eq!(read(dir.join("last-result.json")), cleared);
        assert!(!dir.join("last-error.txt").exists());
    }
    local.start(&ColabStartRequest::default()).unwrap();
    wait_until(|| !local.is_in_flight());
    for dir in [&t4, &legacy] {
        assert_eq!(read(dir.join("last-result.json"))["status"], "stopped");
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn clear_lock_preflights_all_profiles_before_mutating_any_state() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-preflight");
    let l4 = fw_dir.join("qwen4-abliterated-colab-l4-warm");
    let t4 = fw_dir.join("qwen-colab-t4-warm");
    fs::create_dir_all(&t4).unwrap();
    let marker = fw_dir.join(".colab-run-unverified");
    let receipt = l4.join("last-result.json");
    let original = r#"{"status":"unverified"}"#;
    fs::write(&receipt, original).unwrap();
    fs::write(&marker, "x").unwrap();
    let ctrl: Arc<dyn ColabController> = Arc::new(
        LocalColabController::new(
            &fw_dir,
            &toggles,
            runner(0, Ok(ColabCommandOutput::default())),
        )
        .with_admission_lock_path(None),
    );
    let busy = crate::storage::lock(&t4.join("service.lock"))
        .unwrap()
        .unwrap();
    assert_eq!(post_clear_lock(Some(&ctrl), true, "{}").0, 409);
    drop(busy);
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("last-error.txt"), "keep").unwrap();
    let guard =
        crate::storage::tests::RedirectGuard::new(fw_dir.join("qwen4-colab-g4-warm"), &outside);
    assert_eq!(post_clear_lock(Some(&ctrl), true, "{}").0, 503);
    drop(guard);
    fs::write(t4.join("budget.json"), "{broken").unwrap();
    assert_eq!(post_clear_lock(Some(&ctrl), true, "{}").0, 503);
    assert_eq!(fs::read_to_string(&receipt).unwrap(), original);
    assert!(marker.exists() && outside.join("last-error.txt").exists());
    let _ = fs::remove_dir_all(root);
}

// Clear Lock: refused (409) while a local runner is alive, nothing removed.
#[test]
fn clear_lock_route_returns_409_while_runner_alive() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-live");
    let lock = root.join("admission.lock");
    fs::write(
        &lock,
        format!(r#"{{"token":"t","pid":{}}}"#, std::process::id()),
    )
    .unwrap();
    let error = fw_dir.join("qwen4-abliterated-colab-l4-warm/last-error.txt");
    fs::write(&error, "keep").unwrap();
    let idle = runner(0, Ok(ColabCommandOutput::default()));
    let ctrl: Arc<dyn ColabController> = Arc::new(
        LocalColabController::new(&fw_dir, &toggles, idle)
            .with_admission_lock_path(Some(lock.clone())),
    );
    let (status, body) = post_clear_lock(Some(&ctrl), true, "{}");
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "colab_state_conflict");
    assert!(lock.exists() && error.exists());
    let _ = fs::remove_dir_all(&root);
}

// Clear Lock: refused (409) while a start/stop runner is still in flight.
#[test]
fn clear_lock_route_returns_409_while_runner_in_flight() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-inflight");
    let lock = root.join("admission.lock");
    fs::write(&lock, format!(r#"{{"pid":{DEAD_PID}}}"#)).unwrap();
    let slow = runner(400, Ok(ColabCommandOutput::default()));
    let local = Arc::new(
        LocalColabController::new(&fw_dir, &toggles, slow)
            .with_admission_lock_path(Some(lock.clone())),
    );
    local.start(&ColabStartRequest::default()).unwrap();
    let ctrl: Arc<dyn ColabController> = local.clone();
    let (status, _) = post_clear_lock(Some(&ctrl), true, "{}");
    assert_eq!(status, 409);
    assert!(lock.exists());
    wait_until(|| !local.is_in_flight());
    assert_eq!(post_clear_lock(Some(&ctrl), true, "{}").0, 200);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn clear_lock_route_requires_auth_and_strict_object_body() {
    let (root, fw_dir, toggles) = fw_dir_with_headroom("fw-colab-clear-strict");
    let idle = runner(0, Ok(ColabCommandOutput::default()));
    let ctrl: Arc<dyn ColabController> =
        Arc::new(LocalColabController::new(&fw_dir, &toggles, idle).with_admission_lock_path(None));
    assert_eq!(post_clear_lock(Some(&ctrl), false, "{}").0, 401);
    for bad in [
        "",
        "   ",
        "\r\n\t",
        "[]",
        "null",
        r#"{"tier":"v100"}"#,
        r#"{"extra":1}"#,
        "{not json",
    ] {
        assert_eq!(post_clear_lock(Some(&ctrl), true, bad).0, 400, "{bad}");
    }
    assert_eq!(post_clear_lock(None, true, "{}").0, 503);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn admission_is_visible_before_setup_and_ready_suppresses_old_errors() {
    let (root, fw, toggles) = fw_dir_with_headroom("colab-retry");
    let lock = root.join("admission.lock");
    fs::write(&lock, "{}").unwrap();
    let controller = |path: &Path| {
        LocalColabController::new(path, &toggles, runner(0, Ok(ColabCommandOutput::default())))
            .with_admission_lock_path(Some(lock.clone()))
    };
    assert!(
        controller(&root.join("missing"))
            .status()
            .unwrap()
            .lock_held
    );
    let dir = fw.join("qwen4-abliterated-colab-t4-warm");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        fw.join("qwen4-abliterated-colab-l4-warm/last-error.txt"),
        "failed worker",
    )
    .unwrap();
    fs::write(dir.join("last-error.txt"), "failed first launch").unwrap();
    fs::write(
        dir.join("budget.json"),
        r#"{"spent":0,"active":{"lease_id":"test"}}"#,
    )
    .unwrap();
    fs::write(
        dir.join("status.json"),
        r#"{"status":"ready","lease_id":"test"}"#,
    )
    .unwrap();
    let state = controller(&fw).status().unwrap();
    assert_eq!(state.status, ColabRuntimeState::Running);
    assert!(state.last_error.is_none());
}
