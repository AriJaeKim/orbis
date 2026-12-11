//! Restart continuation decisions: after a daemon restart, which interrupted runs resume and
//! which are marked failed, with crash-loop protection.
//!
//! Portions derived from pingdotgg/t3code (MIT License, Copyright (c) 2026 T3 Tools Inc.).
//! The restart limit is also inspired by earendil-works/pi (MIT License, see NOTICE).
//!
//! This is the pure decision core of t3code's `orchestration-v2/RestartContinuation.ts`. It does
//! no I/O: callers gather a [`RestartInput`] snapshot for one thread and act on the returned
//! [`Decision`].
//!
//! Guarantees:
//! * A run that keeps crashing the daemon is retried at most [`DEFAULT_MAX_CONSECUTIVE_RESTARTS`]
//!   times within [`CRASH_LOOP_WINDOW_SECS`]; at the cap it is marked failed.
//! * Stale crash records cannot wake settled, archived, deleted or snoozed threads, and a settled
//!   run (completed or waiting) only continues when live evidence shows open awaited work.
//! * A delegated child run resumes in its own thread under identifiers keyed by its own run id,
//!   so it never collides with parent state; a stop from the user or the parent task wins.
#![forbid(unsafe_code)]

/// Maximum consecutive restart continuations of one run chain before giving up.
pub const DEFAULT_MAX_CONSECUTIVE_RESTARTS: u32 = 3;
/// Only continuations requested within this many seconds count toward the chain cap.
pub const CRASH_LOOP_WINDOW_SECS: i64 = 300;
const MS_PER_SECOND: i64 = 1_000;
pub(crate) const CRASH_LOOP_WINDOW_MS: i64 = CRASH_LOOP_WINDOW_SECS * MS_PER_SECOND;
/// Prefix of the deterministic message id used for a continuation prompt.
pub const CONTINUATION_MESSAGE_PREFIX: &str = "message:restart-continuation:";
/// Prefix of the deterministic command id used for a continuation dispatch.
pub const CONTINUATION_COMMAND_PREFIX: &str = "command:restart-continuation:";

use serde::{Deserialize, Serialize};

/// Lifecycle status of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunStatus {
    Queued,
    Starting,
    Running,
    Waiting,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

/// Status of a provider turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TurnStatus {
    Running,
    Completed,
    Failed,
    Interrupted,
}

/// One run of a thread.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub status: RunStatus,
    pub requested_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    /// Set when this run is itself a restart continuation of an earlier run.
    pub restart_continuation_of: Option<String>,
    /// False for a run cancelled before it ever started.
    pub started: bool,
    /// Latest provider turn of this run's active attempt, if any.
    pub latest_turn: Option<TurnStatus>,
}

/// Parent link of a delegated child thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentLink {
    pub parent_thread_id: String,
    /// The delegated task still owns this child's run (active, no result yet).
    pub task_active: bool,
    /// The parent asked the delegated task's run to stop.
    pub parent_stop_requested: bool,
}

/// Thread-level state that can veto a continuation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadState {
    pub id: String,
    pub archived: bool,
    pub deleted: bool,
    pub settled_override: bool,
    pub snoozed_until_ms: Option<i64>,
    /// Present for a delegated child (subagent) thread.
    pub parent: Option<ParentLink>,
}

/// Live evidence gathered from the provider records for the latest run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveEvidence {
    /// A durable, thread-owned checkpoint is available for manual continuation.
    /// This permits recording a continuation without reconnecting to a provider.
    pub recorded_checkpoint: bool,
    /// Thread and run agree on the provider instance.
    pub provider_instance_matches: bool,
    /// A strong native thread reference owned by this thread (not a node) exists and is open.
    pub provider_thread_resumable: bool,
    /// The provider thread is active (required for an unsettled running run).
    pub provider_thread_active: bool,
    /// The provider session exists and matches the run's instance and driver.
    pub session_present: bool,
    /// The session is stopped or errored.
    pub session_dead: bool,
    /// A provider turn for the run's active attempt is still running.
    pub live_turn_running: bool,
    /// Settled run has open awaited work (delegations or background tasks).
    pub open_awaited_work: bool,
    /// A request needing a human answer is pending or cannot be resumed.
    pub waiting_request: bool,
    /// A pending, or just-cancelled-with-the-run, secret request exists.
    pub blocking_secret_request: bool,
}

/// A stop the user issued for the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StopEvidence {
    pub user_interrupt_completed: bool,
}

