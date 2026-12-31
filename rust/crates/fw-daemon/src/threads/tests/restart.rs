use super::*;
use crate::restart_continuation::{
    CONTINUATION_COMMAND_PREFIX, CONTINUATION_MESSAGE_PREFIX, CRASH_LOOP_WINDOW_MS,
};

const THREAD: &str = "recovery-thread";
const CHILD: &str = "recovery-child";

#[path = "schedule_recovery.rs"]
mod schedule_recovery;
#[path = "restart_bounds.rs"]
mod restart_bounds;

struct Fixture {
    root: PathBuf,
    store: ThreadStore,
    now: DateTime<Utc>,
}

impl Fixture {
    fn new() -> Self {
        let root = crate::storage::tests::temp_root("fw-restart-runs");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        store
            .create_thread(
                NewThread {
                    id: Some(THREAD.into()),
                    title: "Recovery thread".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
        Self { root, store, now }
    }

    fn start(&mut self) -> String {
        self.now += chrono::Duration::milliseconds(1);
        let (message, _) = self
            .store
            .append_message(
                THREAD,
                NewMessage {
                    id: None,
                    role: "user".into(),
                    content: "Review this workspace".into(),
                    finish_reason: None,
                    partial: false,
                },
                self.now,
            )
            .unwrap();
        self.store
            .begin_recorded_run(THREAD, message.id.clone(), self.now)
            .unwrap();
        message.id
    }

    fn start_other_thread(&self, id: &str) {
        self
            .store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: "Busy".into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: None,
                },
                self.now,
            )
            .unwrap();
        let (message, _) = self
            .store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "user".into(),
                    content: "busy turn".into(),
                    finish_reason: None,
                    partial: false,
                },
                self.now,
            )
            .unwrap();
        self
            .store
            .begin_recorded_run(id, message.id, self.now)
            .unwrap();
    }

    fn boot(&mut self) {
        self.now += chrono::Duration::milliseconds(1);
        self.store = ThreadStore::open(&self.root).unwrap();
        self.store.reconcile_interrupted_runs(self.now).unwrap();
    }

    fn record(&self) -> LineageRecord {
        self.store.recorded_run(THREAD).unwrap().unwrap()
    }

    fn thread(&self) -> ThreadRecord {
        self.store.get_thread(THREAD).unwrap()
    }

    fn delegate(&self, id: &str, worktree: Option<String>) {
        self.store
            .create_delegate(
                NewDelegate {
                    id: Some(id.into()),
                    parent_thread_id: THREAD.into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    worktree,
                },
                self.now,
            )
            .unwrap();
        self.store
            .transition_delegate(id, DelegateState::Working, None, self.now)
            .unwrap();
    }
}

struct NoopDurableExec;
impl crate::schedules::ScheduleDispatcher for NoopDurableExec {
    fn durable_claim(&self) -> bool {
        true
    }
    fn dispatch(&self, _: &crate::schedules::DueScheduleRun) -> Result<String, String> {
        Ok("ok".into())
    }
}

fn make_test_schedule(
    store: &crate::schedules::ScheduleStore,
    name: &str,
    mode: crate::schedules::ExecutionMode,
    target: &str,
    now_ms: i64,
) -> crate::schedules::ScheduleRecord {
    use crate::schedules::{CreateScheduleRequest, ScheduleCadence};
    store
        .create(
            CreateScheduleRequest {
                monitor: None,
                read_only: false, target_node: None,
                route: Default::default(),
                actions_mode: Default::default(),
                backlog_repo: None,
                core_id: None,
                name: name.into(),
                prompt: "work".into(),
                cadence: ScheduleCadence::Interval {
                    interval_secs: 3600,
                },
                category: None,
                execution_mode: mode,
                use_schedule_provider: false,
                target_thread_id: Some(target.into()),
                provider: Some("codex".into()),
                model: None,
                compute: None,
                reasoning_effort: None,
                max_iterations: None,
                status: None,
                timezone: None,
            },
            now_ms,
        )
        .unwrap()
}

