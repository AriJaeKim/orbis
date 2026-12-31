//! Checks a delegate's reply against its `output_schema`, and asks once for a repair.
//!
//! [`StructuredSink`] sits in front of the normal completion sink. The runner calls it on the
//! run's monitor thread, so the run keeps its live lock while the repair is in progress. The
//! parent sees one terminal event, after the outcome is on disk.
#![forbid(unsafe_code)]

use super::cancel_watch::{CancelWatch, Stop};
use super::command::build_command_plan_with_effort;
use super::completion::truncate_at_char_boundary;
use super::outage_sink::MayRun;
use super::{
    AgentRunner, CompletionEvent, CompletionSink, LaunchGuard, OutputChunk, PermissionMode,
    RunRequest, RunnerPermit,
};
use crate::dispatch_eval::EffortLevel;
use crate::threads::structured_output::{StructuredRecord, StructuredStatus};
use crate::threads::{DelegateState, MAX_SUMMARY_BYTES, ThreadStore};
use crate::workspace_lease::{GLOBAL_COORDINATOR, ReservationKind, WorkspaceReservationGuard};
use fw_core::output_schema::{
    MAX_CORRECTIVE_ATTEMPTS, OutputSchema, build_correction_prompt, check_reply,
};
use sha2::{Digest, Sha256};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How often a running repair checks for a cancel, in milliseconds.
const CANCEL_POLL_MS: u64 = 50;

/// What a repair needs to start. Absent for providers that have no agent CLI.
pub(super) struct Corrector {
    pub(super) runner: Arc<dyn AgentRunner>,
    pub(super) request: RunRequest,
    pub(super) effort: Option<EffortLevel>,
    pub(super) may_run: MayRun,
}

struct Held {
    permit: RunnerPermit,
    /// Dropped only after the repair's own lease exists.
    _workspace: Option<WorkspaceReservationGuard<'static>>,
}

pub(super) struct StructuredSink {
    inner: Arc<dyn CompletionSink>,
    store: Arc<Mutex<ThreadStore>>,
    watch: CancelWatch,
    schema: OutputSchema,
    corrector: Option<Corrector>,
    /// Start of the run being checked. An outage replay starts it again.
    started: Mutex<Instant>,
    held: Mutex<Option<Held>>,
}

/// How the repair ended.
enum Repair {
    Reply(Option<String>),
    /// `cancel_delegate` took the run over and sends its terminal event.
    CancelOwned,
    /// A cancel was recorded before the repair could be signalled.
    Cancelled(String),
    Skipped(&'static str),
}

impl StructuredSink {
    pub(super) fn new(
        inner: Arc<dyn CompletionSink>,
        store: Arc<Mutex<ThreadStore>>,
        watch: CancelWatch,
        schema: OutputSchema,
        corrector: Option<Corrector>,
    ) -> Self {
        Self {
            inner,
            store,
            watch,
            schema,
            corrector,
            started: Mutex::new(Instant::now()),
            held: Mutex::new(None),
        }
    }

    fn save(&self, id: &str, record: &StructuredRecord) -> bool {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner).clone();
        store.write_structured(id, record)
            .inspect_err(|err| eprintln!("structured output of {id} not saved: {err}"))
            .is_ok()
    }

    fn repair(&self, id: &str, reply: &str, record: &mut StructuredRecord) -> Repair {
        let Some(corrector) = &self.corrector else {
            return Repair::Skipped("no read-only repair is available for this provider");
        };
        let request = RunRequest {
            run_id: correction_key(id),
            prompt: build_correction_prompt(&self.schema, reply, &record.errors),
            permission_mode: PermissionMode::ReadOnly,
            ..corrector.request.clone()
        };
        let Ok(plan) = build_command_plan_with_effort(&request, corrector.effort) else {
            return Repair::Skipped("no read-only repair is available for this provider");
        };
        if !(corrector.may_run)(&request) {
            return Repair::Skipped("a repair is no longer allowed");
        }
        let deadline = match corrector.runner.run_timeout() {
            None => None,
            Some(limit) => match limit.checked_sub(
                self.started.lock().unwrap_or_else(PoisonError::into_inner).elapsed(),
            ) {
                Some(left) if !left.is_zero() => Some(Instant::now() + left),
                _ => return Repair::Skipped("no time was left for a repair"),
            },
        };
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner).take();
        let (permit, workspace) = match held {
            Some(held) => (held.permit, held._workspace),
            None => match corrector.runner.reserve_capacity() {
                Ok(permit) => (permit, None),
                Err(_) => return Repair::Skipped("no runner slot was free for a repair"),
            },
        };

        // Charged before launch, so a crash can never buy a second repair.
        record.status = StructuredStatus::Correcting;
        record.attempts += MAX_CORRECTIVE_ATTEMPTS;
        if !self.save(id, record) {
            record.attempts -= MAX_CORRECTIVE_ATTEMPTS;
            return Repair::Skipped("the repair could not be recorded");
        }

        let flag = match self.watch.begin(id) {
            Ok(flag) => flag,
            Err(Stop::Owned) => return Repair::CancelOwned,
            Err(Stop::Recorded(reason)) => return Repair::Cancelled(reason),
        };
        let (reply, rx) = mpsc::sync_channel(1);
        let sink = Arc::new(ReplySink { inner: self.inner.clone(), id: id.to_owned(), reply });
        let runner = &corrector.runner;
        if let Err(err) = runner.start_reserved(&request, &plan, sink, permit) {
            eprintln!("structured output repair of {id} did not start: {err}");
            return self.settle(id, Repair::Skipped("the repair could not start"));
        }
        drop(workspace);
        let outcome = loop {
            match rx.recv_timeout(Duration::from_millis(CANCEL_POLL_MS)) {
                Ok(reply) => break Repair::Reply(reply),
                Err(RecvTimeoutError::Disconnected) => break Repair::Reply(None),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let expired = deadline.is_some_and(|at| Instant::now() >= at);
            if expired || flag.load(Ordering::Acquire) {
                let _ = runner.cancel(&request.run_id);
                break Repair::Skipped("the repair ran out of time");
            }
        };
        self.settle(id, outcome)
    }

