use super::*;

mod pressure;

// ---- resource guards: dispatch cap, RAM ceiling, transient retry ----

const TRANSIENT_ERR: &str = "cli_failed (codex, exit 101, process_error)";
const CAP_TEST_BACKOFF_MS: i64 = 60_000;

type CallScript = Box<dyn Fn(usize, &DueScheduleRun) -> Result<String, String> + Send + Sync>;

/// Records every dispatch (schedule id, run number) and answers from a script
/// keyed by the zero-based call index.
struct GuardDispatcher {
    calls: Mutex<Vec<(String, u64)>>,
    script: CallScript,
}

impl GuardDispatcher {
    fn new(script: CallScript) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            script,
        })
    }

    fn ok() -> Arc<Self> {
        Self::new(Box::new(|_, _| Ok("launched".into())))
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    fn ids(&self) -> Vec<String> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.0.clone())
            .collect()
    }
}

impl ScheduleDispatcher for GuardDispatcher {
    fn dispatch(&self, run: &DueScheduleRun) -> Result<String, String> {
        let index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push((run.schedule_id.clone(), run.run_number));
            calls.len() - 1
        };
        (self.script)(index, run)
    }
}

fn guard_service(dispatcher: &Arc<GuardDispatcher>, cap: Option<usize>) -> ScheduleService {
    ScheduleService::new(ScheduleStore::in_memory(), Box::new(Arc::clone(dispatcher)))
        .with_resource_limits(ScheduleResourceLimits {
            max_dispatches_per_tick: cap,
            max_ram_percent: DEFAULT_MAX_RAM_PERCENT,
            transient_retry_backoff_ms: CAP_TEST_BACKOFF_MS,
        })
}

fn cron_req(name: &str, expression: &str) -> CreateScheduleRequest {
    CreateScheduleRequest {
        read_only: false, target_node: None,
        name: name.into(),
        ..sample_req(ScheduleCadence::Cron {
            expression: expression.into(),
        })
    }
}

/// The top-of-the-hour burst from the field report: four crons all due at 12:00.
fn create_top_of_hour_burst(service: &ScheduleService, created_ms: i64) -> Vec<String> {
    [
        ("noon-a", "0 12 * * *"),
        ("noon-b", "0 12 * * *"),
        ("six-hourly", "0 */6 * * *"),
        ("twelve-hourly", "0 */12 * * *"),
    ]
    .iter()
    .map(|(name, expr)| {
        service
            .store()
            .create(cron_req(name, expr), created_ms)
            .unwrap()
            .id
    })
    .collect()
}

fn sorted(mut ids: Vec<String>) -> Vec<String> {
    ids.sort();
    ids
}

fn ram_probe_of(value: &Arc<Mutex<Option<f64>>>) -> RamProbe {
    let value = Arc::clone(value);
    Arc::new(move || *value.lock().unwrap())
}

#[test]
fn is_transient_cli_failure_detection_narrow() {
    for transient in [
        "cli_failed (codex, exit 101, process_error)",
        "CLI_FAILED (claude, timed out)",
        "cli_failed: provider temporarily unavailable",
        "cli_failed (codex, exit 101)",
        r#"cli_failed {"provider":"codex","exit_code":101,"failure_category":"invalid_arguments","diagnostic":"unknown option"}"#,
    ] {
        assert!(is_transient_cli_failure(transient), "{transient}");
    }
    for permanent in [
        "provider unreachable",
        "cli_failed (codex, exit 2, bad_prompt)",
        r#"cli_failed {"provider":"codex","exit_code":1010,"failure_category":"invalid_arguments","diagnostic":"unknown option"}"#,
        "core_evidence_missing",
        "exit 101 without the marker",
        "",
    ] {
        assert!(!is_transient_cli_failure(permanent), "{permanent}");
    }
}

#[test]
fn resource_limits_default_to_unlimited_for_the_library_and_one_for_the_daemon() {
    assert_eq!(
        ScheduleResourceLimits::default().max_dispatches_per_tick,
        None
    );
    assert_eq!(
        ScheduleResourceLimits::daemon_default().max_dispatches_per_tick,
        Some(1)
    );
    assert_eq!(ScheduleResourceLimits::default().max_ram_percent, 85.0);
    assert_eq!(MAX_TRANSIENT_RETRIES, 1);
    assert_eq!(TRANSIENT_RETRY_BACKOFF_MS, 60_000);
}