#[test]
fn boot_with_no_interrupted_runs_keeps_existing_state() {
    let mut fixture = Fixture::new();
    let before = fixture.thread();
    fixture.boot();
    assert_eq!(fixture.thread(), before);
    assert!(!fixture.store.restart_runs_dir.exists());
}

#[test]
fn interrupted_recorded_run_gets_one_durable_continuation() {
    let mut fixture = Fixture::new();
    let source_id = fixture.start();
    fixture.boot();
    fixture.boot();
    let record = fixture.record();
    let plan = record.continuation.unwrap();
    assert_eq!(plan.thread_id, THREAD);
    assert_eq!(plan.source_run_id, source_id);
    assert_eq!(
        plan.message_id,
        format!("{CONTINUATION_MESSAGE_PREFIX}{source_id}")
    );
    assert_eq!(
        plan.command_id,
        format!("{CONTINUATION_COMMAND_PREFIX}{source_id}")
    );
    let thread = fixture.thread();
    assert_eq!(thread.messages.len(), 2);
    assert_eq!(
        thread.messages[1].metadata,
        Some(serde_json::to_value(plan).unwrap())
    );
}

#[test]
fn crash_loop_at_cap_marks_run_failed_and_stays_failed() {
    let mut fixture = Fixture::new();
    for _ in 0..DEFAULT_MAX_CONSECUTIVE_RESTARTS {
        fixture.start();
        fixture.boot();
        assert!(fixture.record().continuation.is_some());
    }
    let capped_id = fixture.start();
    fixture.boot();
    let before = fixture.thread();
    fixture.boot();
    let record = fixture.record();
    let run = record.runs.last().unwrap();
    assert_eq!(run.id, capped_id);
    assert_eq!(run.status, RunStatus::Failed);
    assert!(record.continuation.is_none());
    let failure = before.messages.last().unwrap();
    assert_eq!(failure.content, FAILED_NOTE);
    assert_eq!(
        failure.metadata,
        Some(serde_json::json!({"reason": "crash_loop_halted"}))
    );
    assert_eq!(fixture.thread(), before);
}

#[test]
fn old_crashes_age_out_of_the_live_chain() {
    let mut fixture = Fixture::new();
    for _ in 0..DEFAULT_MAX_CONSECUTIVE_RESTARTS {
        fixture.start();
        fixture.boot();
    }
    fixture.now += chrono::Duration::milliseconds(CRASH_LOOP_WINDOW_MS);
    fixture.start();
    fixture.boot();
    assert!(fixture.record().continuation.is_some());
}

#[test]
fn archived_settled_snoozed_or_cancelled_threads_get_no_note() {
    for status in [RunStatus::Completed, RunStatus::Cancelled] {
        let mut fixture = Fixture::new();
        fixture.start();
        fixture
            .store
            .finish_recorded_run(THREAD, status, fixture.now)
            .unwrap();
        let before = fixture.thread();
        fixture.boot();
        assert_eq!(fixture.thread(), before);
        assert!(fixture.record().continuation.is_none());
        assert_eq!(fixture.record().runs[0].status, status);
    }

    for preferences in [
        ThreadPreferences {
            archived: true,
            ..ThreadPreferences::default()
        },
        ThreadPreferences {
            settled_override: true,
            ..ThreadPreferences::default()
        },
        ThreadPreferences {
            snoozed_until_ms: Some(i64::MAX),
            ..ThreadPreferences::default()
        },
    ] {
        let mut fixture = Fixture::new();
        fixture.start();
        atomic(
            &fixture.store.preferences_path(THREAD),
            &serde_json::to_vec(&preferences).unwrap(),
            None,
        )
        .unwrap();
        let before = fixture.thread();
        fixture.boot();
        assert_eq!(fixture.thread(), before);
        assert!(fixture.record().continuation.is_none());
        assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
    }
}

