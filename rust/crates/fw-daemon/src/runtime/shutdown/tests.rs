use super::*;
use crate::{
    hook_timers::{
        HookExecutionResult, HookTimerCadence, HookTimerExecutor, HookTimerRecord,
        HookTimerService, HookTimerStore, SubprocessHookTimerExecutor,
    },
    schedules::{
        DueScheduleRun, ScheduleCadence, ScheduleDispatcher, ScheduleService, ScheduleStore,
    },
    storage::{atomic, tests::temp_root},
};
use serde_json::json;
use std::sync::{Mutex, mpsc::Sender};

const BUDGET: Duration = Duration::from_secs(30);
const STARTED: Duration = Duration::from_secs(20);
const TICK: Duration = Duration::from_millis(20);

fn workers() -> Workers {
    Workers {
        colab_keepwarm: None,
        rag_auto_sync: None,
        feature_requests: None,
        hook_timers: None,
        scheduler: None,
        phone_pwa: None,
    }
}

/// Long enough ago that a new interval entry is due on the first tick.
fn an_hour_ago() -> i64 {
    chrono::Utc::now().timestamp_millis() - 3_600_000
}

/// Reports the start of a real child process.
struct Announced(Mutex<Sender<()>>);

impl HookTimerExecutor for Announced {
    fn execute(&self, timer: &HookTimerRecord, started_at_ms: i64) -> HookExecutionResult {
        let _ = self.0.lock().unwrap().send(());
        SubprocessHookTimerExecutor.execute(timer, started_at_ms)
    }
}

const BLOCK_VAR: &str = "FW_TEST_BLOCK_CHILD";

/// The child of the next test. Hook timers refuse symlinked programs, and some systems
/// install `sleep` as one, so the test binary runs itself.
#[test]
fn blocked_child() {
    if std::env::var_os(BLOCK_VAR).is_some() {
        thread::sleep(Duration::from_secs(120));
    }
}

#[test]
fn a_restart_ends_a_blocked_hook_timer() {
    let store = HookTimerStore::in_memory();
    let request = json!({
        "name": "blocked", "command": std::env::current_exe().unwrap(),
        "args": ["--exact", "runtime::shutdown::tests::blocked_child"],
        "env": { BLOCK_VAR: "1" }, "timeout_ms": 120_000,
        "cadence": HookTimerCadence::Interval { interval_secs: 60 },
    });
    let id = store
        .create(serde_json::from_value(request).unwrap(), an_hour_ago())
        .unwrap()
        .id;
    let (started, waiting) = mpsc::channel();
    let service = Arc::new(HookTimerService::new(
        store,
        Box::new(Announced(Mutex::new(started))),
    ));
    let gate = AdmissionGate::default();
    let worker = HookTimerWorker::spawn_gated(Arc::clone(&service), TICK, gate.clone()).unwrap();
    waiting.recv_timeout(STARTED).unwrap();
    let workers = Workers {
        hook_timers: Some(worker),
        ..workers()
    };
    assert!(interrupt_and_join(&gate, BUDGET, || {}, move || workers.shutdown()));
    assert_eq!(gate.held_work(), 0);
    let logs = serde_json::to_string(&service.store().get(&id).unwrap()).unwrap();
    assert!(logs.contains("daemon is restarting"), "{logs}");
}

/// Waits for its delegate, like a schedule that runs one, until the run is cancelled.
struct Delegating {
    seen: Arc<Mutex<Vec<String>>>,
    started: Mutex<Sender<()>>,
    cancelled: Mutex<Receiver<()>>,
}

impl ScheduleDispatcher for Delegating {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.seen.lock().unwrap().push(run.name.clone());
        let _ = self.started.lock().unwrap().send(());
        let _ = self.cancelled.lock().unwrap().recv();
        Err("cancelled".into())
    }
}

#[test]
fn a_restart_ends_a_blocked_scheduled_run_and_starts_no_other() {
    let store = ScheduleStore::in_memory();
    for name in ["first", "second"] {
        let request = json!({
            "name": name, "prompt": "p", "provider": "gemini",
            "cadence": ScheduleCadence::Interval { interval_secs: 3_000 },
        });
        store
            .create(serde_json::from_value(request).unwrap(), an_hour_ago())
            .unwrap();
    }
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (started, waiting) = mpsc::channel();
    let (cancel, cancelled) = mpsc::channel();
    let service = Arc::new(ScheduleService::new(
        store,
        Box::new(Delegating {
            seen: Arc::clone(&seen),
            started: Mutex::new(started),
            cancelled: Mutex::new(cancelled),
        }),
    ));
    let gate = AdmissionGate::default();
    let worker = SchedulerWorker::spawn_gated(service, TICK, gate.clone()).unwrap();
    waiting.recv_timeout(STARTED).unwrap();
    let workers = Workers {
        scheduler: Some(worker),
        ..workers()
    };
    let cancel = || {
        let _ = cancel.send(());
    };
    assert!(interrupt_and_join(&gate, BUDGET, cancel, move || workers.shutdown()));
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(gate.held_work(), 0);
}

#[test]
fn a_worker_that_ignores_the_restart_is_left_behind() {
    let (release, blocked) = mpsc::channel::<()>();
    let gate = AdmissionGate::default();
    let began = Instant::now();
    assert!(!interrupt_and_join(&gate, CANCEL_INTERVAL, || {}, move || {
        let _ = blocked.recv();
    }));
    assert!(gate.is_interrupted());
    assert!(began.elapsed() < BUDGET);
    drop(release);
}

#[test]
fn a_stop_overrides_a_restart_until_the_end() {
    let dir = temp_root("fw-shutdown-stop");
    let running = AtomicBool::new(false);
    assert_eq!(outcome(true, &running, &dir), RunOutcome::RestartRequested);
    assert_eq!(outcome(false, &running, &dir), RunOutcome::Finished);
    assert_eq!(outcome(true, &AtomicBool::new(true), &dir), RunOutcome::Finished);

    // `--stop` writes its marker while the workers are still ending.
    let marker = dir.join(STOP_MARKER_FILE);
    let gate = AdmissionGate::default();
    let exit = Exit {
        dir: &dir,
        stop: &running,
        restarting: true,
        gate: &gate,
        sessions: None,
        http: None,
        handoff: None,
    };
    let during = StopDuringDrop(marker);
    assert_eq!(finish(exit, during, workers()), RunOutcome::Finished);
}

struct StopDuringDrop(std::path::PathBuf);

impl Drop for StopDuringDrop {
    fn drop(&mut self) {
        atomic(&self.0, b"{}", None).unwrap();
    }
}