#[test]
fn resource_limits_config_parses_defaults_and_clamps_safely() {
    use serde_json::json;
    let parse = |section: serde_json::Value| {
        ScheduleResourceLimits::from_config(&json!({ "daemon_schedules": section }))
    };
    let daemon = ScheduleResourceLimits::daemon_default();
    // Omitted (or the whole section missing) keeps the daemon default of 1 / 85%.
    assert_eq!(parse(json!({"enabled": true})), daemon);
    assert_eq!(ScheduleResourceLimits::from_config(&json!({})), daemon);
    // In-range values are honoured.
    let limits = parse(json!({"max_dispatches_per_tick": 3, "max_ram_percent": 70.5}));
    assert_eq!(limits.max_dispatches_per_tick, Some(3));
    assert_eq!(limits.max_ram_percent, 70.5);
    // Out-of-range values are clamped, never rejected and never unlimited.
    for (raw, expected) in [(0, 1), (-7, 1), (5, 4), (1000, 4)] {
        assert_eq!(
            parse(json!({"max_dispatches_per_tick": raw})).max_dispatches_per_tick,
            Some(expected),
            "{raw}"
        );
    }
    for (raw, expected) in [(0.0, 10.0), (-50.0, 10.0), (101.0, 100.0), (900.0, 100.0)] {
        assert_eq!(
            parse(json!({"max_ram_percent": raw})).max_ram_percent,
            expected,
            "{raw}"
        );
    }
    // Wrong types fall back to the defaults.
    assert_eq!(
        parse(json!({"max_dispatches_per_tick": "many", "max_ram_percent": null})),
        daemon
    );
}

#[test]
fn top_of_hour_burst_dispatches_one_per_tick_with_zero_drops_and_failures() {
    let dispatcher = GuardDispatcher::ok();
    let service = guard_service(&dispatcher, Some(1));
    let created_ms = rfc3339_ms("2027-01-04T11:30:00Z");
    let noon_ms = rfc3339_ms("2027-01-04T12:00:00Z");
    let ids = create_top_of_hour_burst(&service, created_ms);

    let tick_secs = 15_000;
    let mut deferred = Vec::new();
    for n in 0..4 {
        let report = service.tick(noon_ms + n * tick_secs);
        assert_eq!(report.succeeded, 1, "tick {n}: {report:?}");
        assert_eq!(report.failed, 0, "tick {n}: {report:?}");
        assert_eq!(report.deferred_ram, 0);
        assert_eq!(report.store_error, None);
        deferred.push(report.deferred_cap);
        assert_eq!(dispatcher.call_count(), (n + 1) as usize);
    }
    assert_eq!(
        deferred,
        vec![3, 2, 1, 0],
        "the rest stay due, never dropped"
    );
    // A fifth tick is idle: all four fired exactly once, each a distinct schedule.
    assert_eq!(
        service.tick(noon_ms + 4 * tick_secs),
        ScheduleTickReport::default()
    );
    assert_eq!(dispatcher.call_count(), 4);
    assert_eq!(sorted(dispatcher.ids()), sorted(ids.clone()));
    for id in &ids {
        let record = service.store().get(id).unwrap().unwrap();
        assert_eq!(record.run_count, 1);
        assert_eq!(record.last_outcome.as_deref(), Some("launched"));
        assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
        assert_eq!(record.status, ScheduleStatus::Active);
        assert!(
            record.next_run_at_ms.unwrap() > noon_ms,
            "advanced past the burst"
        );
    }
}

#[test]
fn capped_tick_fires_the_earliest_due_schedule_first() {
    let dispatcher = GuardDispatcher::ok();
    let service = guard_service(&dispatcher, Some(1));
    let slow = service
        .store()
        .create(interval_req("slow", 300), 0)
        .unwrap()
        .id;
    let fast = service
        .store()
        .create(interval_req("fast", 60), 0)
        .unwrap()
        .id;
    let medium = service
        .store()
        .create(interval_req("medium", 120), 0)
        .unwrap()
        .id;

    let first = service.tick(400_000);
    assert_eq!((first.succeeded, first.deferred_cap), (1, 2));
    service.tick(400_000);
    service.tick(400_000);
    assert_eq!(dispatcher.ids(), vec![fast, medium, slow]);
}

