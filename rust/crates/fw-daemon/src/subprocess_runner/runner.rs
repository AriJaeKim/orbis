use super::{
    CANCEL_FORCE_AFTER_MS, CANCEL_WAIT_DEADLINE_MS, MAX_CAPTURE_BYTES, OUTPUT_QUEUE_CHUNKS,
    PIPE_DRAIN_GRACE_MS,
    agy_verify::verified_agy,
    build_std_command,
    capture::{
        ExitReason, MonitorCompletionGuard, OutputDispatchGuard, ProviderSuccessOutcome,
        StreamCapture, StreamOutput, count_in_flight, extract_provider_success_output,
        format_failure_summary, format_timeout_summary, truncate_summary, truncate_utf8_str,
        with_survivor_note,
    },
    config::{ActiveRun, ControlState, RunOutput, has_persisted_session_id},
    env::{effective_stdin_prompt, normalized_plan_env, validate_plan_for_spawn},
    lifecycle::{SubprocessAgentRunner, abort_reserved_run, monitor_child},
    prepare_delegate_env,
    redaction::{LineSanitizer, collect_child_secret_values},
};
use crate::runner::PermissionModeExt;
use crate::{
    runner::{
        AgentRunner, CancelOutcome, CommandPlan, CompletionEvent, CompletionSink, LaunchCommit,
        OutputStream, PermissionMode, RunHandle, RunRequest, RunnerError, RunnerPermit,
    },
    threads::{DelegateState, validate_id},
};
use chrono::Utc;
use fw_meters::{ChildGuard, kill_slot_and_report};
use std::{
    io::Write,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

struct ExitedContext<'a> {
    run_id: &'a str,
    program: &'static str,
    success: bool,
    code: Option<i32>,
    stdout: &'a str,
    stdout_truncated: bool,
    stderr: &'a str,
    /// Both streams were read to their end and nothing was cut.
    complete: bool,
    survivors: fw_meters::Survivors,
}

fn resolve_exited_outcome(
    ctx: ExitedContext<'_>,
    sink: &dyn CompletionSink,
) -> (DelegateState, Option<i32>, Option<String>, String) {
    if ctx.success {
        match extract_provider_success_output(ctx.program, ctx.stdout, ctx.stdout_truncated) {
            ProviderSuccessOutcome::Reply {
                summary,
                reply_text,
            } => {
                let state = if ctx.stdout_truncated {
                    DelegateState::Completed
                } else {
                    sink.successful_state(ctx.program, &reply_text)
                };
                (
                    state,
                    ctx.code,
                    Some(with_survivor_note(&summary, ctx.survivors)),
                    reply_text,
                )
            }
            ProviderSuccessOutcome::Failed(reason) => (
                DelegateState::Failed,
                ctx.code,
                Some(with_survivor_note(&reason, ctx.survivors)),
                String::new(),
            ),
        }
    } else {
        if ctx.complete
            && let Some(wait) =
                crate::runner::replayable_outage(ctx.program, ctx.code, ctx.stdout, ctx.stderr)
        {
            sink.provider_outage(wait);
        }
        let summary = if ctx.run_id.starts_with("sched-") {
            // Preserve machine-read cli_failed {json} receipts intact; survivors are
            // recorded on RunOutput.survivors and logged to stderr.
            // Pass actual stdout so the classifier refuses replay after output.
            crate::web_host_routes::captured_exit_failure(
                ctx.program,
                ctx.code,
                ctx.stderr.as_bytes(),
                ctx.stdout.as_bytes(),
                ctx.complete,
            )
            .to_string()
        } else {
            with_survivor_note(
                &format_failure_summary(ctx.code, ctx.stderr, ctx.stdout),
                ctx.survivors,
            )
        };
        (
            DelegateState::Failed,
            ctx.code,
            Some(summary),
            String::new(),
        )
    }
}

fn scheduled_reply(
    run_id: &str,
    state: DelegateState,
    stdout: &str,
    wanted: bool,
) -> Option<String> {
    ((wanted || run_id.starts_with("sched-")) && state.has_reply()).then(|| stdout.to_owned())
}

/// Holds one slot for work that follows a run. Taken before the run frees its own, so the
/// two never exceed the limit.
fn reserve_follow_up(
    runs: &std::sync::Weak<Mutex<super::config::RunsState>>,
    owner: u64,
) -> Option<RunnerPermit> {
    let runs = runs.upgrade()?;
    runs.lock().ok()?.reserved_slots += 1;
    Some(RunnerPermit::for_owner(owner, move || {
        if let Ok(mut state) = runs.lock() {
            state.reserved_slots = state.reserved_slots.saturating_sub(1);
        }
    }))
}

impl AgentRunner for SubprocessAgentRunner {
    fn supports_program(&self, program: &str) -> bool {
        self.config.allowed_programs.iter().any(|p| p == program)
            && (program != "agy"
                || super::env::resolve_program(program, &self.config)
                    .is_ok_and(|(exe, shim)| shim.is_none() && verified_agy(&exe)))
    }

    fn run_timeout(&self) -> Option<Duration> {
        (self.config.timeout_ms > 0).then(|| Duration::from_millis(self.config.timeout_ms))
    }

    fn child_checkpoint_tokens(&self) -> Option<u64> {
        self.config
            .child_checkpoint_tokens
            .or_else(|| self.config.hook_checkpoint_tokens())
    }

