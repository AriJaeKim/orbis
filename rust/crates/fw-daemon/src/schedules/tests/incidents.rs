use super::observed::{NOW_MS, SIX_HOURS_MS, SIX_HOURS_SECS, service};
use super::*;
use crate::schedules::incidents::{MAX_RESOLVED_LISTED, MAX_RESOLVED_PER_SCHEDULE};
use fw_contract::schedule_incidents::{
    ScheduleIncidentKind, ScheduleIncidentResolution, ScheduleIncidentStatus, ScheduleIncidentUpdate, ScheduleIncident,
};
use fw_core::policy_eval::compute::ComputeContext;
use OccurrenceStatus::{Failed, Skipped, Succeeded};

const DB: &str = "schedule-state.sqlite3";

fn create(store: &ScheduleStore, name: &str) -> String {
    store.create(interval_req(name, SIX_HOURS_SECS), NOW_MS).unwrap().id
}

/// Fire run `n`, six hours after the one before, and record its result.
fn finish(store: &ScheduleStore, id: &str, n: i64, manual: bool, status: OccurrenceStatus, text: &str) {
    let at = NOW_MS + n * SIX_HOURS_MS;
    let occurrence_id = if manual {
        store.run_now(id, at).unwrap().1.occurrence_id
    } else {
        let due = store.tick_due(at).unwrap();
        due.into_iter().find(|run| run.schedule_id == id).unwrap().occurrence_id
    };
    let receipt = DispatchedOccurrenceOutcome {
        tool_calls_attempted: None,
        no_change: status == Skipped,
        schedule_id: id.into(),
        occurrence_id,
        status,
        finished_at_ms: at + 1,
        outcome: text.into(),
    };
    // A repeated receipt counts once.
    store.record_tick_outcomes(&[receipt.clone(), receipt]).unwrap();
}

fn only(store: &ScheduleStore) -> ScheduleIncident {
    let rows = store.incidents().unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.into_iter().next().unwrap()
}

#[test]
fn failures_share_one_incident_until_a_run_succeeds() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "sweep");
    assert!(store.incidents().unwrap().is_empty());
    finish(&store, &id, 1, false, Failed, "error: provider_error: key sk-secret");
    finish(&store, &id, 2, false, Failed, "error: timed out waiting for schedule/console admission");
    let open = only(&store);
    assert_eq!((open.kind, open.status), (ScheduleIncidentKind::Timeout, ScheduleIncidentStatus::Open));
    assert_eq!((open.failure_count, open.run_number), (2, 2));
    assert_eq!((open.schedule_name.as_str(), open.reason), ("sweep", None));
    assert_eq!(open.opened_at_ms, NOW_MS + SIX_HOURS_MS + 1);
    assert_eq!(open.last_failure_at_ms, NOW_MS + 2 * SIX_HOURS_MS + 1);

    finish(&store, &id, 3, false, Succeeded, "ok");
    let closed = only(&store);
    assert_eq!(closed.status, ScheduleIncidentStatus::Resolved);
    assert_eq!(closed.resolution, Some(ScheduleIncidentResolution::Recovered));
    assert_eq!(closed.resolved_at_ms, Some(NOW_MS + 3 * SIX_HOURS_MS + 1));

    finish(&store, &id, 4, false, Failed, "boom");
    let rows = store.incidents().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].status, rows[0].failure_count), (ScheduleIncidentStatus::Open, 1));
}

#[test]
fn an_older_run_that_fails_late_only_adds_to_the_count() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "sweep");
    let runs = [1, 2, 3].map(|n| store.run_now(&id, NOW_MS + n).unwrap().1.occurrence_id);
    let record = |run: usize, at: i64, status: OccurrenceStatus, text: &str| {
        let receipt = DispatchedOccurrenceOutcome {
            tool_calls_attempted: None,
            no_change: false,
            schedule_id: id.clone(),
            occurrence_id: runs[run].clone(),
            status,
            finished_at_ms: at,
            outcome: text.into(),
        };
        store.record_tick_outcomes(&[receipt]).unwrap();
        only(&store)
    };
    let newest = record(2, NOW_MS + 100, Failed, "error: provider_error: x");
    assert_eq!((newest.run_number, newest.failure_count), (3, 1));

    let late = record(0, NOW_MS + 50, Failed, "error: timed out");
    assert_eq!(late, ScheduleIncident { failure_count: 2, ..newest.clone() });
    // Had the run number gone back to 1, this older success would count as a recovery.
    assert_eq!(record(1, NOW_MS + 200, Succeeded, "ok"), late);
}

