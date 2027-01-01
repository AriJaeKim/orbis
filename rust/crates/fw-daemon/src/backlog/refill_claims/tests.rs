use super::*;
use crate::runner::{SessionService, StubAgentRunner};
use crate::threads::{MAIN_CONSOLE_THREAD_ID, NewDelegate};

struct Fixture {
    store: ThreadStore,
    ledger: Ledger,
    item: String,
    run: String,
}

impl Fixture {
    fn claim() -> Self {
        let dir = crate::storage::tests::temp_root("durable-refill");
        let store = ThreadStore::open(&dir).unwrap();
        let mut ledger = Ledger::open(&dir).unwrap();
        let item = ledger
            .upsert(&Entry {
                repo: "repo".into(),
                title: "task".into(),
                branch: Some("branch".into()),
                ..Default::default()
            })
            .unwrap();
        let mut owner = Owner::new().unwrap();
        owner.start_s = Some(1); // Same PID, different epoch: an exited owner.
        let run = format!("refill-{item}-{}", owner.epoch);
        let stamp = Utc::now().to_rfc3339();
        ledger.write(|tx| {
            tx.execute("UPDATE backlog_items SET status='in_progress', updated_at=? WHERE id=?",params![stamp,item])?;
            event(tx, &item, &stamp, "auto_refill_claimed")?;
            tx.execute("INSERT INTO refill_claims(item_id,run_id,claimed_at,owner_pid,owner_start,epoch,heartbeat_ms)
                VALUES (?,?,?,?,?,?,?)",params![item,run,stamp,owner.pid,1,owner.epoch,owner.heartbeat_ms])?;
            Ok(())
        }).unwrap();
        Self {
            store,
            ledger,
            item,
            run,
        }
    }

    fn status(&self) -> String {
        self.ledger
            .0
            .query_row(
                "SELECT status FROM backlog_items WHERE id=?",
                [&self.item],
                |row| row.get(0),
            )
            .unwrap()
    }
    fn delegate(&self) {
        self.store
            .create_delegate(
                NewDelegate {
                    id: Some(self.run.clone()),
                    parent_thread_id: MAIN_CONSOLE_THREAD_ID.into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    worktree: None,
                },
                Utc::now(),
            )
            .unwrap();
    }
}

#[test]
fn slot_refill_durable_retry_delays_and_failure_cap() {
    use crate::backlog::retry_allowed;
    let mut f = Fixture::claim();
    let now = Utc::now();
    for (index, delay) in [60, 300, 86400].into_iter().enumerate() {
        let at = now + chrono::Duration::hours(index as i64);
        f.ledger.write(|tx| {
            event(tx, &f.item, &at.to_rfc3339(), if index == 1 {
                "auto_refill_failed"
            } else {
                "auto_refill_recovered"
            })
        }).unwrap();
        let reopened = Ledger::open(f.store.state_dir()).unwrap();
        let allowed = |secs| retry_allowed(&reopened.0, &f.item, at + chrono::Duration::seconds(secs)).unwrap();
        assert!(!allowed(delay - 1));
        assert_eq!(allowed(delay), index < 2);
    }
}

#[test]
fn durable_refill_boundary_kill_before_spawn_releases_only_owned_revision() {
    let mut f = Fixture::claim();
    f.store.reconcile_interrupted_runs(Utc::now()).unwrap();
    assert_eq!(f.status(), "todo");
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(f.store.clone(), stub.clone());
    let checkout = f.store.state_dir().join("checkout");
    assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&checkout).status().unwrap().success());
    f.ledger.0.execute("UPDATE backlog_items SET worktree=? WHERE id=?",
        params![checkout.to_string_lossy(), f.item]).unwrap();
    let revision: String = f.ledger.0.query_row(
        "SELECT updated_at FROM backlog_items WHERE id=?", [&f.item], |row| row.get(0)
    ).unwrap();
    for _ in 0..2 {
        f.ledger
            .refill(&mut crate::worktrees::RefillChecks::unverified(), &f.item, |_| Ok(()), &svc, "codex", ("gpt-6.2-sol", None), &revision)
            .unwrap();
        reconcile_refills(&f.store).unwrap();
    }
    assert!(stub.recorded_runs().is_empty(), "recovery must back off");
    // An explicit edit releases the item. A second claim cannot launch a duplicate.
    f.ledger.write(|tx| event(tx, &f.item, &Utc::now().to_rfc3339(), "upsert")).unwrap();
    for _ in 0..2 {
        f.ledger.refill(&mut crate::worktrees::RefillChecks::unverified(), &f.item, |_| Ok(()), &svc, "codex", ("gpt-6.2-sol", None), &revision).unwrap();
    }
    assert_eq!(stub.recorded_runs().len(), 1);
    let edited = Fixture::claim();
    edited
        .ledger
        .0
        .execute(
            "UPDATE backlog_items SET updated_at=? WHERE id=?",
            params!["operator", edited.item],
        )
        .unwrap();
    reconcile_refills(&edited.store).unwrap();
    assert_eq!(edited.status(), "in_progress");
}

