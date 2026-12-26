use super::super::occurrence::fleet_once_id;
use super::*;
use crate::backlog::StaleFenceEpoch;
use crate::storage::tests::TempDir;

#[test]
fn fleet_once_hash_has_a_stable_unambiguous_wire_encoding() {
    let stem = |id, slot| {
        let token = fleet_once_id(id, slot);
        let (owner, digest) = parse_occurrence_id(&token).unwrap();
        assert_eq!(owner, id);
        digest.to_owned()
    };
    let digest = stem("a", 12);
    assert_eq!(
        digest,
        "26de6c6e1796b6d1b68fd70157efabddce3225b95a7563d11dad1b7ea036776c"
    );
    assert_ne!(digest, stem("a1", 2));
    assert_ne!(digest, stem("b", 12));
    assert_ne!(digest, stem("a", 13));
    assert_ne!(stem("loop:a", -1), stem("loop:a", 1));
    assert!(parse_occurrence_id(&format!("fleet_once:b:{digest}:12")).is_none());
    assert!(parse_occurrence_id(&format!("fleet_once:a:{digest}:13")).is_none());
}

#[test]
fn fleet_once_cron_survives_divergent_host_counters_claims_and_replay() {
    let a = TempDir::new("fleet-once-a");
    let b = TempDir::new("fleet-once-b");
    let path = a.path().join(SCHEDULES_FILE_NAME);
    let other = b.path().join(SCHEDULES_FILE_NAME);
    let first = ScheduleStore::open_fleet_once(&path, 1).unwrap();
    let job = first
        .create(
            sample_req(ScheduleCadence::Cron {
                expression: "* * * * *".into(),
            }),
            OUTCOME_TEST_START_MS,
        )
        .unwrap();
    fs::copy(&path, &other).unwrap();
    let second = ScheduleStore::open_fleet_once(&other, 4).unwrap();
    let due = job.next_run_at_ms.unwrap();
    let manual = second.run_now(&job.id, due).unwrap().1;
    let run = first.tick_due(due).unwrap().remove(0);
    let retry = second.tick_due(due + 1).unwrap().remove(0);
    assert_ne!(run.run_number, retry.run_number);
    assert_eq!(run.occurrence_id, retry.occurrence_id);
    assert_eq!(run.occurrence_id, fleet_once_id(&job.id, due));
    assert_ne!(manual.occurrence_id, retry.occurrence_id);
    assert_eq!(run.routing.fence_epoch, 1);
    assert_eq!(retry.routing.fence_epoch, 4);
    let claim = first.claim(&run, due).unwrap().unwrap();
    let root = crate::execution_journal::schedule_root(&run.occurrence_id);
    assert!(live_schedule_claims(a.path(), &Default::default()).is_live_delegate(&root));
    let ticket = first.reserve_execution(&run).unwrap().unwrap();
    ticket.confirm(200).unwrap();
    assert!(first.reserve_execution(&retry).unwrap().is_none());
    drop(claim);
    let reopened = ScheduleStore::open_fleet_once(&path, 1).unwrap();
    let result = reopened
        .record_occurrence_outcome(
            &job.id,
            &retry.occurrence_id,
            OccurrenceOutcome {
                status: OccurrenceStatus::Succeeded,
                finished_at_ms: due + 2,
                summary: None,
            },
        )
        .unwrap();
    assert!(matches!(
        result,
        OccurrenceOutcomeDisposition::Recorded { .. }
    ));
}