#[test]
fn only_a_reason_code_is_stored() {
    let dir = temp_test_dir("incident-secrets");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let id = create(&store, "sweep");
    finish(&store, &id, 1, false, Failed, "error: provider_error: hunter2 for Drain CORE");
    assert_eq!(only(&store).reason.as_deref(), Some("provider_error"));
    finish(&store, &id, 2, false, Failed, "password hunter2 refused");
    assert_eq!(only(&store).reason, None);
    for file in fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().path()) {
        if file.file_name().unwrap().to_string_lossy().starts_with(DB) {
            let bytes = fs::read(&file).unwrap();
            for text in ["hunter2", "Drain CORE"] {
                assert!(!bytes.windows(text.len()).any(|w| w == text.as_bytes()), "{text} in {file:?}");
            }
        }
    }
}

#[test]
fn monitor_failures_need_two_in_a_row_and_a_healthy_check() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "watch");
    finish(&store, &id, 1, false, Failed, "error: monitor_failed: exit code 1");
    assert!(store.incidents().unwrap().is_empty());
    finish(&store, &id, 2, false, Failed, "error: monitor_failed: timed out");
    let open = only(&store);
    assert_eq!((open.kind, open.failure_count), (ScheduleIncidentKind::MonitorFailure, 1));
    assert_eq!(open.reason.as_deref(), Some("monitor_failed"));
    // A manual run skips the monitor, so its success proves nothing about it.
    finish(&store, &id, 3, true, Succeeded, "ok");
    assert_eq!(only(&store).status, ScheduleIncidentStatus::Open);
    finish(&store, &id, 4, false, Skipped, "no_change");
    assert_eq!(only(&store).resolution, Some(ScheduleIncidentResolution::Recovered));
}

#[test]
fn a_monitor_check_does_not_resolve_a_failed_run() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "watch");
    finish(&store, &id, 1, false, Failed, "error: provider_error: x");
    finish(&store, &id, 2, false, Failed, "error: monitor_failed: exit code 1");
    finish(&store, &id, 3, false, Skipped, "no_change");
    let open = only(&store);
    assert_eq!((open.kind, open.status), (ScheduleIncidentKind::Failure, ScheduleIncidentStatus::Open));
    assert_eq!((open.reason.as_deref(), open.failure_count), (Some("provider_error"), 2));
}

#[test]
fn a_cancelled_run_opens_nothing_and_a_stall_is_named() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "sweep");
    finish(&store, &id, 1, false, Failed, "error: delegate_cancelled");
    assert!(store.incidents().unwrap().is_empty());

    let mut request = interval_req("compute", SIX_HOURS_SECS);
    request.provider = Some("auto".into());
    request.compute = Some(ComputeContext::default());
    let id = store.create(request, NOW_MS).unwrap().id;
    let mut kinds = Vec::new();
    for n in 1..=8 {
        finish(&store, &id, n, true, Failed, "error: Build failed");
        kinds.push(only(&store).kind);
        if kinds.last() == Some(&ScheduleIncidentKind::Stalled) {
            break;
        }
    }
    assert_eq!(kinds[0], ScheduleIncidentKind::Failure);
    assert_eq!(kinds.last(), Some(&ScheduleIncidentKind::Stalled));
}

#[test]
fn acknowledging_lasts_and_resolving_is_final() {
    let store = ScheduleStore::in_memory();
    let id = create(&store, "sweep");
    assert!(matches!(store.update_incident(1, ScheduleIncidentUpdate::Resolved, 5), Err(ScheduleError::NotFound(_))));
    finish(&store, &id, 1, false, Failed, "boom");
    let incident = only(&store).id;
    let acked = store.update_incident(incident, ScheduleIncidentUpdate::Acknowledged, 5).unwrap();
    assert_eq!((acked.status, acked.acknowledged_at_ms), (ScheduleIncidentStatus::Acknowledged, Some(5)));
    assert_eq!(store.update_incident(incident, ScheduleIncidentUpdate::Acknowledged, 6).unwrap(), acked);
    finish(&store, &id, 2, false, Failed, "boom");
    assert_eq!(only(&store).status, ScheduleIncidentStatus::Acknowledged);

    let resolved = store.update_incident(incident, ScheduleIncidentUpdate::Resolved, 7).unwrap();
    assert_eq!((resolved.resolution, resolved.resolved_at_ms), (Some(ScheduleIncidentResolution::Manual), Some(7)));
    for update in [ScheduleIncidentUpdate::Acknowledged, ScheduleIncidentUpdate::Resolved] {
        assert_eq!(store.update_incident(incident, update, 8).unwrap(), resolved);
    }
    finish(&store, &id, 3, false, Failed, "boom");
    assert_eq!(store.incidents().unwrap().len(), 2);
}

