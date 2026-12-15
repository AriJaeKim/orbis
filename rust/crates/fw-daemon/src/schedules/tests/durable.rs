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