#[test]
fn delegated_child_checkpoint_stays_in_child_record() {
    let mut fixture = Fixture::new();
    fixture.delegate(CHILD, Some(fixture.root.to_string_lossy().into_owned()));
    fixture.delegate("legacy-child", None);
    fixture.delegate("cancelled-child", None);
    fixture
        .store
        .transition_delegate(
            "cancelled-child",
            DelegateState::Cancelled,
            None,
            fixture.now,
        )
        .unwrap();
    let parent = fixture.thread();
    fixture.boot();
    let child = fixture.store.get_delegate(CHILD).unwrap();
    let plan = child.restart_continuation.as_ref().unwrap();
    assert_ne!(plan.thread_id, THREAD);
    let child_thread = fixture.store.get_thread(&plan.thread_id).unwrap();
    assert_eq!(child_thread.messages.len(), 1);
    assert_eq!(
        child_thread.messages[0].metadata,
        Some(serde_json::to_value(plan).unwrap())
    );
    assert_eq!(plan.source_run_id, CHILD);
    assert_eq!(
        plan.command_id,
        format!("{CONTINUATION_COMMAND_PREFIX}{CHILD}")
    );
    let legacy = fixture.store.get_delegate("legacy-child").unwrap();
    assert_eq!(legacy.state, DelegateState::Failed);
    assert!(legacy.restart_continuation.is_none());
    let cancelled = fixture.store.get_delegate("cancelled-child").unwrap();
    assert_eq!(cancelled.state, DelegateState::Cancelled);
    assert!(cancelled.restart_continuation.is_none());
    fixture.boot();
    assert_eq!(fixture.store.get_delegate(CHILD).unwrap(), child);
    assert_eq!(fixture.thread(), parent);
}

#[test]
fn reconcile_preserves_live_dev_schedule_delegates_and_prompt_locked_threads_until_release() {
    use crate::schedules::{ExecutionMode, SCHEDULES_FILE_NAME, ScheduleAccess};

    let mut fixture = Fixture::new();
    let now_ms = fixture.now.timestamp_millis();
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();

    // 1. Live DEV Delegate schedule claim protects root + failover delegates.
    let del_sched = make_test_schedule(dev.store(), "dev-del", ExecutionMode::Delegate, THREAD, now_ms);
    let del_rec = dev.request_manual_run(&del_sched.id, now_ms + 1).unwrap();
    let root_id = crate::execution_journal::schedule_root(&del_rec.run_history[0].occurrence_id);
    let failover_id = format!("{root_id}-cloud-1");
    fixture.delegate(&root_id, None);
    fixture.delegate(&failover_id, None);
    fixture.delegate("stale-unclaimed-child", None);

    // 2. Queued DEV Console occurrence WITHOUT a prompt lock must NOT protect an
    //    unrelated interrupted turn on THREAD (Finding 4).
    let con_sched = make_test_schedule(dev.store(), "dev-con", ExecutionMode::Console, THREAD, now_ms);
    dev.request_manual_run(&con_sched.id, now_ms + 2).unwrap();
    let unrelated_msg = fixture.start();

    // 3. Live cross-process prompt lock protects LOCKED_THREAD; STALE_THREAD is unclaimed.
    const LOCKED_THREAD: &str = "locked-thread";
    const STALE_THREAD: &str = "stale-thread";
    for id in [LOCKED_THREAD, STALE_THREAD] {
        fixture
            .store
            .create_thread(
                NewThread {
                    id: Some(id.into()),
                    title: id.into(),
                    provider: "codex".into(),
                    model: "gpt-5.3-codex".into(),
                    project_id: None,
                },
                fixture.now,
            )
            .unwrap();
        let (msg, _) = fixture
            .store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "user".into(),
                    content: "turn".into(),
                    finish_reason: None,
                    partial: false,
                },
                fixture.now,
            )
            .unwrap();
        fixture.store.begin_recorded_run(id, msg.id, fixture.now).unwrap();
    }
    let prompt_lock = fixture
        .store
        .try_lock_thread_prompt(LOCKED_THREAD)
        .unwrap()
        .expect("live cross-process thread prompt lock");

    // PROD restart while DEV holds delegate claim + LOCKED_THREAD prompt lock.
    fixture.boot();
    assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Working);
    assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Working);
    assert_eq!(fixture.store.get_delegate("stale-unclaimed-child").unwrap().state, DelegateState::Failed);
    // Unrelated interrupted turn on THREAD reconciled despite queued Console schedule.
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages[0].id, unrelated_msg);
    assert_eq!(fixture.thread().messages.len(), 2);
    // Prompt-locked thread stays protected; unclaimed thread reconciles.
    assert_eq!(fixture.store.get_thread(LOCKED_THREAD).unwrap().messages.len(), 1);
    assert_eq!(fixture.store.get_thread(STALE_THREAD).unwrap().messages.len(), 2);

    // Drop DEV service (releases .started locks) & prompt lock -> subsequent restart reconciles cleanly.
    drop(dev_access);
    drop(prompt_lock);
    assert!(fixture.root.join(SCHEDULES_FILE_NAME).is_file());
    fixture.boot();
    assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Failed);
    assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Failed);
    assert_eq!(fixture.store.get_thread(LOCKED_THREAD).unwrap().messages.len(), 2);
}

