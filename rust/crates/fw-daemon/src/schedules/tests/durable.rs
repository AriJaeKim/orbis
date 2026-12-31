use super::*;
use crate::modular_choices::{CALIBRATION_ID, ModularChoicesStore};

#[test]
fn durable_schedule_replay_returns_original_record_even_after_update() {
    let dir = crate::storage::tests::temp_root("durable-schedule");
    let path = dir.join(SCHEDULES_FILE_NAME);
    let submit = |name: &str| {
        ScheduleStore::open(&path).unwrap().submit(
            CreateScheduleBody {
                auto_retire: false,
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
                auto_retire: false,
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

#[test]
fn schedule_auto_retire_survives_restart_and_preserves_pending_and_ordinary_records() {
    let dir = crate::storage::tests::temp_root("one-shot");
    let file = dir.join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&file).unwrap();
    let create = |marked, status, limit| {
        let mut schedule = interval_req("[run-now] test", 60);
        schedule.status = Some(status);
        schedule.max_iterations = Some(limit);
        store.submit(CreateScheduleBody {
            client_request_id: None, auto_retire: marked, schedule,
        }, 0)
    };
    assert!(create(true, ScheduleStatus::Active, 1).is_err());
    assert!(create(true, ScheduleStatus::Paused, 2).is_err());
    let ordinary = create(false, ScheduleStatus::Paused, 1).unwrap().id;
    let abandoned = create(true, ScheduleStatus::Paused, 1).unwrap();
    assert!(abandoned.to_compact().auto_retire);
    let abandoned = abandoned.id;
    let id = create(true, ScheduleStatus::Paused, 1).unwrap().id;
    let service = ScheduleService::new(ScheduleStore::open(&file).unwrap(), Box::new(RecordOnlyDispatcher));
    service.request_run(&id, 1).unwrap();
    let grace = 300_000;
    service.tick(grace);
    assert!(service.store().get(&abandoned).unwrap().is_none());
    assert!(service.store().get(&id).unwrap().is_some());
    let finished = service.store().get(&id).unwrap().unwrap().run_history[0].finished_at_ms.unwrap();
    service.tick(finished + grace);
    let reopened = ScheduleStore::open(&file).unwrap();
    assert!(reopened.get(&id).unwrap().is_none());
    assert!(reopened.get(&ordinary).unwrap().is_some());
}

#[test]
fn schedule_retry_uses_http_receipt_fields_not_diagnostic_substrings() {
    let exit = |program, code| crate::web_host_routes::cli_exit_failure(
        program, Some(code), b"unknown option", b"",
    ).to_string();
    let wrapped = |reason| format!("schedule dispatch HTTP 502: prompt_backend_error {reason}");
    assert!(is_transient_cli_failure(&wrapped(exit("codex", 101))));
    assert!(!is_transient_cli_failure(&wrapped(exit("codex", 1010))));
    let auth = exit("gemini", 41);
    assert!(auth.contains("auth_error") && auth.contains("Sign in again"));
    assert!(!is_transient_cli_failure(&auth));
    assert!(!is_transient_cli_failure(&wrapped(auth)));
    assert!(!exit("codex", 41).contains("auth_error"));
    let quoted = crate::web_host_routes::cli_exit_failure(
        "codex", Some(1), b"", b"not logged in",
    ).to_string();
    assert!(!is_transient_cli_failure(&wrapped(quoted)));
}

/// A dispatcher that claims its occurrences and always fails with `submission`.
struct Failing(Submission);

impl ScheduleDispatcher for Failing {
    fn durable_claim(&self) -> bool {
        true
    }
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        self.dispatch_observed(run).result
    }
    fn dispatch_observed(&self, _: &DueScheduleRun) -> ObservedDispatch {
        ObservedDispatch {
            result: Err("quota_exhausted".into()),
            tool_calls_attempted: None,
            submission: self.0,
        }
    }
}

/// Run one occurrence that fails, and return its service and run.
fn failed_run(dir: &std::path::Path, submission: Submission) -> (ScheduleService, DueScheduleRun) {
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let id = store
        .create(interval_req("demo", 60), OUTCOME_TEST_START_MS)
        .unwrap()
        .id;
    let (_, run) = store.run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    let service = ScheduleService::new(store, Box::new(Failing(submission)));
    let report = service.dispatch_runs(
        vec![run.clone()],
        OUTCOME_TEST_START_MS,
        std::time::Instant::now(),
        ScheduleTickReport::default(),
    );
    assert_eq!((report.failed, report.store_error), (1, None));
    (service, run)
}

#[test]
fn a_refused_run_leaves_no_receipt_but_records_its_reason() {
    use crate::execution_journal::{prune_tests::inline_roots, schedule_root};
    for (submission, kept) in [
        (Submission::NotSubmitted, false),
        (Submission::Unknown, true),
    ] {
        let dir = crate::storage::tests::temp_root("disposition");
        let (service, run) = failed_run(&dir, submission);
        let roots = inline_roots(&dir);
        assert_eq!(
            roots.contains(&schedule_root(&run.occurrence_id)),
            kept,
            "{submission:?}"
        );
        let row = service.store().get(&run.schedule_id).unwrap().unwrap();
        let entry = row.run_history.last().unwrap();
        assert_eq!(entry.status, OccurrenceStatus::Failed);
        let summary = entry.summary.as_deref().unwrap_or_default();
        assert!(summary.contains("quota_exhausted"), "{summary}");
        assert!(
            service.store().reserve_execution(&run).unwrap().is_none(),
            "a settled occurrence must not run again: {submission:?}"
        );
    }
}

#[test]
fn a_pruned_receipt_never_lets_its_occurrence_run_again() {
    use crate::execution_journal::{
        prune_tests::{fill, inline_roots},
        schedule_root,
    };
    let dir = crate::storage::tests::temp_root("prune-replay");
    let (service, done) = failed_run(&dir, Submission::Unknown);
    // A second occurrence is reserved but has no recorded outcome yet.
    let id = service
        .store()
        .create(interval_req("pending", 60), OUTCOME_TEST_START_MS)
        .unwrap()
        .id;
    let (_, pending) = service.store().run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    service
        .store()
        .reserve_execution(&pending)
        .unwrap()
        .unwrap()
        .unknown()
        .unwrap();
    fill(&dir, |i| schedule_root(&format!("filled-{i}")));

    let id = service
        .store()
        .create(interval_req("next", 60), OUTCOME_TEST_START_MS)
        .unwrap()
        .id;
    let (_, next) = service.store().run_now(&id, OUTCOME_TEST_START_MS).unwrap();
    let ticket = service.store().reserve_execution(&next).unwrap().unwrap();
    let roots = inline_roots(&dir);
    assert!(
        !roots.contains(&schedule_root(&done.occurrence_id)),
        "the settled receipt is gone"
    );
    assert!(
        roots.contains(&schedule_root(&pending.occurrence_id)),
        "a run that can fire is kept"
    );
    for run in [&done, &pending] {
        assert!(
            service.store().reserve_execution(run).unwrap().is_none(),
            "{}",
            run.name
        );
    }
    ticket.release().unwrap();
}
