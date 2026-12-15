use super::*;
use crate::modular_choices::{CALIBRATION_ID, ModularChoicesStore};

#[test]
fn durable_schedule_replay_returns_original_record_even_after_update() {
    let dir = crate::storage::tests::temp_root("durable-schedule");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let submit = |name: &str| {
        ScheduleStore::open(&path).unwrap().submit(
            CreateScheduleBody {
                client_request_id: Some("req".into()),
                schedule: interval_req(name, 60),
            },
            OUTCOME_TEST_START_MS,
        )
    };
    const RETRIES: usize = 20;
    let barrier = std::sync::Barrier::new(RETRIES);
    let results = thread::scope(|scope| {
        let jobs: Vec<_> = (0..RETRIES)
            .map(|_| {
                scope.spawn(|| {
                    barrier.wait();
                    submit("daily").unwrap()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    let created = &results[0];
    assert!(results.iter().all(|r| r == created));
    let store = ScheduleStore::open(&path).unwrap();
    let paused = store.pause(&created.id).unwrap();
    assert_eq!(submit("daily").unwrap(), paused);
    assert!(matches!(
        submit("other"),
        Err(ScheduleError::RequestConflict)
    ));
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn durable_catalog_restart_suppresses_same_occurrence_but_allows_next_tick() {
    struct Capture(AtomicUsize);
    use std::sync::atomic::AtomicUsize;
    impl ScheduleDispatcher for Capture {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, _: &DueScheduleRun) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("ok".into())
        }
    }
    let dir = crate::storage::tests::temp_root("durable-loop");
    let dispatcher = Arc::new(Capture(AtomicUsize::new(0)));
    let run = |at| {
        let service = ScheduleService::new(
            ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap(),
            Box::new(dispatcher.clone()),
        )
        .with_modular_choices(ModularChoicesStore::new(&dir));
        let id = service.run_catalog_loop_now(CALIBRATION_ID, at).unwrap();
        let report = service.tick(at);
        assert_eq!(report.store_error, None);
        id
    };
    let id = run(OUTCOME_TEST_START_MS);
    assert_eq!(run(OUTCOME_TEST_START_MS), id);
    assert_eq!(dispatcher.0.load(Ordering::SeqCst), 1);
    assert_ne!(run(OUTCOME_TEST_START_MS + OUTCOME_TEST_INTERVAL_MS), id);
    assert_eq!(dispatcher.0.load(Ordering::SeqCst), 2);
}

#[test]
fn durable_schedule_key_is_scoped_to_original_target() {
    let dir = crate::storage::tests::temp_root("target-scope");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let submit = |target: &str| {
        let mut schedule = interval_req("test", 60);
        schedule.target_thread_id = Some(target.into());
        schedule.prompt = format!("private {target}");
        store.submit(
            CreateScheduleBody {
                client_request_id: Some("key".into()),
                schedule,
            },
            OUTCOME_TEST_START_MS,
        )
    };
    let a = submit("a").unwrap();
    let b = submit("b").unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(submit("b").unwrap(), b);
    store
        .mutate_and_persist(|rows| {
            rows.get_mut(&a.id).unwrap().target_thread_id = Some("b".into());
            Ok((true, ()))
        })
        .unwrap();
    assert!(matches!(submit("a"), Err(ScheduleError::RequestConflict)));
}

#[test]
fn durable_builtin_console_busy_releases_only_its_receipt() {
    struct Busy;
    impl ScheduleDispatcher for Busy {
        fn durable_claim(&self) -> bool {
            true
        }
        fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
            if run.execution_mode == ExecutionMode::Console {
                Err(CONSOLE_BUSY.into())
            } else {
                Err("cli_failed: exit 101".into())
            }
        }
    }
    let dir = crate::storage::tests::temp_root("builtin-busy");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let now = OUTCOME_TEST_START_MS;
    let id = store.create(interval_req("demo", 60), now).unwrap().id;
    let (_, mut run) = store.run_now(&id, now).unwrap();
    run.schedule_id = format!("{BUILTIN_LOOP_SCHEDULE_PREFIX}{CALIBRATION_ID}");
    run.execution_mode = ExecutionMode::Console;
    let svc = ScheduleService::new(store, Box::new(Busy));
    let dispatch = |run| {
        svc.dispatch_runs(
            vec![run],
            now,
            std::time::Instant::now(),
            ScheduleTickReport::default(),
        )
    };
    let report = dispatch(run.clone());
    assert_eq!(report.deferred_busy, 1);
    assert!(report.store_error.is_none());
    let ticket = svc.store().reserve_execution(&run).unwrap().unwrap();
    ticket.release().unwrap();
    run.execution_mode = ExecutionMode::Direct;
    let report = dispatch(run.clone());
    assert_eq!((report.failed, report.retried), (1, 0));
    assert!(svc.store().reserve_execution(&run).unwrap().is_none());
}
