//! Runs a delegate again after its provider was down, within the shared outage budget.
//!
//! [`OutageSink`] is the outermost completion sink. The runner calls it on the run's monitor
//! thread, so the run keeps its live lock while it waits. The parent sees one terminal event.
//! Only a run that did nothing before the outage is started again.
#![forbid(unsafe_code)]

use super::cancel_watch::{CancelWatch, Stop, wait_while};
use super::{
    AgentRunner, CommandPlan, CompletionEvent, CompletionSink, LaunchGuard, OutputChunk,
    RunRequest, RunnerPermit,
};
use crate::provider_outage::{Outage, Owner, ProviderOutages, route_key};
use crate::provider_outage_budget::{Admission, DELEGATE_OUTAGE_MAX_WAIT_MS};
use crate::threads::DelegateState;
use crate::web_host_routes::{CliExit, PromptError, cli_exit_failure};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How often a running replay checks for a cancel.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// Wait before asking again for a runner slot, in milliseconds.
const CAPACITY_RETRY_MS: i64 = 2_000;

/// Whether the parent and the managed policy still allow a run like this one.
pub(super) type MayRun = Arc<dyn Fn(&RunRequest) -> bool + Send + Sync>;

/// `Some` when the provider was down before the CLI produced any output.
/// The inner value is the wait the provider asked for, in milliseconds.
pub(crate) fn replayable_outage(
    program: &'static str,
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
) -> Option<Option<i64>> {
    match cli_exit_failure(program, code, stderr.as_bytes(), stdout.as_bytes()) {
        PromptError::ProviderOutage(receipt) => CliExit::parse(&receipt)
            .filter(CliExit::replay_safe_outage)
            .map(|exit| exit.retry_after_ms),
        _ => None,
    }
}

pub(super) struct Replay {
    pub(super) runner: Arc<dyn AgentRunner>,
    pub(super) request: RunRequest,
    pub(super) plan: CommandPlan,
    pub(super) may_run: MayRun,
}

pub(super) struct OutageSink {
    inner: Arc<dyn CompletionSink>,
    watch: CancelWatch,
    outages: Arc<ProviderOutages>,
    replay: Replay,
    route: String,
    outage: Mutex<Option<Option<i64>>>,
}

type Ending = (CompletionEvent, Option<String>);

impl OutageSink {
    pub(super) fn new(
        inner: Arc<dyn CompletionSink>,
        watch: CancelWatch,
        outages: Arc<ProviderOutages>,
        replay: Replay,
    ) -> Self {
        let route = route_key(replay.request.provider.as_str(), &replay.request.model);
        Self { inner, watch, outages, replay, route, outage: Mutex::default() }
    }

    fn recover(&self, mut event: CompletionEvent, retry_after_ms: Option<i64>) {
        let id = event.run_id.clone();
        let flag = match self.watch.begin(&id) {
            Ok(flag) => flag,
            Err(Stop::Owned) => return,
            Err(Stop::Recorded(reason)) => {
                event.state = DelegateState::Cancelled;
                event.summary = Some(reason);
                return self.inner.emit(event);
            }
        };
        let mut last = (event, None);
        self.retry(&id, &flag, retry_after_ms, &mut last);
        if self.watch.end(&id) {
            self.inner.emit_with_reply(last.0, last.1.as_deref());
        } else {
            self.outages.clear_owner(Owner::Delegate(&id));
        }
    }

    /// Leaves the ending to report in `last`.
    fn retry(&self, id: &str, flag: &AtomicBool, mut retry_after_ms: Option<i64>, last: &mut Ending) {
        let scope_id = format!("delegate:{id}");
        let owner = Owner::Delegate(id);
        for attempt in 1_u32.. {
            let charged = self.outages.failed(
                Outage {
                    scope_id: &scope_id,
                    owner,
                    route: &self.route,
                    retry_after_ms,
                    max_wait_ms: DELEGATE_OUTAGE_MAX_WAIT_MS,
                },
                self.outages.now(),
            );
            if charged.is_none() {
                return;
            }
            let Some(permit) = self.wait_for_turn(&scope_id, flag) else {
                // Nothing waits any more, so a restart must not show this budget as pending.
                return self.outages.park(&scope_id, self.outages.now());
            };
            let Some((ending, outage)) = self.run_again(id, attempt, flag, permit) else {
                self.outages.release_probe(&self.route);
                return self.outages.park(&scope_id, self.outages.now());
            };
            let state = ending.0.state;
            *last = ending;
            match outage.filter(|_| state == DelegateState::Failed) {
                Some(wait) => retry_after_ms = wait,
                None if state.has_reply() => {
                    return self.outages.succeeded(Some(&self.route), Some(owner));
                }
                None => {
                    self.outages.release_probe(&self.route);
                    return self.outages.clear_owner(owner);
                }
            }
        }
    }

    /// `None` when cancelled, no longer allowed, out of time, or the daemon is stopping.
    fn wait_for_turn(&self, scope_id: &str, flag: &AtomicBool) -> Option<RunnerPermit> {
        let wait_until = |at: i64| wait_while(flag, || self.outages.now() < at);
        loop {
            match self.outages.admit(&self.route, scope_id, self.outages.now()) {
                Admission::Parked => return None,
                Admission::Wait(at) => {
                    if !wait_until(at) {
                        return None;
                    }
                }
                Admission::Allow if !(self.replay.may_run)(&self.replay.request) => {
                    self.outages.release_probe(&self.route);
                    self.outages.park(scope_id, self.outages.now());
                    return None;
                }
                Admission::Allow => {
                    if let Ok(permit) = self.replay.runner.reserve_capacity() {
                        return Some(permit);
                    }
                    self.outages.release_probe(&self.route);
                    if !wait_until(self.outages.now() + CAPACITY_RETRY_MS) {
                        return None;
                    }
                }
            }
        }
    }