    fn prefix_stagger_ms(&self) -> u64 {
        self.config.prefix_stagger_ms
    }

    fn refill_occupancy(&self, persisted: usize, own_permit: bool) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        let pending = runs.reserved_slots.checked_sub(usize::from(own_permit))?;
        persisted.max(count_in_flight(&runs)).checked_add(pending)
    }

    fn cancel_all(&self) {
        self.request_cancel_all();
    }

    fn active_write_count(&self) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        Some(super::capture::count_matching(&runs, true))
    }

    fn active_delegate_count(&self) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        Some(count_in_flight(&runs) + runs.reserved_slots)
    }

    fn log_tail(&self, run_id: &str, max_bytes: usize) -> Option<(String, bool)> {
        self.log_page(run_id, None, max_bytes).ok()??.into_tail()
    }

    fn log_page(
        &self,
        run_id: &str,
        cursor: Option<crate::runner::LogCursor>,
        max_bytes: usize,
    ) -> Result<Option<crate::runner::DelegateLogPage>, &'static str> {
        let entry = self
            .runs
            .lock()
            .ok()
            .and_then(|runs| runs.entries.get(run_id).cloned());
        let Some(tail) = entry.as_ref().and_then(|entry| entry.log_tail.lock().ok()) else {
            return Ok(None);
        };
        tail.page(cursor, max_bytes).map(Some)
    }

    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        let mut runs = self
            .runs
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("subprocess runner lock poisoned".into()))?;
        self.check_capacity(&runs)?;
        runs.reserved_slots += 1;
        drop(runs);
        let runs_arc = Arc::clone(&self.runs);
        Ok(RunnerPermit::for_owner(self.instance_id, move || {
            if let Ok(mut state) = runs_arc.lock() {
                state.reserved_slots = state.reserved_slots.saturating_sub(1);
            }
        }))
    }

    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        self.start_reserved(request, plan, sink, RunnerPermit::unlimited())
    }

    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        self.spawn_reserved(request, plan, sink, permit, None)
    }

    fn start_committed(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        permit: RunnerPermit,
        commit: LaunchCommit<'_>,
    ) -> Result<RunHandle, RunnerError> {
        self.spawn_reserved(request, plan, sink, permit, Some(commit))
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        let entry = {
            let runs = self.runs.lock().map_err(|_| {
                RunnerError::ExecutionFailed("subprocess runner lock poisoned".into())
            })?;
            let Some(entry) = runs.entries.get(run_id) else {
                return Ok(CancelOutcome::NotFound);
            };
            entry.clone()
        };

        let already_terminal = {
            let mut ctrl = entry
                .control
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
            if let Some(state) = ctrl.terminal_state {
                Some(state)
            } else {
                ctrl.cancel_requested = true;
                entry.cvar.notify_all();
                None
            }
        };

        if let Some(state) = already_terminal {
            return Ok(CancelOutcome::AlreadyTerminal(state));
        }

        // The monitor thread owns the stop: graceful request, grace period, tree kill, survivor
        // check. Wait up to CANCEL_WAIT_DEADLINE_MS for its terminal event.
        let started = Instant::now();
        let deadline = started + Duration::from_millis(CANCEL_WAIT_DEADLINE_MS);
        let mut force_at = Some(started + Duration::from_millis(CANCEL_FORCE_AFTER_MS));
        let mut ctrl = entry
            .control
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
        while !ctrl.done {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            if force_at.is_some_and(|at| now >= at) {
                force_at = None;
                // Never hold the control lock while taking the child lock.
                drop(ctrl);
                if let Ok(mut slot) = entry.child.lock()
                    && let Some(guard) = slot.as_mut()
                {
                    guard.terminate_tree();
                }
                ctrl = entry
                    .control
                    .lock()
                    .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
                continue;
            }
            let remaining = force_at.unwrap_or(deadline).saturating_duration_since(now);
            let (guard, _) = entry
                .cvar
                .wait_timeout(ctrl, remaining)
                .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
            ctrl = guard;
        }

        match ctrl.terminal_state {
            Some(DelegateState::Cancelled) => Ok(CancelOutcome::Cancelled),
            Some(other) => Ok(CancelOutcome::AlreadyTerminal(other)),
            None => Ok(CancelOutcome::Cancelled),
        }
    }
}

#[cfg(test)]
#[path = "runner_tests.rs"]
mod tests;

mod spawn;

fn checked_environment<'a>(
    request: &RunRequest,
    plan: &'a CommandPlan,
) -> Result<std::borrow::Cow<'a, std::collections::BTreeMap<String, String>>, RunnerError> {
    validate_id(&request.run_id).map_err(|e| RunnerError::InvalidInput(e.to_string()))?;
    plan.verify_agy(request)?;
    let plan_env = normalized_plan_env(&plan.env)?;
    if let Some(raw_mode) = plan_env.get("FW_PERMISSION_MODE") {
        let plan_mode = PermissionMode::parse(raw_mode)?;
        if plan_mode.exceeds(request.permission_mode) {
            return Err(RunnerError::InvalidInput(format!(
                "plan FW_PERMISSION_MODE '{plan_mode}' exceeds request permission_mode '{}'",
                request.permission_mode
            )));
        }
    }
    Ok(plan_env)
}