#[test]
fn reconcile_acquires_thread_lock_before_probing_live_schedule_claims() {
    // Regression for Finding 1: hold `thread_lock` from a peer thread while PROD
    // starts `reconcile_interrupted_runs`. DEV enqueues a schedule run and creates
    // its Working delegate BEFORE releasing `thread_lock` (or after). PROD must
    // probe `.started` claims AFTER acquiring `thread_lock` so it never observes
    // the new delegate against a stale pre-lock snapshot.
    use crate::schedules::{ExecutionMode, ScheduleAccess};
    use std::sync::{Arc, Barrier};

    let fixture = Fixture::new();
    let now_ms = fixture.now.timestamp_millis();
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();
    let sched = make_test_schedule(dev.store(), "race-del", ExecutionMode::Delegate, THREAD, now_ms);

    let prod_store = ThreadStore::open(&fixture.root).unwrap();
    let hold_lock = fixture.store.thread_lock().unwrap();
    let prod_started = Arc::new(Barrier::new(2));
    let prod_now = fixture.now + chrono::Duration::milliseconds(5);
    let prod_barrier = Arc::clone(&prod_started);
    let prod_handle = std::thread::spawn(move || {
        prod_barrier.wait();
        prod_store.reconcile_interrupted_runs(prod_now).unwrap();
    });

    prod_started.wait();
    // Give PROD time to enter `reconcile_interrupted_runs` and block on `thread_lock`.
    std::thread::sleep(std::time::Duration::from_millis(50));

    // While PROD is blocked waiting for `thread_lock`, DEV claims a new schedule run
    // and writes its Working delegate directly before `thread_lock` is released.
    let rec = dev.request_manual_run(&sched.id, now_ms + 1).unwrap();
    let root_id = crate::execution_journal::schedule_root(&rec.run_history[0].occurrence_id);
    let run = DelegateRun {
        id: root_id.clone(),
        parent_thread_id: THREAD.into(),
        provider: "codex".into(),
        model: "gpt-5.3-codex".into(),
        worktree: None,
        state: DelegateState::Working,
        restart_continuation: None,
        summary: None,
        started_at: None,
        updated_at: fixture.now.to_rfc3339(),
        execution_role: fw_contract::delegation_contract::ExecutionRole::Worker,
        seat_id: None,
        root_task_id: None,
        parent_run_id: None,
        delegation_depth: fw_contract::delegation_contract::MAX_DELEGATION_DEPTH,
        capability_grant: fw_contract::delegation_contract::CapabilityGrant::WORKER_DEFAULT,
        task_packet: None,
        prompt_fingerprint: None,
        result_receipt: None,
        checkpoint: None,
    };
    fixture.store.write_delegate(&run, false).unwrap();

    // Release `thread_lock` so PROD proceeds.
    drop(hold_lock);
    prod_handle.join().unwrap();

    assert_eq!(
        fixture.store.get_delegate(&root_id).unwrap().state,
        DelegateState::Working,
        "PROD must probe live schedule claims after acquiring thread_lock"
    );
    drop(dev_access);
}

