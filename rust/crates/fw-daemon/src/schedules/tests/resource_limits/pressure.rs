use super::*;
use crate::resource_telemetry::ResourceTelemetry;

#[test]
fn w24_cadence_minimum_ram_gate_and_two_distinct_cool_pairs_restore_saved_cap() {
    for (local, schedule) in [(70., 85.), (85., 70.)] {
        let service = guard_service(&GuardDispatcher::ok(), Some(4)).with_resource_limits(
            ScheduleResourceLimits {
                max_dispatches_per_tick: Some(4),
                max_ram_percent: schedule,
                ..Default::default()
            },
        );
        let t = ResourceTelemetry::with_host_sample_for_test(65., 10.);
        t.pressure.configure((local, 85.));
        service.bind_pressure(&t.pressure);
        let noon = rfc3339_ms("2027-01-04T12:00:00Z");
        create_top_of_hour_burst(&service, noon - 60_000);
        assert_eq!(service.tick(noon).succeeded, 1);
        let at = std::time::Instant::now();
        for _ in 0..2 {
            t.sample_at_for_test(Some(62.), Some(77.), at);
        }
        assert_eq!(service.tick(noon).succeeded, 1);
        t.set_host_sample_for_test(63., 10.); // exactly seven points is insufficient
        t.set_host_sample_for_test(62., 10.);
        t.set_host_sample_for_test(62., None);
        t.set_host_sample_for_test(62., 10.);
        assert_eq!(service.tick(noon).succeeded, 1);
        t.set_host_sample_for_test(62., 10.);
        create_top_of_hour_burst(&service, noon - 60_000);
        assert_eq!(service.tick(noon).succeeded, 4);
    }
}

#[test]
fn w24_cadence_cpu_pressure_respects_manual_priority_and_strict_ram_deferral() {
    let dispatcher = GuardDispatcher::ok();
    let ram = Arc::new(Mutex::new(Some(85.1)));
    let service = guard_service(&dispatcher, Some(3)).with_ram_probe(ram_probe_of(&ram));
    let t = ResourceTelemetry::with_host_sample_for_test(20., 75.);
    t.pressure.configure((85., 80.));
    service.bind_pressure(&t.pressure);
    let manual = service
        .store()
        .create(interval_req("manual", 3600), 0)
        .unwrap()
        .id;
    for name in ["a", "b"] {
        service.store().create(interval_req(name, 60), 0).unwrap();
    }
    service.request_run(&manual, 1_000).unwrap();
    assert_eq!(service.tick(60_000).deferred_ram, 2);
    assert_eq!(dispatcher.ids(), vec![manual]);
    *ram.lock().unwrap() = Some(85.);
    assert_eq!(service.tick(60_000).succeeded, 1);
    assert_eq!(service.store().count_due(60_000), 1);
}

#[test]
fn w24_cadence_retry_queue_spends_same_budget_as_due_schedules() {
    let dispatcher = GuardDispatcher::new(Box::new(|index, _| {
        if index < 2 {
            Err(TRANSIENT_ERR.into())
        } else {
            Ok("launched".into())
        }
    }));
    let service = guard_service(&dispatcher, Some(2));
    let t = ResourceTelemetry::with_host_sample_for_test(20., 20.);
    service.bind_pressure(&t.pressure);
    for name in ["a", "b"] {
        service.store().create(interval_req(name, 3600), 0).unwrap();
    }
    assert_eq!(service.tick(3_600_000).retried, 2);
    t.set_host_sample_for_test(80., 20.);
    let ready = service
        .lock_retries()
        .waiting
        .iter()
        .map(|e| e.ready_at_ms)
        .max()
        .unwrap();
    service
        .store()
        .create(interval_req("due", 60), ready - 60_000)
        .unwrap();
    assert_eq!(service.tick(ready).succeeded, 1);
    assert_eq!(service.lock_retries().waiting.len(), 1);
    assert_eq!(service.store().count_due(ready), 1);
}

#[test]
fn w24_cadence_console_refill_keeps_tick_snapshot_even_if_pressure_recovers() {
    let t = Arc::new(ResourceTelemetry::with_host_sample_for_test(80., 10.));
    let source = t.clone();
    let dispatcher = GuardDispatcher::new(Box::new(move |index, _| {
        if index == 0 {
            source.set_host_sample_for_test(10., 10.);
            source.set_host_sample_for_test(10., 10.);
            Err(CONSOLE_BUSY.into())
        } else {
            Ok("launched".into())
        }
    }));
    let service = guard_service(&dispatcher, Some(4));
    service.bind_pressure(&t.pressure);
    let mut req = interval_req("console", 60);
    req.execution_mode = ExecutionMode::Console;
    service.store().create(req, 0).unwrap();
    for name in ["a", "b", "c"] {
        service
            .store()
            .create(interval_req(name, 60), 1000)
            .unwrap();
    }
    let report = service.tick(61_000);
    assert_eq!((report.deferred_busy, report.succeeded), (1, 1));
    assert_eq!(service.store().count_due(61_000), 2);
}