/// Everything needed to decide for one thread.
#[derive(Clone, Debug)]
pub struct RestartInput {
    pub thread: ThreadState,
    /// All runs of the thread.
    pub runs: Vec<RunRecord>,
    pub live: LiveEvidence,
    pub stop: StopEvidence,
    /// The continuation message for the chosen run already exists.
    pub continuation_already_sent: bool,
    /// The source run was a native maintenance command (never replayed).
    pub source_is_maintenance_command: bool,
    /// Process-loss count reported by the caller, when it tracks one.
    pub process_loss_count: Option<u32>,
}

/// Why a thread is left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    NoRun,
    NotInterrupted,
    Blocked,
    AlreadyContinued,
    SupersededByLaterRun,
    MaintenanceCommand,
    InstanceMismatch,
}

/// Why an interrupted run is marked failed instead of resumed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FailReason {
    /// The run kept crashing the daemon; the retry cap is reached.
    CrashLoopHalted,
    /// The user, or the parent that delegated the task, stopped the run.
    StopRequested,
    /// No live turn or resumable provider thread to continue.
    NotResumable,
}

/// A planned continuation, keyed by the source run so it is idempotent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuationPlan {
    /// Thread the continuation runs in; a delegated child resumes in its own thread.
    pub thread_id: String,
    pub source_run_id: String,
    pub message_id: String,
    pub command_id: String,
    /// The run had already settled; only a background-work note is sent.
    pub settled: bool,
}

/// Outcome of the restart decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Resume(ContinuationPlan),
    MarkFailed { run_id: String, reason: FailReason },
    Skip(SkipReason),
}

/// True when `candidate` ran after `earlier` (request time, then id as a tie-break).
fn ran_after(candidate: &RunRecord, earlier: &RunRecord) -> bool {
    (candidate.requested_at_ms, &candidate.id) > (earlier.requested_at_ms, &earlier.id)
}

fn never_started(run: &RunRecord) -> bool {
    run.status == RunStatus::Cancelled && !run.started
}

/// The latest run that actually started.
pub fn latest_run(runs: &[RunRecord]) -> Option<&RunRecord> {
    runs.iter()
        .filter(|run| run.status != RunStatus::Queued && !never_started(run))
        .fold(None, |latest, candidate| match latest {
            Some(current) if !ran_after(candidate, current) => Some(current),
            _ => Some(candidate),
        })
}

/// Thread or run state that forbids waking the run.
pub fn continuation_blocked(
    thread: &ThreadState,
    live: &LiveEvidence,
    source: &RunRecord,
    now_ms: i64,
    settled: bool,
) -> bool {
    if thread.archived
        || thread.deleted
        || thread.settled_override
        || thread.snoozed_until_ms.is_some_and(|until| until > now_ms)
    {
        return true;
    }
    let turn_finished = matches!(
        source.latest_turn,
        Some(TurnStatus::Completed | TurnStatus::Failed | TurnStatus::Interrupted)
    );
    (!settled && turn_finished) || live.waiting_request || live.blocking_secret_request
}

/// Number of consecutive continuations behind `source` inside the loop window.
pub fn continuation_chain_length(runs: &[RunRecord], source: &RunRecord) -> u32 {
    let window_start = source
        .completed_at_ms
        .unwrap_or(source.requested_at_ms)
        .saturating_sub(CRASH_LOOP_WINDOW_MS);
    let mut length = 0;
    let mut cursor = Some(source);
    while let Some(run) = cursor {
        let Some(previous) = run.restart_continuation_of.as_deref() else {
            break;
        };
        if length >= DEFAULT_MAX_CONSECUTIVE_RESTARTS || run.requested_at_ms < window_start {
            break;
        }
        length += 1;
        cursor = runs.iter().find(|candidate| candidate.id == previous);
    }
    length
}

/// Whether the chain (or the caller's process-loss count) has hit the crash-loop cap.
pub fn crash_loop_capped(chain_length: u32, process_loss_count: Option<u32>) -> bool {
    match process_loss_count {
        None => chain_length >= DEFAULT_MAX_CONSECUTIVE_RESTARTS,
        Some(count) => count > DEFAULT_MAX_CONSECUTIVE_RESTARTS,
    }
}

fn run_is_resumable(
    live: &LiveEvidence,
    source: &RunRecord,
    prepared: bool,
    settled: bool,
) -> bool {
    if live.recorded_checkpoint && !settled {
        return true;
    }
    let live_turn_required = !prepared && !settled;
    if !live.provider_instance_matches
        || !live.provider_thread_resumable
        || !live.session_present
        || (live_turn_required && !live.provider_thread_active)
        || (!prepared && live.session_dead)
    {
        return false;
    }
    if settled {
        return live.open_awaited_work;
    }
    !live_turn_required
        || (live.live_turn_running && source.latest_turn.is_none_or(|t| t == TurnStatus::Running))
}