#[test]
fn reconcile_preserves_live_dev_delegate_even_after_schedule_is_deleted() {
    // Regression for Finding 3: deleting a schedule while DEV holds its `.started`
    // lock must preserve `.started` + `.claim`, and a subsequent PROD restart must
    // still recognize the live delegate until DEV releases its claim.
    use crate::schedules::{ExecutionMode, ScheduleAccess};

    let mut fixture = Fixture::new();
    let now_ms = fixture.now.timestamp_millis();
    let dev_access =
        ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
            .into_edit_only();
    let dev = dev_access.manual_run_service().unwrap();

    let sched = make_test_schedule(dev.store(), "delete-me", ExecutionMode::Delegate, THREAD, now_ms);
    let rec = dev.request_manual_run(&sched.id, now_ms + 1).unwrap();
    let root_id = crate::execution_journal::schedule_root(&rec.run_history[0].occurrence_id);
    let failover_id = format!("{root_id}-cloud-1");
    fixture.delegate(&root_id, None);
    fixture.delegate(&failover_id, None);
    fixture.delegate("sched-abandoned-other", None);

    // Delete the schedule while DEV is still holding the live `.started` lock!
    dev.store().delete(&sched.id).unwrap();
    assert!(dev.store().get(&sched.id).unwrap().is_none());
    let started = fixture
        .root
        .join("schedule-outputs")
        .join(&sched.id)
        .join("1.started");
    let claim = started.with_extension("claim");
    assert!(started.is_file(), "live locked .started must not be pruned on delete");
    assert!(claim.is_file(), "live .claim metadata must not be pruned on delete");

    // PROD restarts while DEV is still running the deleted schedule's delegate.
    fixture.boot();
    assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Working);
    assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Working);
    assert_eq!(
        fixture.store.get_delegate("sched-abandoned-other").unwrap().state,
        DelegateState::Failed,
        "unrelated abandoned schedule delegate must still be reconciled"
    );

    // Once DEV exits (releasing `.started`), the next PROD restart reconciles it.
    drop(dev_access);
    fixture.boot();
    assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Failed);
    assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Failed);
}

#[test]
fn corrupt_schedule_storage_does_not_abort_interactive_thread_or_delegate_recovery() {
    // Regression for Finding 6: corrupt `schedules.json` must log a warning and
    // continue reconciling non-schedule threads and delegates, while failing closed
    // (skipping) only `sched-*` delegates.
    use crate::schedules::SCHEDULES_FILE_NAME;

    let mut fixture = Fixture::new();
    fixture.start();
    fixture.delegate("interactive-child", None);
    fixture.delegate("sched-0123456789abcdef0123456789abcdef0123456789abcdef", None);

    std::fs::write(fixture.root.join(SCHEDULES_FILE_NAME), b"{corrupt-json").unwrap();

    // Must succeed (not return Err) and reconcile interactive work while protecting sched-*!
    fixture.boot();
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages.len(), 2);
    assert_eq!(
        fixture.store.get_delegate("interactive-child").unwrap().state,
        DelegateState::Failed
    );
    assert_eq!(
        fixture
            .store
            .get_delegate("sched-0123456789abcdef0123456789abcdef0123456789abcdef")
            .unwrap()
            .state,
        DelegateState::Working,
        "schedule-prefixed delegates must fail closed when schedules.json is corrupt"
    );
}

