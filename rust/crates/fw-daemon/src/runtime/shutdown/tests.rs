use super::*;
use crate::{
    hook_timers::{
        HookExecutionResult, HookTimerCadence, HookTimerExecutor, HookTimerRecord,
        HookTimerService, HookTimerStore, SubprocessHookTimerExecutor,
    },
    schedules::{
        DueScheduleRun, ScheduleCadence, ScheduleDispatcher, ScheduleService, ScheduleStore,
    },
    http::{BearerToken, Snapshot},
    runtime::interrupt,
    storage::{atomic, tests::temp_root},
    web_host_routes::{
        PromptError, PromptExecutionOutput, PromptExecutor, ResolvedPromptRequest, WebHostConfig,
    },
};
use serde_json::json;
use std::{
    io::{Read, Write},
    net::TcpStream,
    sync::{Mutex, mpsc::{Receiver, Sender}},
};

const BUDGET: Duration = Duration::from_secs(30);
const STARTED: Duration = Duration::from_secs(20);
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const TICK: Duration = Duration::from_millis(20);

fn workers() -> Workers {
    Workers {
        colab_keepwarm: None,
        rag_auto_sync: None,
        feature_requests: None,
        hook_timers: None,
        scheduler: None,
        phone_pwa: None,
        agy_sessions: Default::default(),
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

/// Runs like a real provider process: until it ends or a restart interrupts its thread.
struct UntilInterrupted;

impl PromptExecutor for UntilInterrupted {
    fn execute(&self, _: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        let until = Instant::now() + BUDGET;
        while !interrupt::thread_interrupted() && Instant::now() < until {
            thread::sleep(TICK);
        }
        Err(PromptError::Backend("interrupted".into()))
    }
}

fn post_ad_hoc(server: &LoopbackServer) -> (u16, String) {
    let body = json!({"prompt": "wait", "provider": "qwen4_local"}).to_string();
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket.set_read_timeout(Some(STARTED)).unwrap();
    write!(
        socket,
        "POST /v1/adhoc HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status, providers: &providers };
    assert!(server.serve_one(&snap).unwrap());
    let mut reply = String::new();
    socket.read_to_string(&mut reply).unwrap();
    let code = reply.split_whitespace().nth(1).unwrap().parse().unwrap();
    (code, reply)
}

#[test]
fn a_running_ad_hoc_prompt_blocks_idle_and_a_drain_refuses_new_ones() {
    let dir = temp_root("fw-shutdown-ad-hoc");
    let server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_rw_options(dir.clone(), dir)
        .with_web_host(WebHostConfig::new().with_prompt_executor(Arc::new(UntilInterrupted)));
    let server = Arc::new(server);
    let restart = server.restart_control().unwrap();
    let reading = || census(&restart, Some(&server), None, None);
    // The HTTP handlers carry the gate; here the test thread serves the requests.
    let _installed = interrupt::install_scoped(restart.gate());
    assert!(reading().is_idle());

    let (code, reply) = post_ad_hoc(&server);
    assert_eq!(code, 202, "{reply}");
    let running = reading();
    assert_eq!((running.admission_permits, running.prompts), (Some(0), Some(1)));
    assert!(!running.is_idle());

    restart.gate().close(Duration::from_secs(60));
    let (code, reply) = post_ad_hoc(&server);
    assert_eq!(code, 503, "{reply}");
    assert!(reply.contains("daemon_draining") && reply.contains("Retry-After: 30"), "{reply}");
    assert_eq!(reading().prompts, Some(1));

    let began = Instant::now();
    restart.gate().interrupt();
    wait_until(STARTED, || reading().is_idle());
    assert!(reading().is_idle());
    assert!(began.elapsed() < STARTED, "the worker did not see the restart");
}

#[test]
fn graceful_shutdown_commits_in_flight_runs_before_handoff() {
    use crate::failover_leases::tests::{alone, slow_shutdown_pair};
    use crate::schedules::{OccurrenceStatus, ScheduleAccess};
    struct InFlight(Sender<()>, Mutex<Receiver<()>>, Option<Box<dyn Fn() + Send + Sync>>);
    impl ScheduleDispatcher for InFlight {
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            self.0.send(()).unwrap();
            // finish drops the serving pool while the dispatch is in flight.
            assert!(matches!(self.1.lock().unwrap().recv_timeout(BUDGET), Err(RecvTimeoutError::Disconnected)));
            if let Some(advance) = &self.2 {
                advance();
            }
            Ok("finished".into())
        }
    }
    let (owner, advance) = slow_shutdown_pair();
    for (balancer, clock) in [(alone(), None), (owner, Some(advance))] {
        let dir = crate::storage::tests::TempDir::new("shutdown-schedule");
        let (started, waiting) = mpsc::channel();
        let (serving, stopped) = mpsc::channel();
        let access = ScheduleAccess::open_with_dispatcher(
            dir.path(), Box::new(InFlight(started, Mutex::new(stopped), clock.map(|f| Box::new(f) as _))),
        );
        access.bind_failover(balancer.clone());
        let service = access.service().unwrap();
        let request = json!({
            "name": "shutdown", "prompt": "p", "provider": "gemini",
            "cadence": ScheduleCadence::Interval { interval_secs: 3_000 },
        });
        let job = service.store().create(serde_json::from_value(request).unwrap(), an_hour_ago()).unwrap();
        let gate = AdmissionGate::default();
        let worker = SchedulerWorker::spawn_gated(service.clone(), TICK, gate.clone()).unwrap();
        waiting.recv_timeout(STARTED).unwrap();
        let stop = AtomicBool::new(true);
        let exit = Exit {
            dir: dir.path(), stop: &stop, restarting: false, gate: &gate,
            sessions: None, http: None, handoff: Some(balancer.clone()),
        };
        finish(exit, serving, Workers { scheduler: Some(worker), ..workers() });
        assert!(!balancer.can_dispatch());
        let stored = service.store().get(&job.id).unwrap().unwrap();
        assert_eq!(stored.run_history[0].status, OccurrenceStatus::Succeeded);
        assert_eq!(stored.last_outcome.as_deref(), Some("finished"));
    }
}

#[test]
fn an_ordinary_stop_admits_no_new_scheduled_work_while_the_serving_pool_drops() {
    struct Recording(Arc<Mutex<Vec<String>>>);
    impl ScheduleDispatcher for Recording {
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            self.0.lock().unwrap().push(run.name.clone());
            Ok("ran".into())
        }
    }
    /// A serving pool that is slow to drop while a schedule falls due.
    struct DueDuringDrop(Arc<ScheduleService>);
    impl Drop for DueDuringDrop {
        fn drop(&mut self) {
            let request = json!({
                "name": "late", "prompt": "p", "provider": "gemini",
                "cadence": ScheduleCadence::Interval { interval_secs: 3_000 },
            });
            self.0.store().create(serde_json::from_value(request).unwrap(), an_hour_ago()).unwrap();
            thread::sleep(TICK * 20);
        }
    }
    let dir = crate::storage::tests::TempDir::new("shutdown-admission");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let service = Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(), Box::new(Recording(seen.clone())),
    ));
    let gate = AdmissionGate::default();
    let worker = SchedulerWorker::spawn_gated(service.clone(), TICK, gate.clone()).unwrap();
    let stop = AtomicBool::new(true);
    let exit = Exit {
        dir: dir.path(), stop: &stop, restarting: false, gate: &gate,
        sessions: None, http: None, handoff: None,
    };
    finish(exit, DueDuringDrop(service), Workers { scheduler: Some(worker), ..workers() });
    assert!(seen.lock().unwrap().is_empty(), "{:?}", seen.lock().unwrap());
    assert!(gate.try_enter(crate::runtime::admission::WorkKind::Schedule).is_err());
}

#[test]
fn shutdown_waits_out_a_slow_renewal_and_still_hands_the_lease_off() {
    use crate::failover_leases::tests::{after_vote, draining, pair, poll};
    let (a, b) = pair();
    let (persisted, waiting) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    after_vote(&a, move || {
        persisted.send(()).unwrap();
        // Longer than the 1.5 s handoff wait that used to include this renewal.
        let _ = held.recv_timeout(BUDGET);
        true
    });
    let renewing = a.clone();
    let renewal = thread::spawn(move || poll(&renewing));
    waiting.recv_timeout(STARTED).unwrap();
    let releaser = thread::spawn(move || {
        thread::sleep(Duration::from_millis(2_500));
        release.send(()).unwrap();
    });
    let dir = temp_root("fw-shutdown-handoff");
    let (stop, gate) = (AtomicBool::new(true), AdmissionGate::default());
    let exit = Exit {
        dir: &dir, stop: &stop, restarting: false, gate: &gate,
        sessions: None, http: None, handoff: Some(a.clone()),
    };
    finish(exit, (), workers());
    assert!(draining(&b), "the daemon would have exited before the peer got the drain");
    releaser.join().unwrap();
    renewal.join().unwrap();
}