#[test]
fn durable_refill_live_child_survives_owner_death_then_releases_once() {
    let f = Fixture::claim();
    f.delegate();
    record_refill_worker(f.store.state_dir(), &f.run, std::process::id()).unwrap();
    f.store.reconcile_interrupted_runs(Utc::now()).unwrap();
    assert_eq!(f.status(), "in_progress");
    assert_eq!(
        f.store.get_delegate(&f.run).unwrap().state,
        DelegateState::Starting
    );
    f.ledger
        .0
        .execute("UPDATE refill_claims SET worker_start=1", [])
        .unwrap();
    for _ in 0..2 {
        reconcile_refills(&f.store).unwrap();
    }
    assert_eq!(f.status(), "todo");
    assert_eq!(
        f.store.get_delegate(&f.run).unwrap().state,
        DelegateState::Failed
    );
    let count: i64 = f
        .ledger
        .0
        .query_row(
            "SELECT COUNT(*) FROM backlog_events WHERE event_kind='auto_refill_recovered'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn durable_refill_terminal_receipt_never_requeues_success() {
    let f = Fixture::claim();
    f.delegate();
    f.store
        .transition_delegate(&f.run, DelegateState::Completed, None, Utc::now())
        .unwrap();
    reconcile_refills(&f.store).unwrap();
    assert_eq!(f.status(), "in_review");
    let count: i64 = f
        .ledger
        .0
        .query_row("SELECT COUNT(*) FROM refill_claims", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn durable_refill_argv_launch_gap_never_requeues_after_owner_death() {
    let f = Fixture::claim();
    f.delegate();
    begin_refill_launch(f.store.state_dir(), &f.run).unwrap();
    assert!(begin_refill_launch(f.store.state_dir(), &f.run).is_err());
    reconcile_refills(&f.store).unwrap();
    assert_eq!(f.status(), "blocked");
    assert_eq!(
        f.store.get_delegate(&f.run).unwrap().state,
        DelegateState::Failed
    );
    assert!(record_refill_worker(f.store.state_dir(), &f.run, std::process::id()).is_err());
}

#[test]
fn durable_refill_live_owner_cannot_renew_missing_worker() {
    let mut f = Fixture::claim();
    f.delegate();
    let now = Utc::now();
    f.ledger
        .0
        .execute(
            "UPDATE refill_claims SET owner_start=NULL,heartbeat_ms=?",
            [now.timestamp_millis()],
        )
        .unwrap();
    for elapsed in [
        1,
        UNSTARTED_CLAIM_TIMEOUT_MS - 1,
        UNSTARTED_CLAIM_TIMEOUT_MS,
    ] {
        let recovered = f
            .ledger
            .write(|tx| reconcile(tx, &f.store, now + chrono::Duration::milliseconds(elapsed)))
            .unwrap();
        assert_eq!(
            recovered.live.contains(&f.run),
            elapsed < UNSTARTED_CLAIM_TIMEOUT_MS
        );
    }
    assert_eq!(f.status(), "todo");
    assert!(begin_refill_launch(f.store.state_dir(), &f.run).is_err());
}

#[test]
fn failover_previously_reserved_refill_never_launches_on_standby() {
    let (a, b) = crate::failover_leases::tests::pair();
    let mut f = Fixture::claim();
    f.store.reconcile_interrupted_runs(Utc::now()).unwrap();
    let stub = Arc::new(StubAgentRunner::new());
    let svc = SessionService::new(f.store.clone(), stub.clone());
    let checkout = f.store.state_dir().join("checkout");
    assert!(std::process::Command::new("git").args(["init", "-q"]).arg(&checkout).status().unwrap().success());
    f.ledger.0.execute("UPDATE backlog_items SET worktree=? WHERE id=?",
        params![checkout.to_string_lossy(), f.item]).unwrap();
    f.ledger.write(|tx| event(tx, &f.item, &Utc::now().to_rfc3339(), "upsert")).unwrap();
    let revision: String = f.ledger.0.query_row(
        "SELECT updated_at FROM backlog_items WHERE id=?", [&f.item], |row| row.get(0)
    ).unwrap();
    assert!(a.reserve_launch("backlog", &f.item, 0).is_ok());
    crate::failover_leases::tests::transfer(&a, &b);
    for (node, expected) in [(a, "lease_fenced"), (b, "conflict")] {
        let result = f.ledger.refill_checked(&mut crate::worktrees::RefillChecks::unverified(), &f.item, |_, _| Ok(()),
            &svc, "codex", ("gpt-6.2-sol", None), &revision, Some(&node), |_, _| true).unwrap();
        assert_eq!(result, expected);
    }
    assert!(stub.recorded_runs().is_empty());
}

#[test]
fn slot_refill_missing_row_is_conflict_but_sql_errors_propagate() {
    let mut f = Fixture::claim();
    let svc = SessionService::without_runner(f.store);
    let attempt = |ledger: &mut Ledger| {
        ledger.refill(&mut crate::worktrees::RefillChecks::unverified(), "missing", |_| panic!("unexpected admission"), &svc,
            "codex", ("gpt-6.3-astra", None), "missing")
    };
    assert_eq!(attempt(&mut f.ledger).unwrap(), "conflict");
    f.ledger.0.execute("ALTER TABLE backlog_items RENAME TO unavailable", []).unwrap();
    assert!(attempt(&mut f.ledger).is_err());
}

#[test]
fn terminal_refill_claims_transition_and_delete_atomically() {
    for (state, expected) in [
        (DelegateState::Completed, "in_review"),
        (DelegateState::NoChange, "in_review"),
        (DelegateState::Blocked, "blocked"),
        (DelegateState::Cancelled, "blocked"),
    ] {
        let f = Fixture::claim();
        f.delegate();
        f.store.transition_delegate(&f.run, DelegateState::Working, None, Utc::now()).unwrap();
        f.store.transition_delegate(&f.run, state, Some("result".into()), Utc::now()).unwrap();
        let claims = || f.ledger.0.query_row("SELECT count(*) FROM refill_claims", [], |r| r.get::<_, i64>(0)).unwrap();
        f.ledger.0.execute_batch("CREATE TRIGGER fail_delete BEFORE DELETE ON refill_claims
            BEGIN SELECT RAISE(ABORT,'fault'); END;").unwrap();
        assert!(reconcile_refills(&f.store).is_err());
        assert_eq!((f.status().as_str(), claims()), ("in_progress", 1));
        f.ledger.0.execute_batch("DROP TRIGGER fail_delete").unwrap();
        reconcile_refills(&f.store).unwrap();
        assert_eq!((f.status().as_str(), claims()), (expected, 0));
    }
}

#[test]
fn orphaned_refill_claims_preserve_active_delegates_and_block_unknown_outcomes() {
    for active in [true, false] {
        let f = Fixture::claim();
        if active {
            f.delegate();
        }
        f.ledger.0.execute("DELETE FROM refill_claims", []).unwrap();
        assert!(has_refill_work(f.store.state_dir()).unwrap());
        reconcile_refills(&f.store).unwrap();
        assert_eq!(f.status(), if active { "in_progress" } else { "blocked" });
        assert_eq!(has_refill_work(f.store.state_dir()).unwrap(), active);
    }
}

#[test]
fn refill_work_probe_ignores_manual_rows_and_ledgers_without_a_claim_table() {
    let f = Fixture::claim();
    let dir = f.store.state_dir();
    assert!(has_refill_work(dir).unwrap());
    // An operator edit takes the row over, so recovery has nothing left to do.
    f.ledger.0.execute_batch(
        "DELETE FROM refill_claims; UPDATE backlog_items SET updated_at='operator'",
    ).unwrap();
    assert!(!has_refill_work(dir).unwrap());

    f.ledger.0.execute_batch("DROP TABLE refill_launching; DROP TABLE refill_claims").unwrap();
    assert!(!has_refill_work(dir).unwrap());
    assert!(!reconcile_refills(&f.store).unwrap().interrupted);
}

#[test]
fn refill_claims_timers_stay_stable_across_wall_clock_jumps() {
    use fw_core::boot_clock::{BootClock, FakeBootClock};
    const BOOT_MS: u64 = 50_000;
    const WALL_MS: i64 = 1_780_000_000_000;
    struct Restore(Option<Arc<FakeBootClock>>);
    impl Drop for Restore {
        fn drop(&mut self) { schema::TEST_CLOCK.set(self.0.take()); }
    }

    for (step, ambiguous) in [(3_600_000_i64, false), (-3_600_000_i64, false), (3_600_000_i64, true), (-3_600_000_i64, true)] {
        let clock = Arc::new(FakeBootClock::new(BOOT_MS, WALL_MS));
        let _restore = Restore(schema::TEST_CLOCK.replace(Some(clock.clone())));
        let mut f = Fixture::claim();
        f.delegate();
        f.ledger
            .0
            .execute(
                "UPDATE refill_claims SET owner_start=NULL,heartbeat_ms=?",
                [WALL_MS],
            )
            .unwrap();
        if ambiguous {
            begin_refill_launch(f.store.state_dir(), &f.run).unwrap();
        }
        // Seed anchor at t=0.
        let r0 = f.ledger.write(|tx| reconcile(tx, &f.store, DateTime::from_timestamp_millis(WALL_MS).unwrap())).unwrap();
        assert!(r0.live.contains(&f.run));

        // Jump UTC +/-1h while only 119_999 ms of boot time passed.
        clock.advance(UNSTARTED_CLAIM_TIMEOUT_MS as u64 - 1);
        clock.step_wall(step);
        let stale_utc = DateTime::from_timestamp_millis(clock.wall_ms()).unwrap();
        let r1 = f.ledger.write(|tx| reconcile(tx, &f.store, stale_utc)).unwrap();
        assert!(r1.live.contains(&f.run), "step={step} ambiguous={ambiguous}");

        // Advance 1 ms more (total 120_000 ms elapsed): reclaim/quarantine exactly once.
        clock.advance(1);
        let r2 = f.ledger.write(|tx| reconcile(tx, &f.store, DateTime::from_timestamp_millis(clock.wall_ms()).unwrap())).unwrap();
        assert!(!r2.live.contains(&f.run), "step={step} ambiguous={ambiguous}");
        assert_eq!(f.status(), if ambiguous { "blocked" } else { "todo" });
    }

    // Dead-worker 30 s exit grace stays stable across +/-1h UTC steps.
    for step in [3_600_000_i64, -3_600_000_i64] {
        let clock = Arc::new(FakeBootClock::new(BOOT_MS, WALL_MS));
        let _restore = Restore(schema::TEST_CLOCK.replace(Some(clock.clone())));
        let mut f = Fixture::claim();
        f.delegate();
        f.ledger
            .0
            .execute(
                "UPDATE refill_claims SET owner_start=NULL,worker_pid=?,worker_start=1,heartbeat_ms=?,dead_since_ms=?",
                params![std::process::id(), WALL_MS, WALL_MS],
            )
            .unwrap();
        assert!(f.ledger.write(|tx| reconcile(tx, &f.store, DateTime::from_timestamp_millis(WALL_MS).unwrap())).unwrap().live.contains(&f.run));
        clock.advance(WORKER_EXIT_GRACE_MS as u64 - 1);
        clock.step_wall(step);
        assert!(f.ledger.write(|tx| reconcile(tx, &f.store, DateTime::from_timestamp_millis(clock.wall_ms()).unwrap())).unwrap().live.contains(&f.run));
        clock.advance(1);
        assert!(!f.ledger.write(|tx| reconcile(tx, &f.store, DateTime::from_timestamp_millis(clock.wall_ms()).unwrap())).unwrap().live.contains(&f.run));
        assert_eq!(f.status(), "todo");
    }
}