#[test]
fn failover_same_due_run_is_dispatched_once_across_transfer() {
    let (a, b) = crate::failover_leases::tests::pair();
    let dispatcher = GuardDispatcher::ok();
    let first = guard_service(&dispatcher, None);
    let second = guard_service(&dispatcher, None);
    assert!(first.failover.set(a.clone()).is_ok());
    assert!(second.failover.set(b.clone()).is_ok());
    let now = rfc3339_ms("2027-01-04T12:00:00Z");
    create_top_of_hour_burst(&first, now - 60_000);
    let ids = create_top_of_hour_burst(&second, now - 60_000);
    assert_eq!(second.request_run(&ids[0], now), Err(ScheduleError::Io("lease_fenced".into())));
    assert_eq!(second.tick(now).succeeded, 0);
    assert_eq!(second.store().count_due(now), 4);
    let runs = first.store().tick_due(now).unwrap();
    let dispatch = |svc: &ScheduleService| {
        svc.dispatch_runs(runs.clone(), now, std::time::Instant::now(), Default::default())
    };
    assert_eq!(dispatch(&first).succeeded, 4);
    crate::failover_leases::tests::transfer(&a, &b);
    assert_eq!(dispatch(&second).succeeded, 0);
    assert_eq!(dispatcher.call_count(), 4);
}

/// The new owner claims the same due rows from its own copy of the store. The
/// fence refuses them, and that refusal must not book a retry under a new stamp.
#[test]
fn failover_fenced_due_run_is_never_retried() {
    let now = rfc3339_ms("2027-01-04T12:00:00Z");
    let retry_delay_ms = crate::schedules::retry_ladder::RETRY_DELAYS_SECS[0] * 1_000;
    let hourly = interval_req("hourly", 3600);
    let mut once = interval_req("once", 3600);
    once.max_iterations = Some(1);
    for (request, status) in [(hourly, ScheduleStatus::Active), (once, ScheduleStatus::Completed)] {
        let (a, b) = crate::failover_leases::tests::pair();
        let dispatcher = GuardDispatcher::ok();
        let paths = [(); 2].map(|()| {
            let dir = temp_test_dir("schedule-failover");
            fs::create_dir_all(&dir).unwrap();
            dir.join(SCHEDULES_FILE_NAME)
        });
        let open = |path: &PathBuf, balancer: &Arc<_>| {
            let store = ScheduleStore::open(path).unwrap();
            let service = ScheduleService::new(store, Box::new(Arc::clone(&dispatcher)));
            assert!(service.failover.set(Arc::clone(balancer)).is_ok());
            service
        };
        let first = open(&paths[0], &a);
        let id = first.store().create(request, now - 3_600_000).unwrap().id;
        fs::copy(&paths[0], &paths[1]).unwrap();
        let second = open(&paths[1], &b);

        assert_eq!(first.tick(now).succeeded, 1);
        crate::failover_leases::tests::transfer(&a, &b);
        assert_eq!(second.tick(now).failed, 1);
        let record = second.store().get(&id).unwrap().unwrap();
        assert_eq!(record.last_outcome.as_deref(), Some("error: lease_fenced"));
        assert_eq!(record.retry, None);
        assert_eq!(record.status, status);
        if status == ScheduleStatus::Active {
            assert_eq!(record.next_run_at_ms, Some(now + 3_600_000), "normal cadence");
        }
        assert_eq!(
            second.tick(now + retry_delay_ms),
            ScheduleTickReport::default()
        );
        assert_eq!(dispatcher.call_count(), 1);
    }
}

#[test]
fn uncapped_service_still_dispatches_every_due_schedule_in_one_tick() {
    let dispatcher = GuardDispatcher::ok();
    let service = ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(Arc::clone(&dispatcher)),
    );
    let created_ms = rfc3339_ms("2027-01-04T11:30:00Z");
    create_top_of_hour_burst(&service, created_ms);
    let report = service.tick(rfc3339_ms("2027-01-04T12:00:00Z"));
    assert_eq!((report.succeeded, report.deferred_cap), (4, 0));
    assert_eq!(dispatcher.call_count(), 4);
}

