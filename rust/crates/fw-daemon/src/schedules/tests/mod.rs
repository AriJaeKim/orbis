use super::service::is_transient_cli_failure;
use super::store::PersistedSchedules;
use super::*;
use chrono::{DateTime, Utc};
use std::{
    collections::BTreeMap,
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, atomic::Ordering},
    thread,
    time::Duration,
};

mod cadence;
mod catalog;
mod dispatch;
mod durable;
mod editing;
mod execution;
mod fencing;
mod incidents;
mod monitor;
mod notepad;
mod observed;
mod occurrences;
mod persistence;
mod preview;
mod quota;
mod resource_limits;
mod retry_ladder;
mod routing;
mod shared_state_recovery;
mod stall;

fn sample_req(cadence: ScheduleCadence) -> CreateScheduleRequest {
    CreateScheduleRequest {
        monitor: None,
        read_only: false, target_node: None,
        route: Default::default(),
        actions_mode: Default::default(),
        backlog_repo: None,
        core_id: None,
        name: "15-min FW tick".into(),
        prompt: "Drain CORE and refill freed slots.".into(),
        cadence,
        category: None,
        execution_mode: ExecutionMode::Direct,
        use_schedule_provider: false,
        target_thread_id: Some("neon-main".into()),
        provider: Some("gemini".into()),
        model: Some("gemini-4-neon".into()),
        compute: None,
        reasoning_effort: None,
        max_iterations: None,
        status: None,
        timezone: None,
    }
}

fn temp_test_dir(prefix: &str) -> PathBuf {
    let mut suffix = [0u8; 4];
    getrandom::fill(&mut suffix).unwrap();
    std::env::temp_dir().join(format!("{prefix}-{}", hex::encode(suffix)))
}

fn rfc3339_ms(raw: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw)
        .expect("valid RFC3339 timestamp")
        .timestamp_millis()
}

/// Interval used by the occurrence-outcome tests, and its length in ms.
const OUTCOME_TEST_INTERVAL_SECS: u64 = 60;
const OUTCOME_TEST_INTERVAL_MS: i64 = 60_000;
const OUTCOME_TEST_START_MS: i64 = 1_000_000;

fn interval_req(name: &str, interval_secs: u64) -> CreateScheduleRequest {
    let mut req = sample_req(ScheduleCadence::Interval { interval_secs });
    req.name = name.into();
    req
}

fn invalid_input(result: Result<impl std::fmt::Debug, ScheduleError>) -> bool {
    matches!(result, Err(ScheduleError::InvalidInput(_)))
}

fn outcome_of(service: &ScheduleService, id: &str) -> Option<String> {
    service.store().get(id).unwrap().unwrap().last_outcome
}

/// Longest a worker test waits for the background thread to act.
const WORKER_TEST_WAIT: Duration = Duration::from_secs(10);
const WORKER_TEST_POLL: Duration = Duration::from_millis(5);

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + WORKER_TEST_WAIT;
    while std::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        thread::sleep(WORKER_TEST_POLL);
    }
    done()
}

#[test]
fn estop_pauses_tick_and_manual_drain_without_consuming_runs() {
    let root = crate::storage::tests::TempDir::new("estop-schedules");
    let store = ScheduleStore::open(root.path().join(SCHEDULES_FILE_NAME)).unwrap();
    let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    let manual = service.store().create(interval_req("manual", 600), 0).unwrap();
    service.store().create(interval_req("cadence", 60), 0).unwrap();
    service.request_run(&manual.id, 1_000).unwrap();
    crate::estop::engage(root.path(), None, Utc::now()).unwrap();
    assert_eq!(service.tick(60_000).succeeded, 0);
    assert_eq!(service.last_deferred_reason().as_deref(), Some("estop_active"));
    assert!(matches!(service.request_run(&manual.id, 60_000),
        Err(ScheduleError::Io(reason)) if reason == "estop_active"));
    assert_eq!(service.pending_runs(), 1);
    assert_eq!(service.drain_manual(60_000).succeeded, 0);
    assert_eq!(service.drain_pending(60_000).succeeded, 0);
    crate::estop::clear(root.path()).unwrap();
    assert_eq!(service.tick(60_001).succeeded, 2);
    assert_eq!(service.last_deferred_reason(), None);
    assert_eq!(service.tick(60_002).succeeded, 0);
}

#[test]
fn estop_shutdown_leaves_pending_run_queued() {
    let root = crate::storage::tests::TempDir::new("estop-shutdown");
    let access = ScheduleAccess::open(root.path());
    let service = access.service().unwrap();
    let now = Utc::now().timestamp_millis();
    let manual = service.store().create(interval_req("manual", 600), now).unwrap();
    service.request_run(&manual.id, now).unwrap();
    crate::estop::engage(root.path(), None, Utc::now()).unwrap();
    let mut worker = SchedulerWorker::spawn(Arc::clone(service), Duration::from_secs(60)).unwrap();
    let shutdown = thread::spawn(move || worker.shutdown());
    let finished = wait_until(|| shutdown.is_finished());
    if !finished {
        crate::estop::clear(root.path()).unwrap();
    }
    assert!(finished, "shutdown stalled while paused");
    shutdown.join().unwrap();
    assert_eq!(service.pending_runs(), 1);
}

#[test]
fn estop_bare_persisted_filename_uses_working_directory() {
    use std::path::Path;
    let mut store = ScheduleStore::in_memory();
    assert_eq!(store.state_dir(), None);
    store.path = Some(PathBuf::from(SCHEDULES_FILE_NAME));
    assert_eq!(store.state_dir(), Some(Path::new(".")));
    let service = ScheduleService::new(store, Box::new(RecordOnlyDispatcher));
    assert_eq!(service.state_dir(), Some(Path::new(".")));
    if !Path::new("ESTOP").exists() {
        assert!(!service.estopped());
        assert_eq!(service.check_lease(), Ok(()));
        assert_eq!(service.last_deferred_reason(), None);
    }
}