    /// A cancel that removed the flag owns the terminal event, whatever the repair returned.
    fn settle(&self, id: &str, outcome: Repair) -> Repair {
        if self.watch.end(id) { outcome } else { Repair::CancelOwned }
    }

    /// `false` when a cancel owns the terminal event.
    fn check(&self, event: &mut CompletionEvent, reply: &mut Option<String>) -> bool {
        let mut record = StructuredRecord::pending(&self.schema);
        let text = match reply.as_deref() {
            Some(text) if event.state == DelegateState::Completed => {
                crate::harness_api::redact_text(text)
            }
            _ => {
                record.status = StructuredStatus::NotValidated;
                self.save(&event.run_id, &record);
                return true;
            }
        };
        match check_reply(&self.schema, &text) {
            Ok(value) => {
                record.status = StructuredStatus::Valid;
                record.value = Some(value);
            }
            Err(errors) => {
                record.errors = errors;
                match self.repair(&event.run_id, &text, &mut record) {
                    Repair::CancelOwned => {
                        record.status = StructuredStatus::NotValidated;
                        self.save(&event.run_id, &record);
                        return false;
                    }
                    Repair::Cancelled(reason) => {
                        record.status = StructuredStatus::NotValidated;
                        event.state = DelegateState::Cancelled;
                        event.summary = Some(reason);
                        *reply = None;
                    }
                    Repair::Skipped(why) => {
                        eprintln!("structured output of {}: {why}", event.run_id);
                        record.status = StructuredStatus::Invalid;
                    }
                    Repair::Reply(second) => match second
                        .map(|text| crate::harness_api::redact_text(&text))
                        .ok_or_else(|| vec!["$: the repair returned no reply".to_owned()])
                        .and_then(|text| check_reply(&self.schema, &text))
                    {
                        Ok(value) => {
                            let text = value.to_string();
                            event.summary = Some(
                                truncate_at_char_boundary(&text, MAX_SUMMARY_BYTES).0.to_owned(),
                            );
                            *reply = Some(text);
                            record.status = StructuredStatus::Valid;
                            record.errors.clear();
                            record.value = Some(value);
                        }
                        // The original reply stands, with the errors of the last attempt.
                        Err(errors) => {
                            record.status = StructuredStatus::Invalid;
                            record.errors = errors;
                        }
                    },
                }
            }
        }
        self.save(&event.run_id, &record);
        true
    }
}

impl CompletionSink for StructuredSink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn successful_state(&self, provider: &str, output: &str) -> DelegateState {
        self.inner.successful_state(provider, output)
    }

    fn intentional_exits_enabled(&self) -> bool {
        self.inner.intentional_exits_enabled()
    }

    fn launch_guard(&self, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.launch_guard(request)
    }

    fn relaunch_guard(&self, id: &str, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.relaunch_guard(id, request)
    }

    fn worker_launching(&self, id: &str) -> std::io::Result<()> {
        *self.started.lock().unwrap_or_else(PoisonError::into_inner) = Instant::now();
        self.inner.worker_launching(id)
    }

    fn worker_started(&self, id: &str, pid: u32) -> std::io::Result<()> {
        self.inner.worker_started(id, pid)
    }

    fn emit_with_reply(&self, mut event: CompletionEvent, reply: Option<&str>) {
        let mut reply = reply.map(str::to_owned);
        let ours = self.check(&mut event, &mut reply);
        // Free the slot before delivery: a wake may start more work.
        drop(self.held.lock().unwrap_or_else(PoisonError::into_inner).take());
        if ours {
            self.inner.emit_with_reply(event, reply.as_deref());
        }
    }

    fn wants_full_reply(&self) -> bool {
        true
    }

    fn keep_slot(&self, permit: RunnerPermit) {
        let workspace = self.corrector.as_ref()
            .and_then(|corrector| corrector.request.worktree.as_deref())
            .map(|cwd| GLOBAL_COORDINATOR.reserve(cwd, ReservationKind::Delegate));
        *self.held.lock().unwrap_or_else(PoisonError::into_inner) =
            Some(Held { permit, _workspace: workspace });
    }

    fn emit_output(&self, event: OutputChunk) {
        self.inner.emit_output(event);
    }
}

/// The repair's process key. A hash, so it stays within the id length limit.
pub(super) fn correction_key(id: &str) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let hex: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    format!("correction-{hex}")
}

/// Hands the repair's reply back to the waiting sink. It never reaches the parent directly.
struct ReplySink {
    inner: Arc<dyn CompletionSink>,
    id: String,
    reply: SyncSender<Option<String>>,
}

impl CompletionSink for ReplySink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn launch_guard(&self, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.relaunch_guard(&self.id, request)
    }

    fn successful_state(&self, _provider: &str, _output: &str) -> DelegateState {
        DelegateState::Completed
    }

    fn wants_full_reply(&self) -> bool {
        true
    }

    fn emit_with_reply(&self, _event: CompletionEvent, reply: Option<&str>) {
        let _ = self.reply.try_send(reply.map(str::to_owned));
    }
}
