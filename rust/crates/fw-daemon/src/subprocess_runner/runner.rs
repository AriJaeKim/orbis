use super::{
    CANCEL_FORCE_AFTER_MS, CANCEL_WAIT_DEADLINE_MS, MAX_CAPTURE_BYTES, OUTPUT_QUEUE_CHUNKS,
    PIPE_DRAIN_GRACE_MS, build_std_command, prepare_delegate_env,
    capture::{
        ExitReason, MonitorCompletionGuard, OutputDispatchGuard, ProviderSuccessOutcome,
        StreamCapture, StreamOutput, count_in_flight, extract_provider_success_output,
        format_failure_summary, format_timeout_summary, truncate_summary, truncate_utf8_str,
        with_survivor_note,
    },
    config::{ActiveRun, ControlState, RunOutput, has_persisted_session_id},
    env::{effective_stdin_prompt, normalized_plan_env, validate_plan_for_spawn},
    lifecycle::{SubprocessAgentRunner, abort_reserved_run, monitor_child},
    redaction::{LineSanitizer, collect_child_secret_values},
};
use crate::{
    runner::{
        AgentRunner, CancelOutcome, CommandPlan, CompletionEvent, CompletionSink, OutputStream,
        PermissionMode, RunHandle, RunRequest, RunnerError, RunnerPermit,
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
            && let Some(wait) = crate::runner::replayable_outage(ctx.program, ctx.code, ctx.stdout, ctx.stderr)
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

fn scheduled_reply(run_id: &str, state: DelegateState, stdout: &str, wanted: bool) -> Option<String> {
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

fn verified_agy(exe: &std::path::Path) -> bool {
    use crate::gemini::{Cli, SystemCli};
    exe.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("agy"))
        && SystemCli::new(None).help(exe).is_ok_and(|(ok, help)| ok && advertises_agy_modes(&help))
}

fn advertises_agy_modes(help: &str) -> bool {
    help.lines().any(|line| {
        let mut words = line.split_whitespace();
        words.next() == Some("--mode") && ["plan", "accept-edits", "auto"].iter().all(|mode|
            line.split(|c: char| !c.is_ascii_alphanumeric() && c != '-').any(|token| token == *mode))
    })
}

impl AgentRunner for SubprocessAgentRunner {
    fn supports_program(&self, program: &str) -> bool {
        self.config.allowed_programs.iter().any(|p| p == program)
            && (program != "agy" || super::env::resolve_program(program, &self.config)
                .is_ok_and(|(exe, shim)| shim.is_none() && verified_agy(&exe)))
    }

    fn run_timeout(&self) -> Option<Duration> {
        (self.config.timeout_ms > 0).then(|| Duration::from_millis(self.config.timeout_ms))
    }

    fn child_checkpoint_tokens(&self) -> Option<u64> {
        self.config.child_checkpoint_tokens.or_else(|| self.config.hook_checkpoint_tokens())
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
        mut permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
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
        let (resolved_program, shim_script) = validate_plan_for_spawn(plan, &self.config)
            .map_err(|err| match err {
                // Resolution failed before spawning. Later execution errors are ambiguous.
                RunnerError::ExecutionFailed(_) if request.run_id.starts_with("sched-") => {
                    RunnerError::CliNotFound
                }
                other => other,
            })?;
        let is_agy = request.provider == crate::runner::AgentProvider::Agy;
        if is_agy && (shim_script.is_some() || !verified_agy(&resolved_program))
            || !is_agy && resolved_program.file_stem().is_some_and(|stem| stem.eq_ignore_ascii_case("agy"))
        {
            return Err(RunnerError::InvalidInput("unverified agy executable".into()));
        }
        let workspace = if let Some(cwd) = &plan.cwd {
            let reservation = crate::workspace_lease::GLOBAL_COORDINATOR
                .reserve(cwd, crate::workspace_lease::ReservationKind::Delegate);
            if let Some(db) = &self.bridge_db {
                crate::t3_integration::check_idle(
                    db,
                    cwd,
                    &request.parent_thread_id,
                    &["delegate"],
                )
                .map_err(|reason| RunnerError::ExecutionFailed(reason.into()))?;
            }
            Some(reservation)
        } else {
            None
        };

        let mut generation = [0; 16];
        getrandom::fill(&mut generation).map_err(|err| {
            RunnerError::ExecutionFailed(format!("log capture generation: {err}"))
        })?;

        // Reserve or promote the run slot under one lock BEFORE spawning to prevent duplicate-run races.
        // Note: `permit` lives in the outer scope so any early error drops `runs` before `permit`.
        let (seq, entry, consumed_release) = {
            let mut runs = self.runs.lock().map_err(|_| {
                RunnerError::ExecutionFailed("subprocess runner lock poisoned".into())
            })?;
            if let Some(existing) = runs.entries.get(&request.run_id)
                && existing.control.lock().map(|c| !c.done).unwrap_or(false)
            {
                return Err(RunnerError::InvalidInput(format!(
                    "duplicate active run_id: {}",
                    request.run_id
                )));
            }
            let consumed_release = permit.consume_for_owner(self.instance_id);
            if consumed_release.is_some() {
                runs.reserved_slots = runs.reserved_slots.saturating_sub(1);
            } else {
                self.check_capacity(&runs)?;
            }
            runs.finished_order.retain(|(id, _)| id != &request.run_id);
            let seq = runs.next_seq;
            runs.next_seq = runs.next_seq.wrapping_add(1);
            let entry = Arc::new(ActiveRun {
                seq,
                provider: request.provider,
                has_session_id: has_persisted_session_id(plan),
                last_activity: Mutex::new(Instant::now()),
                log_tail: Mutex::new(crate::runner::DelegateLogTail::new(u128::from_be_bytes(
                    generation,
                ))),
                child: Mutex::new(None),
                control: Mutex::new(ControlState {
                    cancel_requested: false,
                    terminal_state: None,
                    output: None,
                    done: false,
                }),
                cvar: Condvar::new(),
            });
            runs.entries
                .insert(request.run_id.clone(), Arc::clone(&entry));
            (seq, entry, consumed_release)
        };
        drop(consumed_release);

        let child_env = prepare_delegate_env(plan, plan_env.as_ref(), request.permission_mode);
        // Never hand subscription state to an alternate allowlisted program.
        let quota = self.config.t3_quota.as_ref().filter(|_| {
            plan.program == request.provider.as_str() && plan.provider == request.provider
        });
        let auth = crate::t3_provider::resolve_delegate_env(&child_env, plan.provider.as_str(), quota)
            .map_err(|_| {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                RunnerError::ExecutionFailed("provider home unavailable".into())
            })?;
        // Without its own directory the child starts in the daemon's.
        let effective_cwd = plan.cwd.clone().or_else(|| std::env::current_dir().ok());
        if effective_cwd.is_none() && request.permission_mode != PermissionMode::FullAccess {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed("mcp_json_config_unreadable".into()));
        }
        let extra_leading_args = if plan.provider == crate::runner::AgentProvider::Codex
            && plan.program == "codex"
            && auth.is_none()
        {
            crate::mcp_manager::codex_fw_mcp_env_var_args_from_env(
                |key| child_env.get(std::ffi::OsStr::new(key)).cloned(),
                effective_cwd.as_deref(),
                request.permission_mode,
            )
            .map_err(|code| {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                RunnerError::ExecutionFailed(code.into())
            })?
        } else {
            Vec::new()
        };
        // Only the provider CLIs themselves read these configs; any other program is a no-op.
        crate::mcp_manager::validate_standalone_json_mcp(
            &plan.program,
            auth.as_ref(),
            effective_cwd.as_deref(),
            |key| child_env.get(std::ffi::OsStr::new(key)).cloned(),
            request.permission_mode,
        )
        .map_err(|code| {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            RunnerError::ExecutionFailed(code.into())
        })?;
        let mut cmd = build_std_command(
            &resolved_program,
            shim_script.as_deref(),
            plan,
            &extra_leading_args,
            child_env,
        );
        let private_home = auth
            .as_ref()
            .map(|a| a.configure(&mut cmd))
            .transpose()
            .map(Option::flatten)
            .map_err(|_| {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                RunnerError::ExecutionFailed("provider home unavailable".into())
            })?;
        if let Err(e) = sink.worker_launching(&request.run_id) {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!("worker launch: {e}")));
        }
        let spawned = sink.launch_guard(request).and_then(|guard| {
            let control = entry.control.lock().map_err(|_| std::io::Error::other("control poisoned"))?;
            if control.cancel_requested {
                return Err(std::io::Error::other("delegate cancelled before spawn"));
            }
            ChildGuard::spawn_in_tree(&mut cmd).map(|child| (child, guard.and_then(|g| g.live)))
        });
        let (mut child_guard, live) = match spawned {
            Ok(guard) => guard,
            Err(err) => {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                if request.run_id.starts_with("sched-") && err.kind() == std::io::ErrorKind::NotFound {
                    return Err(RunnerError::CliNotFound);
                }
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn {}: {err}",
                    plan.program
                )));
            }
        };

        if let Err(e) = sink.worker_started(&request.run_id, child_guard.child_mut().id()) {
            drop(child_guard);
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!("worker ownership: {e}")));
        }
        let stdin_pipe = child_guard.child_mut().stdin.take();
        let stdout_pipe = child_guard.child_mut().stdout.take();
        let stderr_pipe = child_guard.child_mut().stderr.take();

        {
            let Ok(mut slot) = entry.child.lock() else {
                drop(child_guard);
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed("child lock poisoned".into()));
            };
            *slot = Some(child_guard);
        }

        let effective_prompt = effective_stdin_prompt(plan);
        if let (Some(mut stdin), Some(prompt)) = (stdin_pipe, effective_prompt)
            && let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-in-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || {
                    let _ = stdin.write_all(prompt.as_bytes());
                    let _ = stdin.flush();
                    drop(stdin);
                })
        {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!(
                "failed to spawn stdin writer thread: {err}"
            )));
        }

        let max_capture = self.config.max_capture_bytes;
        let (output_tx, output_rx) = mpsc::sync_channel(OUTPUT_QUEUE_CHUNKS);
        let (drained_tx, drained_rx) = mpsc::channel();
        let stop_output = Arc::new(AtomicBool::new(false));
        let max_dispatch_threads = self.config.max_concurrent_runs.saturating_mul(2).max(4);
        let dispatch_reserved = {
            let mut active = self.live_output_threads.load(Ordering::Acquire);
            loop {
                if active >= max_dispatch_threads {
                    break false;
                }
                match self.live_output_threads.compare_exchange_weak(
                    active,
                    active + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break true,
                    Err(observed) => active = observed,
                }
            }
        };
        if dispatch_reserved {
            let dispatch_guard = OutputDispatchGuard(Arc::clone(&self.live_output_threads));
            let dispatch_stop = Arc::clone(&stop_output);
            let output_sink = Arc::clone(&sink);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-events-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || {
                    let _guard = dispatch_guard;
                    for chunk in output_rx {
                        if dispatch_stop.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = catch_unwind(AssertUnwindSafe(|| output_sink.emit_output(chunk)));
                    }
                    let _ = drained_tx.send(());
                })
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn output dispatch thread: {err}"
                )));
            }
        } else {
            // Bounded best-effort: too many output dispatch threads are still stuck in
            // blocking callbacks, so drop live chunks for this run instead of leaking
            // unbounded dispatch threads.
            drop(output_rx);
            let _ = drained_tx.send(());
        }
        let exact_secrets = collect_child_secret_values(plan.provider, plan_env.as_ref());
        let stream_output = |stream| StreamOutput {
            tx: output_tx.clone(),
            run_id: request.run_id.clone(),
            parent_thread_id: request.parent_thread_id.clone(),
            stream,
            remaining: max_capture.min(MAX_CAPTURE_BYTES),
            truncated: false,
            text_remaining: max_capture.min(MAX_CAPTURE_BYTES),
            sanitizer: LineSanitizer::with_exact_secrets(exact_secrets.clone()),
            log_sanitizer: LineSanitizer::with_exact_secrets(exact_secrets.clone()),
            entry: Arc::clone(&entry),
        };

        let stdout_capture = Arc::new(StreamCapture::with_exact_secrets(exact_secrets.clone()));
        if let Some(pipe) = stdout_pipe {
            let cap = Arc::clone(&stdout_capture);
            let output = stream_output(OutputStream::Stdout);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-out-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || cap.pump(pipe, max_capture, output))
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn stdout reader thread: {err}"
                )));
            }
        } else {
            stdout_capture.mark_eof();
        }

        let stderr_capture = Arc::new(StreamCapture::with_exact_secrets(exact_secrets.clone()));
        if let Some(pipe) = stderr_pipe {
            let cap = Arc::clone(&stderr_capture);
            let output = stream_output(OutputStream::Stderr);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-err-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || cap.pump(pipe, max_capture, output))
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn stderr reader thread: {err}"
                )));
            }
        } else {
            stderr_capture.mark_eof();
        }

        drop(output_tx);

        let run_id = request.run_id.clone();
        let parent_thread_id = request.parent_thread_id.clone();
        let program = request.provider.as_str();
        let provider = program.to_owned();
        let model = request.model.clone();
        let timeout_ms = self.config.timeout_ms;
        let max_retained_finished_runs = self.config.max_retained_finished_runs;
        let runs_weak = Arc::downgrade(&self.runs);
        let follow_up_runs = runs_weak.clone();
        let owner_id = self.instance_id;

        // Keep a second reference until monitor startup succeeds or abort reaps the child.
        let workspace = Arc::new((workspace, private_home));
        let monitor_workspace = Arc::clone(&workspace);
        let live = Arc::new(live);
        let monitor_live = Arc::clone(&live);
        let monitor_entry = Arc::clone(&entry);
        let monitor_spawn = thread::Builder::new()
            .name(format!("fw-subproc-mon-{}", truncate_utf8_str(&run_id, 16)))
            .spawn(move || {
                let _live = monitor_live;
                let _completion_guard = MonitorCompletionGuard {
                    run_id: run_id.clone(),
                    seq,
                    entry: Arc::clone(&monitor_entry),
                    runs: runs_weak,
                    max_retained_finished_runs,
                };

                let deadline = (timeout_ms > 0)
                    .then(|| Instant::now() + Duration::from_millis(timeout_ms));
                let (reason, survivors) = monitor_child(&monitor_entry, deadline);

                let drain_deadline = Instant::now() + Duration::from_millis(PIPE_DRAIN_GRACE_MS);
                let (stdout, stdout_truncated, stdout_complete) =
                    stdout_capture.wait_and_snapshot(drain_deadline, max_capture);
                let (stderr, stderr_truncated, stderr_complete) =
                    stderr_capture.wait_and_snapshot(drain_deadline, max_capture);

                // After a normal exit the guard is still in its slot: kill any grandchildren left
                // in the Windows Job Object / Unix process group, outside the child lock.
                let survivors = survivors
                    .or_else(|| kill_slot_and_report(&monitor_entry.child))
                    .unwrap_or_default();
                if let Some(note) = survivors.note() {
                    eprintln!("delegate {run_id} cleanup: {note}");
                }
                // A sink that may follow up keeps the workspace until it holds its own lease.
                let monitor_workspace = sink.wants_full_reply().then_some(monitor_workspace);

                let (state, exit_code, timed_out, cancelled, summary, reply_source) = match reason {
                    ExitReason::Cancelled => (
                        DelegateState::Cancelled,
                        None,
                        false,
                        true,
                        Some(with_survivor_note("cancelled", survivors)),
                        String::new(),
                    ),
                    ExitReason::IdleReaped(idle_secs) => (
                        DelegateState::Cancelled,
                        None,
                        false,
                        true,
                        Some(with_survivor_note(
                            &format!("idle reaped after {idle_secs}s"),
                            survivors,
                        )),
                        String::new(),
                    ),
                    ExitReason::TimedOut => {
                        let detail = format_timeout_summary(timeout_ms, &stderr);
                        let detail = with_survivor_note(&detail, survivors);
                        (DelegateState::Failed, None, true, false, Some(detail), String::new())
                    }
                    ExitReason::WaitError(err) => (
                        DelegateState::Failed,
                        None,
                        false,
                        false,
                        Some(with_survivor_note(
                            &truncate_summary(&format!("wait failed: {err}")),
                            survivors,
                        )),
                        String::new(),
                    ),
                    ExitReason::Exited(status) => {
                        let (state, code, summary, reply_source) = resolve_exited_outcome(
                            ExitedContext {
                                run_id: &run_id,
                                program,
                                success: status.success(),
                                code: status.code(),
                                stdout: &stdout,
                                stdout_truncated,
                                stderr: &stderr,
                                complete: stdout_complete && stderr_complete,
                                survivors,
                            },
                            sink.as_ref(),
                        );
                        (state, code, false, false, summary, reply_source)
                    }
                };

                // wait_and_snapshot already redacted stdout. Keep the normal
                // 32 KiB delegate summary independent of scheduled output.
                let reply = scheduled_reply(&run_id, state, &reply_source, sink.wants_full_reply());
                let follow_up = reply.as_ref().filter(|_| sink.wants_full_reply())
                    .and_then(|_| reserve_follow_up(&follow_up_runs, owner_id));
                let run_output = RunOutput {
                    run_id: run_id.clone(),
                    state,
                    exit_code,
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                    timed_out,
                    cancelled,
                    survivors,
                };

                let event = CompletionEvent {
                    run_id,
                    parent_thread_id,
                    provider,
                    model,
                    state,
                    summary,
                    emitted_at: Utc::now().to_rfc3339(),
                    survivors: Some(survivors),
                };

                if let Ok(mut ctrl) = monitor_entry.control.lock() {
                    ctrl.terminal_state = Some(state);
                    ctrl.output = Some(run_output);
                }

                // Emit outside any lock to prevent deadlocks if a subscriber queries the runner.
                // `_completion_guard` guarantees `done = true`, `cvar.notify_all()`, ChildGuard
                // drop, and finished-run pruning even if `sink.emit` panics.
                let _ = drained_rx
                    .recv_timeout(drain_deadline.saturating_duration_since(Instant::now()));
                stop_output.store(true, Ordering::Release);
                if let Some(permit) = follow_up {
                    sink.keep_slot(permit);
                }
                drop(monitor_workspace);
                sink.emit_with_reply(event, reply.as_deref());
            });

        if let Err(err) = monitor_spawn {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!(
                "failed to spawn monitor thread: {err}"
            )));
        }

        Ok(RunHandle {
            run_id: request.run_id.clone(),
            state: DelegateState::Working,
            plan: plan.clone(),
            summary: None,
        })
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