    /// `None` when the replay did not start or was cancelled.
    fn run_again(
        &self,
        id: &str,
        attempt: u32,
        flag: &AtomicBool,
        permit: RunnerPermit,
    ) -> Option<(Ending, Option<Option<i64>>)> {
        let request = RunRequest { run_id: replay_key(id, attempt), ..self.replay.request.clone() };
        let (ended, rx) = mpsc::sync_channel(1);
        let sink = Arc::new(ReplaySink {
            inner: self.inner.clone(),
            id: id.to_owned(),
            outage: Mutex::default(),
            ended,
        });
        let runner = &self.replay.runner;
        if let Err(err) = runner.start_reserved(&request, &self.replay.plan, sink, permit) {
            eprintln!("outage replay {attempt} of {id} did not start: {err}");
            return None;
        }
        loop {
            match rx.recv_timeout(CANCEL_POLL) {
                Ok(ended) => return Some(ended),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) if flag.load(Ordering::Acquire) => {
                    let _ = runner.cancel(&request.run_id);
                    return None;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    }
}

/// The replay's process key. A hash, so it stays within the id length limit.
fn replay_key(id: &str, attempt: u32) -> String {
    let digest = Sha256::digest(id.as_bytes());
    let hex: String = digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect();
    format!("outage-{hex}-{attempt}")
}

impl CompletionSink for OutageSink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, event: CompletionEvent, reply: Option<&str>) {
        let outage = self.outage.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(retry_after_ms) = outage.filter(|_| event.state == DelegateState::Failed) {
            return self.recover(event, retry_after_ms);
        }
        if event.state.has_reply() {
            self.outages.succeeded(Some(&self.route), None);
        }
        self.inner.emit_with_reply(event, reply);
    }

    fn provider_outage(&self, retry_after_ms: Option<i64>) {
        *self.outage.lock().unwrap_or_else(PoisonError::into_inner) = Some(retry_after_ms);
    }

    fn launch_guard(&self, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.launch_guard(request)
    }

    fn relaunch_guard(&self, id: &str, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.relaunch_guard(id, request)
    }

    fn successful_state(&self, provider: &str, output: &str) -> DelegateState {
        self.inner.successful_state(provider, output)
    }

    fn intentional_exits_enabled(&self) -> bool {
        self.inner.intentional_exits_enabled()
    }

    fn worker_launching(&self, id: &str) -> std::io::Result<()> {
        self.inner.worker_launching(id)
    }

    fn worker_started(&self, id: &str, pid: u32) -> std::io::Result<()> {
        self.inner.worker_started(id, pid)
    }

    fn wants_full_reply(&self) -> bool {
        self.inner.wants_full_reply()
    }

    fn keep_slot(&self, permit: RunnerPermit) {
        pass_slot(self.inner.as_ref(), &self.outage, permit);
    }

    fn emit_output(&self, event: OutputChunk) {
        self.inner.emit_output(event);
    }
}

/// Passes the slot on at once, while the runner still holds the workspace. After an outage it
/// is freed instead: the wait needs no slot, and the next run takes its own.
fn pass_slot(inner: &dyn CompletionSink, outage: &Mutex<Option<Option<i64>>>, permit: RunnerPermit) {
    if outage.lock().unwrap_or_else(PoisonError::into_inner).is_none() {
        inner.keep_slot(permit);
    }
}

/// Hands a replay's ending back to the waiting sink, under the delegate's own id.
struct ReplaySink {
    inner: Arc<dyn CompletionSink>,
    id: String,
    outage: Mutex<Option<Option<i64>>>,
    ended: SyncSender<(Ending, Option<Option<i64>>)>,
}

impl CompletionSink for ReplaySink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, mut event: CompletionEvent, reply: Option<&str>) {
        event.run_id.clone_from(&self.id);
        let outage = self.outage.lock().unwrap_or_else(PoisonError::into_inner).take();
        let _ = self.ended.try_send(((event, reply.map(str::to_owned)), outage));
    }

    fn provider_outage(&self, retry_after_ms: Option<i64>) {
        *self.outage.lock().unwrap_or_else(PoisonError::into_inner) = Some(retry_after_ms);
    }

    fn successful_state(&self, provider: &str, output: &str) -> DelegateState {
        self.inner.successful_state(provider, output)
    }

    fn intentional_exits_enabled(&self) -> bool {
        self.inner.intentional_exits_enabled()
    }

    fn launch_guard(&self, request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        self.inner.relaunch_guard(&self.id, request)
    }

    fn worker_launching(&self, _id: &str) -> std::io::Result<()> {
        self.inner.worker_launching(&self.id)
    }

    fn worker_started(&self, _id: &str, pid: u32) -> std::io::Result<()> {
        self.inner.worker_started(&self.id, pid)
    }

    fn wants_full_reply(&self) -> bool {
        self.inner.wants_full_reply()
    }

    fn keep_slot(&self, permit: RunnerPermit) {
        pass_slot(self.inner.as_ref(), &self.outage, permit);
    }

    fn emit_output(&self, mut event: OutputChunk) {
        event.run_id.clone_from(&self.id);
        self.inner.emit_output(event);
    }
}
