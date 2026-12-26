use super::{
    AgentProvider, AgentRunner, CancelOutcome, CommandPlan, CompletionEvent, CompletionSink,
    LaunchCommit, RunHandle, RunRequest, RunnerError, RunnerPermit,
};
use crate::threads::DelegateState;
use chrono::Utc;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Configurable deterministic behavior for [`StubAgentRunner`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum StubBehavior {
    /// Start runs in [`DelegateState::Working`] until completed or cancelled explicitly.
    #[default]
    StayWorking,
    /// Immediately emit a [`DelegateState::Completed`] event during `start()`.
    CompleteImmediately { summary: String },
    /// Immediately emit a [`DelegateState::Failed`] event during `start()`.
    FailImmediately { summary: String },
    /// Fail `start()` with [`RunnerError::ExecutionFailed`].
    FailStart { message: String },
}

/// Snapshot of a run observed by [`StubAgentRunner`], useful for assertions in tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRun {
    pub run_id: String,
    pub parent_thread_id: String,
    pub provider: AgentProvider,
    pub model: String,
    pub plan: CommandPlan,
    pub state: DelegateState,
    pub summary: Option<String>,
}

struct StubEntry {
    write: bool,
    record: RecordedRun,
    sink: Arc<dyn CompletionSink>,
}

/// Deterministic fake/stub [`AgentRunner`] strictly for explicit test injection.
///
/// Never wired as a default runtime runner and never spawns external processes; records
/// every [`CommandPlan`] and lets tests drive completion, failure, and cancellation
/// deterministically with completion events.
pub struct StubAgentRunner {
    behavior: Mutex<StubBehavior>,
    runs: Mutex<HashMap<String, StubEntry>>,
    order: Mutex<Vec<String>>,
}

impl Default for StubAgentRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl StubAgentRunner {
    pub fn new() -> Self {
        Self::with_behavior(StubBehavior::StayWorking)
    }

    pub fn with_behavior(behavior: StubBehavior) -> Self {
        Self {
            behavior: Mutex::new(behavior),
            runs: Mutex::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
        }
    }

    pub fn set_behavior(&self, behavior: StubBehavior) {
        if let Ok(mut guard) = self.behavior.lock() {
            *guard = behavior;
        }
    }

    pub fn recorded_runs(&self) -> Vec<RecordedRun> {
        let Ok(order) = self.order.lock() else {
            return Vec::new();
        };
        let Ok(runs) = self.runs.lock() else {
            return Vec::new();
        };
        order
            .iter()
            .filter_map(|id| runs.get(id).map(|entry| entry.record.clone()))
            .collect()
    }

    pub fn recorded_plans(&self) -> Vec<CommandPlan> {
        self.recorded_runs().into_iter().map(|r| r.plan).collect()
    }

    /// Deterministically complete an active stub run and emit its parent wakeup event.
    pub fn finish_success(
        &self,
        run_id: &str,
        summary: impl Into<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        self.finish_success_inner(run_id, summary.into(), None)
    }

    /// Deterministically complete an active stub run with structured survivor state.
    #[cfg(test)]
    pub(crate) fn finish_success_with_survivors(
        &self,
        run_id: &str,
        summary: impl Into<String>,
        survivors: fw_meters::Survivors,
    ) -> Result<CompletionEvent, RunnerError> {
        self.finish_success_inner(run_id, summary.into(), Some(survivors))
    }

    fn finish_success_inner(
        &self,
        run_id: &str,
        summary: String,
        survivors: Option<fw_meters::Survivors>,
    ) -> Result<CompletionEvent, RunnerError> {
        // The sink can read settings. Never call it while holding the runs lock.
        let (provider, sink) = {
            let runs = self.runs.lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let entry = runs.get(run_id)
                .ok_or_else(|| RunnerError::NotFound(run_id.to_owned()))?;
            (entry.record.provider, entry.sink.clone())
        };
        let state = sink.successful_state(provider.as_str(), &summary);
        self.finish_terminal(run_id, state, Some(summary), survivors)
    }

    /// Deterministically fail an active stub run and emit its parent wakeup event.
    pub fn finish_failure(
        &self,
        run_id: &str,
        summary: impl Into<String>,
    ) -> Result<CompletionEvent, RunnerError> {
        self.finish_terminal(run_id, DelegateState::Failed, Some(summary.into()), None)
    }

