use super::{CommandPlan, DelegateLogPage, LogCursor, LogText, RunRequest};
use crate::threads::DelegateState;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

/// Terminal event emitted when a delegate finishes, fails, or is cancelled so its
/// parent thread can be woken up without polling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletionEvent {
    pub run_id: String,
    pub parent_thread_id: String,
    pub provider: String,
    pub model: String,
    pub state: DelegateState,
    pub summary: Option<String>,
    pub emitted_at: String,
    /// Structured process-tree teardown result from a subprocess run, when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub survivors: Option<fw_meters::Survivors>,
}

/// Pipe that produced a delegate's output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// Sanitized, UTF-8 text from a running delegate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutputChunk {
    pub run_id: String,
    pub parent_thread_id: String,
    pub stream: OutputStream,
    pub text: String,
}

/// The store lock fences spawn. The per-run lock follows the live worker. It is absent for a
/// second process of the same delegate, whose first run still holds it.
pub struct LaunchGuard {
    pub(crate) _store: std::fs::File,
    pub(crate) live: Option<crate::storage::FileLock>,
}

/// The last step before a worker process starts. See [`AgentRunner::start_committed`].
pub type LaunchCommit<'a> = &'a mut dyn FnMut() -> Result<(), RunnerError>;

/// Receiver for delegate output and completion events.
pub trait CompletionSink: Send + Sync {
    fn emit(&self, event: CompletionEvent);

    /// Only successful executions are eligible. Errors, timeouts and cancellations bypass this.
    fn successful_state(&self, provider: &str, output: &str) -> DelegateState {
        super::completion::reported_exit(provider, output)
            .filter(|_| self.intentional_exits_enabled())
            .unwrap_or(DelegateState::Completed)
    }

    fn intentional_exits_enabled(&self) -> bool {
        true
    }

    /// Hold the shared store lock across spawn for persisted delegates.
    fn launch_guard(&self, _request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        Ok(None)
    }

    /// The same fence for another process of delegate `id`, whose first run still holds its
    /// live lock. It refuses a cancelled delegate and a mode that is no longer allowed.
    fn relaunch_guard(&self, _id: &str, _request: &RunRequest) -> std::io::Result<Option<LaunchGuard>> {
        Ok(None)
    }

    /// Fence argv-based launches before the child can execute.
    fn worker_launching(&self, _id: &str) -> std::io::Result<()> { Ok(()) }

    /// Persist child ownership before feeding it the prompt.
    fn worker_started(&self, _id:&str, _pid:u32) -> std::io::Result<()> { Ok(()) }

    /// A captured result may exceed the persisted delegate summary. Standard
    /// wakeups and listeners continue to receive only the bounded event.
    fn emit_with_reply(&self, event: CompletionEvent, _reply: Option<&str>) {
        self.emit(event);
    }

    /// Ask the runner for the whole captured reply, and for the run's slot to stay
    /// reserved until [`Self::keep_slot`] hands it over.
    fn wants_full_reply(&self) -> bool {
        false
    }

    /// The provider was down before this run did anything. Called before the run's
    /// terminal event, with the wait in milliseconds the provider asked for.
    fn provider_outage(&self, _retry_after_ms: Option<i64>) {}

    /// Receives the finished run's execution slot. Dropping the permit frees it.
    fn keep_slot(&self, _permit: RunnerPermit) {}

    /// Best-effort live output. Implementations must be non-blocking (or offload
    /// slow I/O to their own bounded queue). Slow or blocking consumers can lose
    /// chunks under backpressure, and a callback may overlap terminal delivery if
    /// it runs past the drain deadline.
    fn emit_output(&self, _event: OutputChunk) {}
}

/// Thread-safe in-memory sink that records every [`CompletionEvent`].
#[derive(Debug, Default)]
pub struct RecordingSink {
    events: Mutex<Vec<CompletionEvent>>,
}