#[test]
fn periodic_prod_orphan_recovery_reconciles_crashed_dev_delegate_and_thread_records() {
    // Regression for Finding 2: after PROD startup finishes, DEV crashes mid-run.
    // PROD's periodic `tick()` fails the abandoned schedule occurrences AND
    // reconciles their stuck Working delegate + Running recorded thread without
    // requiring a PROD restart, while still respecting live prompt locks.
    use crate::schedules::{ExecutionMode, OccurrenceStatus, ScheduleAccess};

    let mut fixture = Fixture::new();
    let t0 = fixture.now.timestamp_millis();

    // PROD boots cleanly.
    let prod_access = ScheduleAccess::open(&fixture.root);
    let prod = prod_access.service().unwrap();
    assert_eq!(prod.tick(t0).failed, 0);

    // Extra thread that will hold a live prompt lock when another schedule crashes.
    const BUSY_THREAD: &str = "still-locked-thread";
    fixture.start_other_thread(BUSY_THREAD);

    // DEV enqueues Delegate + Console runs and creates Working delegates + Running thread record, then crashes!
    let (del_id, root_id, failover_id, con_id, busy_sched_id) = {
        let dev_access =
            ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
                .into_edit_only();
        let dev = dev_access.manual_run_service().unwrap();

        let del = make_test_schedule(dev.store(), "dev-del-crash", ExecutionMode::Delegate, THREAD, t0 + 1);
        let del_rec = dev.request_manual_run(&del.id, t0 + 2).unwrap();
        let root_id = crate::execution_journal::schedule_root(&del_rec.run_history[0].occurrence_id);
        let failover_id = format!("{root_id}-cloud-1");
        fixture.delegate(&root_id, None);
        fixture.delegate(&failover_id, None);

        let con = make_test_schedule(dev.store(), "dev-con-crash", ExecutionMode::Console, THREAD, t0 + 3);
        dev.request_manual_run(&con.id, t0 + 4).unwrap();
        fixture.start();

        let busy_sched = make_test_schedule(
            dev.store(),
            "dev-busy-crash",
            ExecutionMode::Console,
            BUSY_THREAD,
            t0 + 5,
        );
        dev.request_manual_run(&busy_sched.id, t0 + 6).unwrap();

        (del.id, root_id, failover_id, con.id, busy_sched.id)
        // dev_access drops here -> releases .started locks (simulating DEV crash).
    };

    // Hold a live prompt lock on BUSY_THREAD to prove periodic reconciliation respects live locks.
    let live_busy_lock = fixture
        .store
        .try_lock_thread_prompt(BUSY_THREAD)
        .unwrap()
        .expect("live prompt lock");

    // PROD runs periodic tick (NO restart!).
    let report = prod.tick(t0 + 20);
    assert_eq!(report.failed, 3, "{report:?}");

    // All 3 occurrences settled in schedules.json.
    for id in [&del_id, &con_id, &busy_sched_id] {
        assert_eq!(
            prod.store().get(id).unwrap().unwrap().run_history[0].status,
            OccurrenceStatus::Failed
        );
    }

    // Abandoned Working delegates (root + failover) reconciled to Failed immediately!
    assert_eq!(fixture.store.get_delegate(&root_id).unwrap().state, DelegateState::Failed);
    assert_eq!(fixture.store.get_delegate(&failover_id).unwrap().state, DelegateState::Failed);

    // Abandoned Running thread record on THREAD reconciled to Interrupted with continuation!
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages.len(), 2);

    // Live-locked BUSY_THREAD was NOT touched!
    assert_eq!(fixture.store.get_thread(BUSY_THREAD).unwrap().messages.len(), 1);
    drop(live_busy_lock);
    assert_eq!(prod.tick(t0 + 21).failed, 0);
    let record = fixture.store.recorded_run(BUSY_THREAD).unwrap().unwrap();
    assert_eq!(record.runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.store.get_thread(BUSY_THREAD).unwrap().messages.len(), 2);
}

#[test]
fn periodic_recovery_uses_claim_target_after_schedule_edit() {
    use crate::schedules::{ExecutionMode, ScheduleAccess, UpdateScheduleRequest};

    let mut fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now);
    let access = ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
        .into_edit_only();
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "edit", ExecutionMode::Console, THREAD, now);
    dev.request_manual_run(&schedule.id, now + 1).unwrap();
    fixture.start();
    fixture.start_other_thread("replacement");
    let patch = UpdateScheduleRequest {
        target_thread_id: Some("replacement".into()),
        ..Default::default()
    };
    prod.store().update(&schedule.id, patch, now + 2).unwrap();
    drop(access);

    assert_eq!(prod.tick(now + 3).failed, 1);
    assert_eq!(fixture.store.get_thread("replacement").unwrap().messages.len(), 1);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    assert_eq!(fixture.thread().messages.len(), 2);
}