#[test]
fn stale_schedule_writer_cannot_tick_edit_notes_or_overwrite_a_new_owner() {
    let dir = TempDir::new("schedule-fencing");
    let path = dir.path().join(SCHEDULES_FILE_NAME);
    let open = |epoch| ScheduleStore::open_fleet_once(&path, epoch).unwrap();
    let old = open(7);
    let job = old
        .create(interval_req("epoch", 60), OUTCOME_TEST_START_MS)
        .unwrap();
    let due = job.next_run_at_ms.unwrap();
    open(7).notepad_set(&job.id, "owner", "old", 1).unwrap();
    let new = open(8);
    let note = new.notepad_set(&job.id, "owner", "new", 2).unwrap();
    let before = fs::read(&path).unwrap();
    let stale = Some(StaleFenceEpoch {
        incoming: 7,
        current: 8,
    });
    assert_eq!(old.tick_due(due).unwrap_err().stale_fence_epoch(), stale);
    assert_eq!(
        old.notepad_remove(&job.id, None)
            .unwrap_err()
            .stale_fence_epoch(),
        stale
    );
    assert_eq!(
        open(7).delete(&job.id).unwrap_err().stale_fence_epoch(),
        stale
    );
    let local = ScheduleStore::open(&path).unwrap();
    assert_eq!(
        local.pause(&job.id).unwrap_err().stale_fence_epoch(),
        Some(StaleFenceEpoch {
            incoming: 0,
            current: 8
        })
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(local.notepad(&job.id).unwrap(), note);
    let run = new.tick_due(due).unwrap().remove(0);
    assert_eq!(run.run_number, 1);
    assert_eq!(
        old.record_outcome(&job.id, "late")
            .unwrap_err()
            .stale_fence_epoch(),
        stale
    );
    assert_eq!(new.get(&job.id).unwrap().unwrap().last_outcome, None);
}

#[test]
fn stale_store_cannot_reserve_tickets_and_can_refresh_its_lease_in_place() {
    let dir = TempDir::new("schedule-ticket-fence");
    let path = dir.path().join(SCHEDULES_FILE_NAME);
    let old = ScheduleStore::open_fleet_once(&path, 1).unwrap();
    let owner = ScheduleStore::open_fleet_once(&path, 2).unwrap();
    let job = owner
        .create(interval_req("owner", 60), OUTCOME_TEST_START_MS)
        .unwrap();
    let run = owner
        .tick_due(job.next_run_at_ms.unwrap())
        .unwrap()
        .remove(0);
    let stale = Some(StaleFenceEpoch {
        incoming: 1,
        current: 2,
    });
    let error = old.reserve_execution(&run).expect_err("stale reservation");
    assert_eq!(error.stale_fence_epoch(), stale);
    let submit = |name| {
        old.submit(
            CreateScheduleBody {
                schedule: interval_req(name, 60),
                client_request_id: Some("epoch-create".into()),
                auto_retire: false,
            },
            OUTCOME_TEST_START_MS,
        )
    };
    assert_eq!(submit("old").unwrap_err().stale_fence_epoch(), stale);
    old.set_fleet_epoch(3);
    old.reserve_execution(&run)
        .unwrap()
        .unwrap()
        .confirm(200)
        .unwrap();
    let created = submit("new").unwrap();
    let due = old.tick_due(created.next_run_at_ms.unwrap()).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].routing.fence_epoch, 3);
    assert_eq!(
        owner.pause(&job.id).unwrap_err().stale_fence_epoch(),
        Some(StaleFenceEpoch {
            incoming: 2,
            current: 3
        })
    );
}

#[test]
fn duplicate_at_iteration_limit_isolates_deadline_overflow_from_other_jobs() {
    let store = ScheduleStore::in_memory();
    store.set_fleet_epoch(1);
    let mut req = interval_req("rewound", 60);
    req.max_iterations = Some(2);
    let job = store.create(req, OUTCOME_TEST_START_MS).unwrap();
    let slot = job.next_run_at_ms.unwrap();
    assert_eq!(store.tick_due(slot).unwrap().len(), 1);
    let mut other = interval_req("healthy", 60);
    other.max_iterations = Some(1);
    let healthy = store.create(other, slot).unwrap();
    store
        .mutate_and_persist(|items| {
            items.get_mut(&job.id).unwrap().next_run_at_ms = Some(slot);
            Ok((true, ()))
        })
        .unwrap();
    let due = store.tick_due(i64::MAX).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].schedule_id, healthy.id);
    let paused = store.get(&job.id).unwrap().unwrap();
    assert_eq!(paused.status, ScheduleStatus::Paused);
    assert_eq!(paused.run_count, 1);
    assert!(paused.next_run_at_ms.is_none());
    assert!(paused.last_outcome.unwrap().contains("overflow"));
}

#[test]
fn sqlite_fence_survives_snapshot_rollback_and_failed_cron_commit() {
    let dir = TempDir::new("schedule-sqlite-fence");
    let path = dir.path().join(SCHEDULES_FILE_NAME);
    let open = |epoch| ScheduleStore::open_fleet_once(&path, epoch).unwrap();
    let first = open(1);
    let job = first
        .create(interval_req("epoch", 60), OUTCOME_TEST_START_MS)
        .unwrap();
    let before = fs::read(&path).unwrap();
    let failed = open(9);
    failed.fail_persist.store(true, Ordering::SeqCst);
    assert!(failed.tick_due(job.next_run_at_ms.unwrap()).is_err());
    assert_eq!(fs::read(&path).unwrap(), before);
    open(2).record_outcome(&job.id, "new owner").unwrap();
    let note = open(2).notepad_set(&job.id, "key", "value", 1).unwrap();
    fs::write(&path, &before).unwrap();
    let stale = Some(StaleFenceEpoch {
        incoming: 1,
        current: 2,
    });
    let reopened = open(1);
    assert_eq!(
        ScheduleStore::open(&path)
            .unwrap()
            .pause(&job.id)
            .unwrap_err()
            .stale_fence_epoch(),
        Some(StaleFenceEpoch {
            incoming: 0,
            current: 2
        })
    );
    assert_eq!(
        reopened.pause(&job.id).unwrap_err().stale_fence_epoch(),
        stale
    );
    assert_eq!(
        reopened
            .notepad_remove(&job.id, None)
            .unwrap_err()
            .stale_fence_epoch(),
        stale
    );
    let rejected = reopened.with_state_db::<()>(state_db::Access::Edit, |_| {
        panic!("a stale SQLite writer must not enter the mutation")
    });
    assert_eq!(rejected.unwrap_err().stale_fence_epoch(), stale);
    assert_eq!(reopened.notepad(&job.id).unwrap(), note);
    assert_eq!(fs::read(&path).unwrap(), before);
}