impl RecordingSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn events(&self) -> Vec<CompletionEvent> {
        self.events.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn for_parent(&self, parent_thread_id: &str) -> Vec<CompletionEvent> {
        self.events()
            .into_iter()
            .filter(|e| e.parent_thread_id == parent_thread_id)
            .collect()
    }
}

impl CompletionSink for RecordingSink {
    fn emit(&self, event: CompletionEvent) {
        if let Ok(mut guard) = self.events.lock() {
            guard.push(event);
        }
    }
}

/// Channel-backed sink that delivers [`CompletionEvent`]s to an [`std::sync::mpsc::Receiver`].
pub struct ChannelSink {
    tx: Mutex<Sender<CompletionEvent>>,
}

impl ChannelSink {
    pub fn new(tx: Sender<CompletionEvent>) -> Self {
        Self { tx: Mutex::new(tx) }
    }
}

impl CompletionSink for ChannelSink {
    fn emit(&self, event: CompletionEvent) {
        if let Ok(tx) = self.tx.lock() {
            let _ = tx.send(event);
        }
    }
}

/// Initial handle returned by [`AgentRunner::start`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunHandle {
    pub run_id: String,
    pub state: DelegateState,
    pub plan: CommandPlan,
    pub summary: Option<String>,
}

/// Outcome of calling [`AgentRunner::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelOutcome {
    Cancelled,
    AlreadyTerminal(DelegateState),
    NotFound,
}

/// Errors produced by command planning or an [`AgentRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunnerError {
    CliNotFound,
    InvalidInput(String),
    NotFound(String),
    AlreadyTerminal(DelegateState),
    AtCapacity { limit: usize },
    /// A policy guard stopped this attempt before the OS was asked to spawn.
    LaunchRefused(&'static str),
    /// Startup failed before the worker could execute. Generic errors carry no such proof.
    StartRejected(String),
    ExecutionFailed(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LaunchDisposition {
    Rejected,
    Uncertain,
}

impl RunnerError {
    pub(crate) fn launch_disposition(&self) -> LaunchDisposition {
        match self {
            Self::StartRejected(_) | Self::LaunchRefused(_) | Self::CliNotFound
            | Self::InvalidInput(_) | Self::AtCapacity { .. } => LaunchDisposition::Rejected,
            _ => LaunchDisposition::Uncertain,
        }
    }
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CliNotFound => f.write_str("cli_not_found"),
            Self::InvalidInput(msg) => write!(f, "invalid runner input: {msg}"),
            Self::NotFound(msg) => write!(f, "delegate run not found: {msg}"),
            Self::AlreadyTerminal(state) => {
                write!(f, "delegate run is already terminal ({state})")
            }
            Self::AtCapacity { limit } => write!(f, "subprocess runner capacity reached ({limit})"),
            Self::LaunchRefused(code) => f.write_str(code),
            Self::StartRejected(msg) | Self::ExecutionFailed(msg) => write!(f, "runner execution failed: {msg}"),
        }
    }
}

impl std::error::Error for RunnerError {}

/// Opaque RAII permit representing one reserved capacity slot on an [`AgentRunner`].
///
/// Dropping an unconsumed permit releases its slot, even if it was passed to a
/// different runner or the run failed to start.
pub struct RunnerPermit {
    owner_id: Option<u64>,
    release: Option<Box<dyn FnOnce() + Send>>,
}

impl RunnerPermit {
    /// Create a no-op permit for runners without capacity limits.
    pub fn unlimited() -> Self {
        Self {
            owner_id: None,
            release: None,
        }
    }

    /// Create a permit owned by `owner_id` whose `release` callback runs on drop unless
    /// consumed via [`Self::consume_for_owner`].
    pub(crate) fn for_owner(owner_id: u64, release: impl FnOnce() + Send + 'static) -> Self {
        Self {
            owner_id: Some(owner_id),
            release: Some(Box::new(release)),
        }
    }