#[test]
fn cap_is_clamped_to_at_least_one_and_manual_runs_take_priority() {
    let dispatcher = GuardDispatcher::ok();
    let service = guard_service(&dispatcher, Some(0));
    let manual = service
        .store()
        .create(interval_req("manual", 3600), 0)
        .unwrap()
        .id;
    let a = service.store().create(interval_req("a", 60), 0).unwrap().id;
    let b = service.store().create(interval_req("b", 60), 0).unwrap().id;
    service.request_run(&manual, 1_000).unwrap();

    // Cap 0 acts as 1: the manual run goes first and uses the whole budget.
    let report = service.tick(60_000);
    assert_eq!((report.succeeded, report.deferred_cap), (1, 2));
    assert_eq!(dispatcher.ids(), vec![manual.clone()]);
    assert_eq!(service.tick(60_000).succeeded, 1);
    assert_eq!(service.tick(60_000).succeeded, 1);
    assert_eq!(dispatcher.ids()[1..].to_vec().len(), 2);
    assert_eq!(sorted(dispatcher.ids()), sorted(vec![manual, a, b]));

    // With room for two, a manual run plus one cadence run share the tick.
    let dispatcher = GuardDispatcher::ok();
    let service = guard_service(&dispatcher, Some(2));
    let manual = service
        .store()
        .create(interval_req("manual", 3600), 0)
        .unwrap()
        .id;
    for name in ["a", "b"] {
        service.store().create(interval_req(name, 60), 0).unwrap();
    }
    service.request_run(&manual, 1_000).unwrap();
    let report = service.tick(60_000);
    assert_eq!((report.succeeded, report.deferred_cap), (2, 1));
    assert_eq!(dispatcher.ids()[0], manual, "manual runs go first");
}

#[test]
fn host_ram_above_ceiling_defers_cadence_runs_and_dispatches_them_once_it_drops() {
    let dispatcher = GuardDispatcher::ok();
    let ram = Arc::new(Mutex::new(Some(91.0)));
    let service = guard_service(&dispatcher, Some(1)).with_ram_probe(ram_probe_of(&ram));
    let noon_ms = rfc3339_ms("2027-01-04T12:00:00Z");
    let ids = create_top_of_hour_burst(&service, rfc3339_ms("2027-01-04T11:30:00Z"));
    assert_eq!(service.last_deferred_reason(), None);

    for n in 0..3 {
        let report = service.tick(noon_ms + n * 15_000);
        assert_eq!(report.deferred_ram, 4, "{report:?}");
        assert_eq!(
            (report.succeeded, report.failed, report.deferred_cap),
            (0, 0, 0)
        );
        assert_eq!(report.store_error, None);
    }
    assert_eq!(dispatcher.call_count(), 0);
    assert_eq!(
        service.last_deferred_reason().as_deref(),
        Some("ram_ceiling")
    );
    // Nothing was marked failed or advanced: every schedule is still due.
    assert_eq!(service.store().count_due(noon_ms + 45_000), 4);
    for id in &ids {
        let record = service.store().get(id).unwrap().unwrap();
        assert_eq!((record.run_count, record.last_outcome.clone()), (0, None));
        assert_eq!(record.next_run_at_ms, Some(noon_ms));
        assert!(record.run_history.is_empty());
    }

    // Exactly at the ceiling is allowed (the guard is strictly above), so RAM
    // dropping to 85% resumes dispatch, still one per tick.
    *ram.lock().unwrap() = Some(DEFAULT_MAX_RAM_PERCENT);
    let report = service.tick(noon_ms + 60_000);
    assert_eq!(
        (
            report.succeeded,
            report.failed,
            report.deferred_ram,
            report.deferred_cap
        ),
        (1, 0, 0, 3)
    );
    for n in 1..4 {
        assert_eq!(service.tick(noon_ms + 60_000 + n * 15_000).succeeded, 1);
    }
    assert_eq!(sorted(dispatcher.ids()), sorted(ids));
    assert_eq!(service.store().count_due(noon_ms + 200_000), 0);
}