#[test]
fn resolved_incidents_are_bounded() {
    let store = ScheduleStore::in_memory();
    let ids: Vec<String> = ["a", "b", "c"].iter().map(|name| create(&store, name)).collect();
    for n in 0..MAX_RESOLVED_PER_SCHEDULE + 2 {
        for id in &ids {
            finish(&store, id, 2 * n + 1, true, Failed, "boom");
            finish(&store, id, 2 * n + 2, true, Succeeded, "ok");
        }
    }
    let count: i64 = store
        .with_state_db(crate::schedules::state_db::Access::Read, |conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM schedule_incidents", [], |row| row.get(0)).unwrap())
        })
        .unwrap()
        .unwrap();
    assert_eq!(count, 3 * MAX_RESOLVED_PER_SCHEDULE);
    assert_eq!(store.incidents().unwrap().len() as i64, MAX_RESOLVED_LISTED);
}

#[test]
fn incidents_survive_a_restart_and_go_with_their_schedule() {
    let path = temp_test_dir("incident-restart").join(SCHEDULES_FILE_NAME);
    let store = ScheduleStore::open(&path).unwrap();
    let (kept, gone) = (create(&store, "kept"), create(&store, "gone"));
    finish(&store, &kept, 1, true, Failed, "boom");
    finish(&store, &gone, 1, true, Failed, "boom");
    let before = store.incidents().unwrap();
    assert_eq!(before.len(), 2);
    drop(store);
    let store = ScheduleStore::open(&path).unwrap();
    assert_eq!(store.incidents().unwrap(), before);
    store.delete(&gone).unwrap();
    assert_eq!(only(&store).schedule_id, kept);
}

#[test]
fn a_run_is_recorded_when_its_incident_cannot_be() {
    let dir = temp_test_dir("incident-unwritable");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let id = create(&store, "sweep");
    fs::write(dir.join(DB), b"not a database".repeat(100)).unwrap();
    let (service, dispatcher) = service(store);
    dispatcher.then(Err("boom"), None);
    assert_eq!(service.tick(NOW_MS + SIX_HOURS_MS).failed, 1);
    let row = super::observed::record(&service, &id);
    assert_eq!(row.run_history[0].status, Failed);
    assert!(service.store().incidents().is_err());
}

#[test]
fn a_successful_schedule_creates_no_database() {
    let dir = temp_test_dir("incident-none");
    let store = ScheduleStore::open(dir.join(SCHEDULES_FILE_NAME)).unwrap();
    let id = create(&store, "sweep");
    finish(&store, &id, 1, false, Succeeded, "ok");
    assert!(!dir.join(DB).exists());
}

#[test]
fn pending_probe_keeps_idle_hint_until_the_outcome_arrives() {
    let (svc, dispatcher) = service(ScheduleStore::in_memory());
    let store = svc.store();
    let id = store.create(interval_req("probe", 60), NOW_MS).unwrap().id;
    let mut due = NOW_MS + 60_000;
    for _ in 0..3 {
        dispatcher.then(Err("provider_error"), Some(1));
        assert_eq!(svc.tick(due).failed, 1);
        due = store.get(&id).unwrap().unwrap().next_run_at_ms.unwrap();
    }
    let probe = store.tick_due(due).unwrap().pop().unwrap();
    let overdue = due + 60_000;
    assert!(store.tick_due(overdue).unwrap().is_empty());
    let scans = store.scan_count.load(Ordering::SeqCst);
    for tick in 1..=4 {
        assert!(store.tick_due(overdue + tick * 15_000).unwrap().is_empty());
    }
    assert_eq!(store.scan_count.load(Ordering::SeqCst), scans);
    let receipt = OccurrenceOutcome { status: Succeeded, finished_at_ms: overdue + 60_001, summary: None };
    store.record_occurrence_outcome(&id, &probe.occurrence_id, receipt).unwrap();
    assert_eq!(store.tick_due(overdue + 60_002).unwrap().len(), 1);
}