/// Decide what to do with a thread after a daemon restart.
pub fn decide(input: &RestartInput, now_ms: i64) -> Decision {
    let Some(source) = latest_run(&input.runs) else {
        return Decision::Skip(SkipReason::NoRun);
    };
    let prepared = source.status == RunStatus::Starting && source.restart_continuation_of.is_some();
    let settled = matches!(source.status, RunStatus::Completed | RunStatus::Waiting);
    if !matches!(source.status, RunStatus::Running | RunStatus::Interrupted) && !prepared && !settled {
        return Decision::Skip(SkipReason::NotInterrupted);
    }
    if continuation_blocked(&input.thread, &input.live, source, now_ms, settled) {
        return Decision::Skip(SkipReason::Blocked);
    }
    if input.continuation_already_sent {
        return Decision::Skip(SkipReason::AlreadyContinued);
    }
    if input.runs.iter().any(|run| {
        run.id != source.id
            && run.status != RunStatus::Queued
            && !never_started(run)
            && ran_after(run, source)
    }) {
        return Decision::Skip(SkipReason::SupersededByLaterRun);
    }
    if !input.live.provider_instance_matches {
        return Decision::Skip(SkipReason::InstanceMismatch);
    }
    if !run_is_resumable(&input.live, source, prepared, settled) {
        // A settled run without open work is simply left alone; an unsettled one lost its turn.
        return if settled {
            Decision::Skip(SkipReason::NotInterrupted)
        } else {
            Decision::MarkFailed {
                run_id: source.id.clone(),
                reason: FailReason::NotResumable,
            }
        };
    }
    let chain = continuation_chain_length(&input.runs, source);
    if crash_loop_capped(chain, input.process_loss_count) {
        return Decision::MarkFailed {
            run_id: source.id.clone(),
            reason: FailReason::CrashLoopHalted,
        };
    }
    let parent_stop = input
        .thread
        .parent
        .as_ref()
        .is_some_and(|parent| parent.task_active && parent.parent_stop_requested);
    if input.stop.user_interrupt_completed || parent_stop {
        return Decision::MarkFailed {
            run_id: source.id.clone(),
            reason: FailReason::StopRequested,
        };
    }
    if input.source_is_maintenance_command {
        return Decision::Skip(SkipReason::MaintenanceCommand);
    }
    Decision::Resume(ContinuationPlan {
        thread_id: input.thread.id.clone(),
        source_run_id: source.id.clone(),
        message_id: format!("{CONTINUATION_MESSAGE_PREFIX}{}", source.id),
        command_id: format!("{CONTINUATION_COMMAND_PREFIX}{}", source.id),
        settled,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 10_000_000;

    fn run(id: &str, status: RunStatus, at: i64) -> RunRecord {
        RunRecord {
            id: id.into(),
            status,
            requested_at_ms: at,
            completed_at_ms: None,
            restart_continuation_of: None,
            started: true,
            latest_turn: Some(TurnStatus::Running),
        }
    }

    fn live() -> LiveEvidence {
        LiveEvidence {
            provider_instance_matches: true,
            provider_thread_resumable: true,
            provider_thread_active: true,
            session_present: true,
            live_turn_running: true,
            ..LiveEvidence::default()
        }
    }

    fn input(runs: Vec<RunRecord>) -> RestartInput {
        RestartInput {
            thread: ThreadState {
                id: "t1".into(),
                ..ThreadState::default()
            },
            runs,
            live: live(),
            stop: StopEvidence::default(),
            continuation_already_sent: false,
            source_is_maintenance_command: false,
            process_loss_count: None,
        }
    }

    fn chain(count: u32) -> Vec<RunRecord> {
        let mut runs = vec![run("r0", RunStatus::Running, NOW - 1_000)];
        for index in 1..=count {
            let mut next = run(
                &format!("r{index}"),
                RunStatus::Running,
                NOW - 1_000 + i64::from(index),
            );
            next.restart_continuation_of = Some(format!("r{}", index - 1));
            runs.push(next);
        }
        runs
    }

    #[test]
    fn running_run_resumes_with_deterministic_ids() {
        let decision = decide(&input(vec![run("r1", RunStatus::Running, NOW)]), NOW);
        assert_eq!(
            decision,
            Decision::Resume(ContinuationPlan {
                thread_id: "t1".into(),
                source_run_id: "r1".into(),
                message_id: "message:restart-continuation:r1".into(),
                command_id: "command:restart-continuation:r1".into(),
                settled: false,
            })
        );
    }

    #[test]
    fn already_continued_is_idempotent() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.continuation_already_sent = true;
        assert_eq!(
            decide(&i, NOW),
            Decision::Skip(SkipReason::AlreadyContinued)
        );
    }

    #[test]
    fn lost_live_turn_marks_failed() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.live.live_turn_running = false;
        assert_eq!(
            decide(&i, NOW),
            Decision::MarkFailed {
                run_id: "r1".into(),
                reason: FailReason::NotResumable
            }
        );
    }

    #[test]
    fn crash_loop_cap_refuses_at_chain_limit() {
        let below = input(chain(DEFAULT_MAX_CONSECUTIVE_RESTARTS - 1));
        assert!(matches!(decide(&below, NOW), Decision::Resume(_)));
        let at_cap = input(chain(DEFAULT_MAX_CONSECUTIVE_RESTARTS));
        assert_eq!(
            decide(&at_cap, NOW),
            Decision::MarkFailed {
                run_id: "r3".into(),
                reason: FailReason::CrashLoopHalted
            }
        );
    }

    #[test]
    fn chain_outside_window_does_not_count() {
        let mut runs = chain(DEFAULT_MAX_CONSECUTIVE_RESTARTS);
        let last = runs.len() - 1;
        for r in &mut runs[..last] {
            r.requested_at_ms -= CRASH_LOOP_WINDOW_MS * 2;
        }
        let source = runs.last().cloned().unwrap();
        assert_eq!(continuation_chain_length(&runs, &source), 1);
    }

    #[test]
    fn restart_limit_counts_the_exact_window_boundary() {
        let mut runs = chain(DEFAULT_MAX_CONSECUTIVE_RESTARTS);
        runs.last_mut().unwrap().completed_at_ms = Some(NOW);
        runs[1].requested_at_ms = NOW - CRASH_LOOP_WINDOW_MS;
        assert!(matches!(
            decide(&input(runs.clone()), NOW),
            Decision::MarkFailed {
                reason: FailReason::CrashLoopHalted,
                ..
            }
        ));
        runs[1].requested_at_ms -= 1;
        assert!(matches!(decide(&input(runs), NOW), Decision::Resume(_)));
    }

    #[test]
    fn process_loss_count_overrides_chain() {
        assert!(!crash_loop_capped(
            0,
            Some(DEFAULT_MAX_CONSECUTIVE_RESTARTS)
        ));
        assert!(crash_loop_capped(
            0,
            Some(DEFAULT_MAX_CONSECUTIVE_RESTARTS + 1)
        ));
        assert!(crash_loop_capped(DEFAULT_MAX_CONSECUTIVE_RESTARTS, None));
        assert!(!crash_loop_capped(
            DEFAULT_MAX_CONSECUTIVE_RESTARTS,
            Some(1)
        ));
    }

    #[test]
    fn stale_crash_record_cannot_wake_settled_thread() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.thread.settled_override = true;
        assert_eq!(decide(&i, NOW), Decision::Skip(SkipReason::Blocked));
        for mutate in [
            (|t: &mut ThreadState| t.archived = true) as fn(&mut ThreadState),
            |t| t.deleted = true,
            |t| t.snoozed_until_ms = Some(NOW + 1),
        ] {
            let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
            mutate(&mut i.thread);
            assert_eq!(decide(&i, NOW), Decision::Skip(SkipReason::Blocked));
        }
        let mut expired = input(vec![run("r1", RunStatus::Running, NOW)]);
        expired.thread.snoozed_until_ms = Some(NOW - 1);
        assert!(matches!(decide(&expired, NOW), Decision::Resume(_)));
    }

    #[test]
    fn finished_turn_on_running_run_is_blocked() {
        let mut r = run("r1", RunStatus::Running, NOW);
        r.latest_turn = Some(TurnStatus::Completed);
        assert_eq!(
            decide(&input(vec![r]), NOW),
            Decision::Skip(SkipReason::Blocked)
        );
    }

    #[test]
    fn settled_run_needs_open_awaited_work() {
        let mut r = run("r1", RunStatus::Completed, NOW);
        r.latest_turn = Some(TurnStatus::Completed);
        let mut i = input(vec![r]);
        i.live.session_dead = true;
        assert_eq!(decide(&i, NOW), Decision::Skip(SkipReason::NotInterrupted));
        i.live.open_awaited_work = true;
        i.live.session_dead = false;
        match decide(&i, NOW) {
            Decision::Resume(plan) => assert!(plan.settled),
            other => panic!("expected resume, got {other:?}"),
        }
    }

    #[test]
    fn pending_requests_and_secrets_block() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.live.waiting_request = true;
        assert_eq!(decide(&i, NOW), Decision::Skip(SkipReason::Blocked));
        i.live.waiting_request = false;
        i.live.blocking_secret_request = true;
        assert_eq!(decide(&i, NOW), Decision::Skip(SkipReason::Blocked));
    }

    #[test]
    fn later_run_supersedes_and_queued_or_never_started_ignored() {
        let mut never = run("r3", RunStatus::Cancelled, NOW + 10);
        never.started = false;
        let queued = run("r4", RunStatus::Queued, NOW + 20);
        let i = input(vec![run("r1", RunStatus::Running, NOW), never, queued]);
        assert!(matches!(decide(&i, NOW), Decision::Resume(p) if p.source_run_id == "r1"));
        let later = run("r2", RunStatus::Failed, NOW + 5);
        // r2 is the latest run and is not interrupted, so r1 is not the source.
        assert_eq!(
            decide(&input(vec![run("r1", RunStatus::Running, NOW), later]), NOW),
            Decision::Skip(SkipReason::NotInterrupted)
        );
    }

    #[test]
    fn prepared_continuation_resumes_without_live_turn() {
        let mut r = run("r2", RunStatus::Starting, NOW);
        r.restart_continuation_of = Some("r1".into());
        r.latest_turn = None;
        let mut i = input(vec![run("r1", RunStatus::Failed, NOW - 10), r]);
        i.live.live_turn_running = false;
        i.live.provider_thread_active = false;
        i.live.session_dead = true;
        assert!(matches!(decide(&i, NOW), Decision::Resume(p) if p.source_run_id == "r2"));
    }

    #[test]
    fn instance_mismatch_is_skipped() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.live.provider_instance_matches = false;
        assert_eq!(
            decide(&i, NOW),
            Decision::Skip(SkipReason::InstanceMismatch)
        );
    }

    #[test]
    fn user_stop_and_maintenance_command_do_not_resume() {
        let mut i = input(vec![run("r1", RunStatus::Running, NOW)]);
        i.stop.user_interrupt_completed = true;
        assert_eq!(
            decide(&i, NOW),
            Decision::MarkFailed {
                run_id: "r1".into(),
                reason: FailReason::StopRequested
            }
        );
        let mut m = input(vec![run("r1", RunStatus::Running, NOW)]);
        m.source_is_maintenance_command = true;
        assert_eq!(
            decide(&m, NOW),
            Decision::Skip(SkipReason::MaintenanceCommand)
        );
    }

    fn child(parent_stop: bool, task_active: bool) -> RestartInput {
        let mut i = input(vec![run("child-run", RunStatus::Running, NOW)]);
        i.thread.id = "child-thread".into();
        i.thread.parent = Some(ParentLink {
            parent_thread_id: "parent-thread".into(),
            task_active,
            parent_stop_requested: parent_stop,
        });
        i
    }

    #[test]
    fn delegated_child_resumes_in_its_own_thread() {
        match decide(&child(false, true), NOW) {
            Decision::Resume(plan) => {
                assert_eq!(plan.thread_id, "child-thread");
                assert_ne!(plan.thread_id, "parent-thread");
                assert_eq!(plan.message_id, "message:restart-continuation:child-run");
            }
            other => panic!("expected resume, got {other:?}"),
        }
    }

    #[test]
    fn parent_stop_fails_child_only_while_task_active() {
        assert_eq!(
            decide(&child(true, true), NOW),
            Decision::MarkFailed {
                run_id: "child-run".into(),
                reason: FailReason::StopRequested
            }
        );
        // A settled task no longer owns later work in the child thread.
        assert!(matches!(
            decide(&child(true, false), NOW),
            Decision::Resume(_)
        ));
    }

    #[test]
    fn child_and_parent_continuation_ids_do_not_collide() {
        let parent = decide(
            &input(vec![run("parent-run", RunStatus::Running, NOW)]),
            NOW,
        );
        let kid = decide(&child(false, true), NOW);
        match (parent, kid) {
            (Decision::Resume(a), Decision::Resume(b)) => {
                assert_ne!(a.message_id, b.message_id);
                assert_ne!(a.command_id, b.command_id);
            }
            other => panic!("expected two resumes, got {other:?}"),
        }
    }

    #[test]
    fn empty_thread_has_no_run() {
        assert_eq!(
            decide(&input(vec![]), NOW),
            Decision::Skip(SkipReason::NoRun)
        );
    }
}