#[test]
fn unreadable_ram_never_blocks_and_manual_runs_bypass_the_ceiling() {
    let dispatcher = GuardDispatcher::ok();
    let ram = Arc::new(Mutex::new(None));
    let service = guard_service(&dispatcher, None).with_ram_probe(ram_probe_of(&ram));
    let due = service
        .store()
        .create(interval_req("due", 60), 0)
        .unwrap()
        .id;
    let manual = service
        .store()
        .create(interval_req("manual", 3600), 0)
        .unwrap()
        .id;

    let report = service.tick(60_000);
    assert_eq!((report.succeeded, report.deferred_ram), (1, 0));
    assert_eq!(service.last_deferred_reason(), None);

    // RAM is now critical: the due schedule's next occurrence is held, the manual
    // run still goes through.
    *ram.lock().unwrap() = Some(99.9);
    service.request_run(&manual, 100_000).unwrap();
    let report = service.tick(120_000);
    assert_eq!(
        (report.succeeded, report.failed, report.deferred_ram),
        (1, 0, 1)
    );
    assert_eq!(dispatcher.ids(), vec![due.clone(), manual]);
    assert_eq!(service.store().count_due(120_000), 1);
}

#[test]
fn a_clock_failure_during_the_second_refusal_survives_recovery_before_the_next_tick() {
    let clock = Arc::new(fw_core::boot_clock::FakeBootClock::new(1_000, 0));
    let during_dispatch = clock.clone();
    let dispatcher = GuardDispatcher::new(Box::new(move |index, _| {
        if index == 1 {
            during_dispatch.reboot();
        }
        Err(CONSOLE_BUSY.into())
    }));
    let service = guard_service(&dispatcher, None);
    service.lock_retries().test_clock = Some(clock.clone());
    let mut request = interval_req("busy", 3600);
    request.execution_mode = ExecutionMode::Console;
    let row = service.store().create(request, 1).unwrap();
    service.request_run(&row.id, 2).unwrap();
    assert_eq!(service.tick(3).deferred_busy, 1);
    assert_eq!(service.tick(4).deferred_busy, 1);
    clock.advance(1_001);
    assert_eq!(service.tick(5).failed, 1);
    assert_eq!(dispatcher.call_count(), 2);
    assert_eq!(service.pending_runs(), 0);
    let row = service.store().get(&row.id).unwrap().unwrap();
    assert_eq!(row.last_outcome.as_deref(), Some("error: timed out waiting for console admission"));
}

#[test]
fn slow_admission_delays_only_the_stale_telemetry_retry() {
    for reason in [CONSOLE_BUSY, STALE_TELEMETRY] {
        let clock = Arc::new(fw_core::boot_clock::FakeBootClock::new(1_000, 0));
        let during_dispatch = clock.clone();
        let dispatcher = GuardDispatcher::new(Box::new(move |index, _| {
            if index == 0 {
                during_dispatch.advance(10);
                Err(reason.into())
            } else {
                Ok("launched".into())
            }
        }));
        let service = guard_service(&dispatcher, None);
        service.lock_retries().test_clock = Some(clock.clone());
        let mut req = interval_req("slow-admission", 3600);
        req.execution_mode = ExecutionMode::Console;
        req.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
        service.store().create(req, 0).unwrap();
        let fire_ms = 3_600_000;
        assert_eq!(service.tick(fire_ms).deferred_busy, 1);
        if reason == CONSOLE_BUSY {
            assert_eq!(service.tick(fire_ms - 1).succeeded, 1);
        } else {
            clock.advance(STALE_TELEMETRY_RETRY_DELAY_MS - 1);
            assert_eq!(service.tick(fire_ms + 60_000).succeeded, 0);
            clock.advance(1);
            assert_eq!(service.tick(fire_ms).succeeded, 1);
        }
        assert_eq!(dispatcher.call_count(), 2);
    }
}