    /// Consume this permit if it was issued by `owner_id`, returning its release closure
    /// without invoking it so the caller can drop it outside any lock.
    pub(crate) fn consume_for_owner(&mut self, owner_id: u64) -> Option<Box<dyn FnOnce() + Send>> {
        if self.owner_id == Some(owner_id) {
            self.owner_id = None;
            self.release.take()
        } else {
            None
        }
    }
}

impl Drop for RunnerPermit {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl fmt::Debug for RunnerPermit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunnerPermit")
            .field("armed", &self.release.is_some())
            .finish()
    }
}

/// Mockable boundary for starting and cancelling delegated provider runs.
pub trait AgentRunner: Send + Sync {
    /// Program admission for preview and before creating a durable run.
    fn supports_program(&self, program: &str) -> bool {
        program != "agy"
    }

    /// Unlimited runners have no separate reservations. Bounded runners must
    /// include other pending permits even when the shared store has more runs.
    fn refill_occupancy(&self, persisted: usize, _own_permit: bool) -> Option<usize> {
        Some(persisted.max(self.active_delegate_count()?))
    }

    /// Active execution slots, including reservations. Unknown if the runner cannot measure load.
    fn active_delegate_count(&self) -> Option<usize> {
        None
    }

    /// Runners without mode information conservatively count every live slot.
    fn active_write_count(&self) -> Option<usize> {
        self.active_delegate_count()
    }

    /// Gap between launches that share a provider route, in milliseconds. `0` is off.
    fn prefix_stagger_ms(&self) -> u64 {
        0
    }

    /// Context tokens at which a child hands over to a fresh one. `None` turns that off.
    fn child_checkpoint_tokens(&self) -> Option<u64> {
        None
    }

    /// Return the retained, redacted tail of a managed run, if available.
    fn log_tail(&self, _run_id: &str, _max_bytes: usize) -> Option<(String, bool)> {
        None
    }

    /// Read a bounded snapshot or resume an existing redacted capture.
    fn log_page(
        &self,
        run_id: &str,
        cursor: Option<LogCursor>,
        max_bytes: usize,
    ) -> Result<Option<DelegateLogPage>, &'static str> {
        if cursor.is_some() {
            return Ok(None);
        }
        Ok(self
            .log_tail(run_id, max_bytes)
            .map(|(text, truncated)| DelegateLogPage {
                logs: Some(LogText { text, truncated }),
                next_cursor: None,
                gap: false,
                gap_reason: None,
            }))
    }

    /// Reserve one execution slot before persisting a delegate record.
    ///
    /// Runners with a concurrency limit should return [`RunnerError::AtCapacity`] here so
    /// rejected requests never consume a delegate ID or persist a failed record. Dropping
    /// the returned [`RunnerPermit`] releases the slot if the run is not started.
    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        Ok(RunnerPermit::unlimited())
    }

    /// Start executing `request` using its pre-validated `plan`.
    ///
    /// Implementations emit a [`CompletionEvent`] to `sink` once the run reaches a
    /// terminal state (`completed`, `failed`, or `cancelled`).
    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError>;

    /// Start executing `request` consuming a previously acquired [`RunnerPermit`].
    ///
    /// The default implementation releases any reservation and delegates to [`AgentRunner::start`].
    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        drop(permit);
        self.start(request, plan, sink)
    }

    /// Like [`AgentRunner::start_reserved`], for a launch with a step that cannot be undone.
    ///
    /// `commit` runs at most once, after every check that can refuse the run and before the
    /// worker process starts. Its error stops the launch. A runner with checks of its own must
    /// override this, because the default calls `commit` first.
    fn start_committed(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
        commit: LaunchCommit<'_>,
    ) -> Result<RunHandle, RunnerError> {
        commit()?;
        self.start_reserved(request, plan, sink, permit)
    }

    /// Wall-clock limit of one run. `None` means unlimited.
    fn run_timeout(&self) -> Option<std::time::Duration> {
        None
    }

    /// Ask every active run to stop, without waiting for any of them.
    fn cancel_all(&self) {}

    /// Request cancellation of an active delegate run.
    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError>;
}