    fn finish_terminal(
        &self,
        run_id: &str,
        state: DelegateState,
        summary: Option<String>,
        survivors: Option<fw_meters::Survivors>,
    ) -> Result<CompletionEvent, RunnerError> {
        let (event, sink) = {
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let entry = runs
                .get_mut(run_id)
                .ok_or_else(|| RunnerError::NotFound(run_id.to_owned()))?;
            if entry.record.state.is_terminal() {
                return Err(RunnerError::AlreadyTerminal(entry.record.state));
            }
            entry.record.state = state;
            entry.record.summary = summary.clone();
            let event = CompletionEvent {
                run_id: entry.record.run_id.clone(),
                parent_thread_id: entry.record.parent_thread_id.clone(),
                provider: entry.record.provider.as_str().to_owned(),
                model: entry.record.model.clone(),
                state,
                summary,
                emitted_at: Utc::now().to_rfc3339(),
                survivors,
            };
            (event, entry.sink.clone())
        };
        let reply = event.summary.as_deref().filter(|_| sink.wants_full_reply());
        sink.emit_with_reply(event.clone(), reply);
        Ok(event)
    }
}

impl AgentRunner for StubAgentRunner {
    fn supports_program(&self, _: &str) -> bool {
        true // This runner only records plans.
    }

    fn active_write_count(&self) -> Option<usize> {
        Some(self.runs.lock().ok()?.values()
            .filter(|entry| entry.write && !entry.record.state.is_terminal()).count())
    }

    fn active_delegate_count(&self) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        Some(
            runs.values()
                .filter(|entry| !entry.record.state.is_terminal())
                .count(),
        )
    }

    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        let behavior = self
            .behavior
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?
            .clone();

        if let StubBehavior::FailStart { message } = behavior {
            return Err(RunnerError::ExecutionFailed(message));
        }

        let (state, summary, emit_now) = match behavior {
            StubBehavior::StayWorking => (DelegateState::Working, None, false),
            StubBehavior::CompleteImmediately { summary } => {
                (sink.successful_state(request.provider.as_str(), &summary), Some(summary), true)
            }
            StubBehavior::FailImmediately { summary } => {
                (DelegateState::Failed, Some(summary), true)
            }
            StubBehavior::FailStart { .. } => unreachable!(),
        };

        let record = RecordedRun {
            run_id: request.run_id.clone(),
            parent_thread_id: request.parent_thread_id.clone(),
            provider: request.provider,
            model: request.model.clone(),
            plan: plan.clone(),
            state,
            summary: summary.clone(),
        };

        {
            let _guard = sink.launch_guard(request)
                .map_err(|e| RunnerError::ExecutionFailed(format!("worker launch: {e}")))?;
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let mut order = self
                .order
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            runs.insert(
                request.run_id.clone(),
                StubEntry {
                    write: request.permission_mode != super::PermissionMode::ReadOnly,
                    record: record.clone(),
                    sink: sink.clone(),
                },
            );
            order.push(request.run_id.clone());
        }

        if emit_now {
            sink.emit(CompletionEvent {
                run_id: request.run_id.clone(),
                parent_thread_id: request.parent_thread_id.clone(),
                provider: request.provider.as_str().to_owned(),
                model: request.model.clone(),
                state,
                summary: summary.clone(),
                emitted_at: Utc::now().to_rfc3339(),
                survivors: None,
            });
        }

        Ok(RunHandle {
            run_id: request.run_id.clone(),
            state,
            plan: plan.clone(),
            summary,
        })
    }

    fn start_committed(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
        commit: LaunchCommit<'_>,
    ) -> Result<RunHandle, RunnerError> {
        // `FailStart` stands for a refused preflight check.
        if !matches!(self.behavior.lock().as_deref(), Ok(StubBehavior::FailStart { .. })) {
            commit()?;
        }
        self.start_reserved(request, plan, sink, permit)
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        let maybe_emit = {
            let mut runs = self
                .runs
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("stub runner lock poisoned".into()))?;
            let Some(entry) = runs.get_mut(run_id) else {
                return Ok(CancelOutcome::NotFound);
            };
            if entry.record.state.is_terminal() {
                return Ok(CancelOutcome::AlreadyTerminal(entry.record.state));
            }
            entry.record.state = DelegateState::Cancelled;
            entry.record.summary = Some("cancelled".into());
            let event = CompletionEvent {
                run_id: entry.record.run_id.clone(),
                parent_thread_id: entry.record.parent_thread_id.clone(),
                provider: entry.record.provider.as_str().to_owned(),
                model: entry.record.model.clone(),
                state: DelegateState::Cancelled,
                summary: entry.record.summary.clone(),
                emitted_at: Utc::now().to_rfc3339(),
                survivors: None,
            };
            (event, entry.sink.clone())
        };
        maybe_emit.1.emit(maybe_emit.0);
        Ok(CancelOutcome::Cancelled)
    }
}