#[test]
fn transient_cli_failure_retries_once_after_backoff_and_then_succeeds() {
    let dispatcher = GuardDispatcher::new(Box::new(|index, _| {
        if index == 0 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            Err(TRANSIENT_ERR.into())
        } else {
            Ok("launched".into())
        }
    }));
    let service = guard_service(&dispatcher, None);
    let id = service
        .store()
        .create(interval_req("flaky", 3600), 0)
        .unwrap()
        .id;
    let fire_ms = 3_600_000;

    let first = service.tick(fire_ms);
    assert_eq!(
        (first.succeeded, first.failed, first.retried),
        (0, 0, 1),
        "{first:?}"
    );
    // The occurrence is still pending, not failed.
    let record = service.store().get(&id).unwrap().unwrap();
    assert_eq!(record.last_outcome, None);
    assert_eq!(record.run_history[0].status, OccurrenceStatus::Pending);

    // Backoff has not elapsed: nothing is re-dispatched.
    assert_eq!(
        service.tick(fire_ms + CAP_TEST_BACKOFF_MS - 1),
        ScheduleTickReport::default()
    );
    assert_eq!(dispatcher.call_count(), 1);

    let ready_ms = service.lock_retries().waiting[0].ready_at_ms;
    assert!(ready_ms >= fire_ms + CAP_TEST_BACKOFF_MS + 10);
    let retry = service.tick(ready_ms);
    assert_eq!(
        (retry.succeeded, retry.failed, retry.retried),
        (1, 0, 0),
        "{retry:?}"
    );
    let record = service.store().get(&id).unwrap().unwrap();
    assert_eq!(record.last_outcome.as_deref(), Some("launched"));
    assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
    assert_eq!(
        record.run_count, 1,
        "the retry is the same occurrence, not a new run"
    );
    // Both attempts ran the same occurrence.
    let calls = dispatcher.calls.lock().unwrap().clone();
    assert_eq!(calls, vec![(id.clone(), 1), (id, 1)]);
    assert_eq!(service.pending_runs(), 0);
    assert!(service.lock_retries().attempted.is_empty());
    assert!(service.lock_retries().waiting.is_empty());
}

#[test]
fn persistent_transient_failure_stops_after_one_retry() {
    let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err(TRANSIENT_ERR.into())));
    let service = guard_service(&dispatcher, None);
    let id = service
        .store()
        .create(interval_req("down", 3600), 0)
        .unwrap()
        .id;
    let fire_ms = 3_600_000;

    assert_eq!(service.tick(fire_ms).retried, 1);
    let ready_ms = service.lock_retries().waiting[0].ready_at_ms;
    let retry = service.tick(ready_ms);
    assert_eq!(
        (retry.succeeded, retry.failed, retry.retried),
        (0, 1, 0),
        "{retry:?}"
    );
    let record = service.store().get(&id).unwrap().unwrap();
    assert_eq!(
        record.last_outcome.as_deref(),
        Some("error: cli_failed (codex, exit 101, process_error)")
    );
    assert_eq!(record.run_history[0].status, OccurrenceStatus::Failed);

    // No infinite loop: later ticks (still before the next cadence slot) idle.
    for n in 2..6 {
        assert_eq!(
            service.tick(fire_ms + n * CAP_TEST_BACKOFF_MS),
            ScheduleTickReport::default()
        );
    }
    assert_eq!(dispatcher.call_count(), 2);
    assert!(service.lock_retries().attempted.is_empty());
}

#[test]
fn non_transient_failures_are_recorded_immediately_without_retry() {
    let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err("provider unreachable".into())));
    let service = guard_service(&dispatcher, None);
    let id = service
        .store()
        .create(interval_req("broken", 3600), 0)
        .unwrap()
        .id;
    let report = service.tick(3_600_000);
    assert_eq!((report.failed, report.retried), (1, 0));
    assert_eq!(
        outcome_of(&service, &id).as_deref(),
        Some("error: provider unreachable")
    );
    assert_eq!(service.tick(3_600_000 + 10 * CAP_TEST_BACKOFF_MS).failed, 0);
    assert_eq!(dispatcher.call_count(), 1);
}