#[test]
fn incident_backoff_survives_restart_and_allows_one_overdue_probe() {
    let path = temp_test_dir("incident-breaker").join(SCHEDULES_FILE_NAME);
    let (svc, dispatcher) = service(ScheduleStore::open(&path).unwrap());
    let id = svc.store().create(interval_req("probe", 60), NOW_MS).unwrap().id;
    let mut due = NOW_MS + 60_000;
    for delay in [60_000, 120_000, 240_000] {
        dispatcher.then(Err("provider_error"), Some(1));
        assert_eq!(svc.tick(due).failed, 1);
        let row = svc.store().get(&id).unwrap().unwrap();
        let next = row.next_run_at_ms.unwrap();
        assert!((delay..=delay + delay / 10).contains(&(next - due)));
        assert!(svc.store().tick_due(next - 1).unwrap().is_empty());
        due = next;
    }
    drop(svc);
    let store = ScheduleStore::open(path).unwrap();
    assert_eq!(store.preview_saved(&id, 1, due).unwrap().occurrences[0].utc_ms, due);
    let now = due + 600_000;
    let runs = store.tick_due(now).unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].scheduled_for_ms, due);
    assert!(store.tick_due(now + 60_000).unwrap().is_empty());
    assert_eq!(store.count_due(now + 60_000), 0);
    assert!(store.preview_saved(&id, 1, now + 60_000).unwrap().occurrences.is_empty());
    let receipt = OccurrenceOutcome { status: Succeeded, finished_at_ms: now + 60_001, summary: None };
    let finish = || store.record_occurrence_outcome(&id, &runs[0].occurrence_id, receipt.clone()).unwrap();
    assert!(matches!(finish(), OccurrenceOutcomeDisposition::Recorded { .. }));
    assert_eq!(finish(), OccurrenceOutcomeDisposition::Duplicate);
    let next = store.tick_due(now + 60_002).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].run_number, 5);
    assert_eq!(only(&store).status, ScheduleIncidentStatus::Resolved);
}

#[test]
fn incident_backoff_aligns_cron_schedules_to_next_valid_slot() {
    use chrono::TimeZone;
    let ms = |day: u32, hour: u32, min: u32, sec: u32| {
        chrono::Utc
            .with_ymd_and_hms(2096, 6, day, hour, min, sec)
            .unwrap()
            .timestamp_millis()
    };
    // Narrow daily window (09:00..=09:02 UTC): backoff past 09:02 must jump to next day 09:00.
    let (svc, dispatcher) = service(ScheduleStore::in_memory());
    let mut req = interval_req("cron-window", 60);
    req.cadence = ScheduleCadence::Cron { expression: "0-2 9 * * *".into() };
    let id = svc.store().create(req, ms(1, 8, 59, 0)).unwrap().id;
    dispatcher.then(Err("provider_error"), Some(1));
    assert_eq!(svc.tick(ms(1, 9, 0, 0)).failed, 1);
    assert_eq!(svc.store().get(&id).unwrap().unwrap().next_run_at_ms, Some(ms(1, 9, 1, 0)));
    dispatcher.then(Err("provider_error"), Some(1));
    assert_eq!(svc.tick(ms(1, 9, 1, 0)).failed, 1);
    let next = svc.store().get(&id).unwrap().unwrap().next_run_at_ms;
    assert_eq!(next, Some(ms(2, 9, 0, 0)));
    assert!(svc.store().tick_due(ms(2, 8, 59, 59)).unwrap().is_empty());

    // Repeating 5-minute cron: 4th failure pushes deadline to 09:23:xx, aligning to 09:25:00.
    let (svc, dispatcher) = service(ScheduleStore::in_memory());
    let mut req = interval_req("cron-five", 60);
    req.cadence = ScheduleCadence::Cron { expression: "*/5 * * * *".into() };
    let id = svc.store().create(req, ms(1, 8, 59, 0)).unwrap().id;
    for min in [0, 5, 10, 15] {
        dispatcher.then(Err("provider_error"), Some(1));
        assert_eq!(svc.tick(ms(1, 9, min, 0)).failed, 1);
    }
    let aligned = svc.store().get(&id).unwrap().unwrap().next_run_at_ms;
    assert_eq!(aligned, Some(ms(1, 9, 25, 0)));
    assert!(svc.store().tick_due(ms(1, 9, 24, 59)).unwrap().is_empty());
    assert_eq!(svc.store().tick_due(ms(1, 9, 25, 0)).unwrap().len(), 1);
}