#[test]
fn periodic_recovery_discovers_deleted_schedule_after_owner_exits() {
    use crate::schedules::{ExecutionMode, ScheduleAccess};

    let mut fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now);
    let access = ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
        .into_edit_only();
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "delete", ExecutionMode::Delegate, THREAD, now);
    let run = dev.request_manual_run(&schedule.id, now + 1).unwrap();
    let root = crate::execution_journal::schedule_root(&run.run_history[0].occurrence_id);
    let cloud = format!("{root}-cloud-1");
    fixture.delegate(&root, None);
    fixture.delegate(&cloud, None);
    fixture.delegate("sched-unrelated", None);
    fixture.start();
    prod.store().delete(&schedule.id).unwrap();
    assert_eq!(prod.tick(now + 2).failed, 0);
    assert_eq!(fixture.store.get_delegate(&root).unwrap().state, DelegateState::Working);
    drop(access);

    assert_eq!(prod.tick(now + 3).failed, 0);
    for id in [&root, &cloud] {
        assert_eq!(fixture.store.get_delegate(id).unwrap().state, DelegateState::Failed);
    }
    assert_eq!(fixture.store.get_delegate("sched-unrelated").unwrap().state, DelegateState::Working);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Running);
    let marker = fixture.root.join("schedule-outputs").join(schedule.id).join("1.started");
    assert!(!marker.exists() && !marker.with_extension("claim").exists());
}

#[test]
fn periodic_recovery_retries_unreadable_record_after_settling_occurrence() {
    use crate::schedules::{ExecutionMode, ScheduleAccess};

    let mut fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now);
    let access = ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
        .into_edit_only();
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "retry", ExecutionMode::Console, THREAD, now);
    dev.request_manual_run(&schedule.id, now + 1).unwrap();
    fixture.start();
    drop(access);

    // A corrupt file left by an older binary blocks recovery until it is gone.
    fs::create_dir_all(&fixture.store.restart_runs_dir).unwrap();
    let path = fixture.store.restart_runs_dir.join(format!("{THREAD}.json"));
    fs::write(&path, b"{").unwrap();
    assert_eq!(prod.tick(now + 2).failed, 1);
    drop(primary);
    fixture.boot();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    assert_eq!(prod.tick(now + 2).failed, 0);
    fs::remove_file(&path).unwrap();
    assert_eq!(prod.tick(now + 3).failed, 0);
    assert_eq!(fixture.record().runs[0].status, RunStatus::Interrupted);
    let next_id = fixture.start();
    prod.tick(now + 4);
    let record = fixture.record();
    let latest = record.runs.last().unwrap();
    assert_eq!(latest.id, next_id);
    assert_eq!(latest.status, RunStatus::Running);
}

#[test]
fn periodic_recovery_retries_delegate_scan_after_settling_occurrence() {
    use crate::schedules::{ExecutionMode, ScheduleAccess};

    let fixture = Fixture::new();
    let now = fixture.now.timestamp_millis();
    let primary = ScheduleAccess::open(&fixture.root);
    let prod = primary.service().unwrap();
    prod.tick(now);
    let access = ScheduleAccess::open_with_dispatcher(&fixture.root, Box::new(NoopDurableExec))
        .into_edit_only();
    let dev = access.manual_run_service().unwrap();
    let schedule = make_test_schedule(dev.store(), "retry", ExecutionMode::Delegate, THREAD, now);
    let run = dev.request_manual_run(&schedule.id, now + 1).unwrap();
    let root = crate::execution_journal::schedule_root(&run.run_history[0].occurrence_id);
    fixture.delegate(&root, None);
    drop(access);

    let path = fixture.store.delegate_path(&root).unwrap();
    let saved = fs::read(&path).unwrap();
    fs::write(&path, b"{").unwrap();
    assert_eq!(prod.tick(now + 2).failed, 1);
    fs::write(&path, saved).unwrap();
    assert_eq!(prod.tick(now + 3).failed, 0);
    assert_eq!(fixture.store.get_delegate(&root).unwrap().state, DelegateState::Failed);
}