#[test]
fn transient_retry_waits_for_ram_and_the_dispatch_budget() {
    let dispatcher = GuardDispatcher::new(Box::new(|index, _| {
        if index < 2 {
            Err(TRANSIENT_ERR.into())
        } else {
            Ok("launched".into())
        }
    }));
    let ram = Arc::new(Mutex::new(Some(10.0)));
    let service = guard_service(&dispatcher, Some(1)).with_ram_probe(ram_probe_of(&ram));
    service.store().create(interval_req("a", 3600), 0).unwrap();
    service.store().create(interval_req("b", 3600), 0).unwrap();
    let fire_ms = 3_600_000;

    // One schedule per tick (cap 1); each hits the transient failure.
    assert_eq!(service.tick(fire_ms).retried, 1);
    assert_eq!(service.tick(fire_ms).retried, 1);
    assert_eq!(service.lock_retries().waiting.len(), 2);

    // Backoff elapsed but RAM is high: both retries stay queued, nothing fails.
    *ram.lock().unwrap() = Some(95.0);
    let ready_ms = service.lock_retries().waiting.iter().map(|e| e.ready_at_ms).max().unwrap();
    let blocked = service.tick(ready_ms);
    assert_eq!(
        (blocked.deferred_ram, blocked.failed, blocked.succeeded),
        (2, 0, 0)
    );
    assert_eq!(service.lock_retries().waiting.len(), 2);

    // RAM recovers: retries drain one per tick under the cap.
    *ram.lock().unwrap() = Some(40.0);
    let one = service.tick(ready_ms + 1);
    assert_eq!((one.succeeded, one.failed), (1, 0));
    assert_eq!(service.lock_retries().waiting.len(), 1);
    assert_eq!(service.tick(ready_ms + 2).succeeded, 1);
    assert_eq!(dispatcher.call_count(), 4);
    assert!(service.lock_retries().waiting.is_empty());
}

#[test]
fn retry_of_a_deleted_schedule_is_dropped() {
    let dispatcher = GuardDispatcher::new(Box::new(|_, _| Err(TRANSIENT_ERR.into())));
    let service = guard_service(&dispatcher, None);
    let id = service
        .store()
        .create(interval_req("gone", 3600), 0)
        .unwrap()
        .id;
    assert_eq!(service.tick(3_600_000).retried, 1);
    let ready_ms = service.lock_retries().waiting[0].ready_at_ms;
    service.store().delete(&id).unwrap();
    assert_eq!(
        service.tick(ready_ms),
        ScheduleTickReport::default()
    );
    assert_eq!(dispatcher.call_count(), 1);
    assert!(service.lock_retries().attempted.is_empty());
}

#[test]
fn schedule_access_open_with_limits_applies_cap_and_ram_guard() {
    let dir = temp_test_dir("fw-sched-guard-access");
    fs::create_dir_all(&dir).unwrap();
    let dispatcher = GuardDispatcher::ok();
    let ram = Arc::new(Mutex::new(Some(92.0)));
    let access = ScheduleAccess::open_with_limits(
        &dir,
        Box::new(Arc::clone(&dispatcher)),
        ScheduleResourceLimits::daemon_default(),
        Some(ram_probe_of(&ram)),
    );
    let service = access.service().expect("store opens").clone();
    for name in ["a", "b", "c"] {
        service.store().create(interval_req(name, 60), 0).unwrap();
    }
    let held = service.tick(60_000);
    assert_eq!((held.deferred_ram, held.succeeded, held.failed), (3, 0, 0));
    *ram.lock().unwrap() = Some(50.0);
    let report = service.tick(60_000);
    assert_eq!((report.succeeded, report.deferred_cap), (1, 2));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn scheduler_worker_drains_a_burst_under_the_cap_without_drops_or_failures() {
    let dispatcher = GuardDispatcher::ok();
    let service = Arc::new(guard_service(&dispatcher, Some(1)));
    let ids: Vec<String> = ["a", "b", "c"]
        .iter()
        .map(|name| {
            service
                .store()
                .create(interval_req(name, 60), 0)
                .unwrap()
                .id
        })
        .collect();
    let mut worker = SchedulerWorker::spawn(Arc::clone(&service), Duration::from_millis(40))
        .expect("spawn scheduler");
    assert!(
        wait_until(|| dispatcher.call_count() >= 3),
        "all three due schedules eventually dispatch"
    );
    worker.shutdown();
    assert_eq!(sorted(dispatcher.ids()), sorted(ids.clone()));
    for id in &ids {
        let record = service.store().get(id).unwrap().unwrap();
        assert_eq!(record.run_count, 1);
        assert_eq!(record.run_history[0].status, OccurrenceStatus::Succeeded);
    }
    let report = service.last_tick_report().unwrap();
    assert_eq!((report.failed, report.deferred_ram), (0, 0));
}
