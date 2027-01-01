//! `CliPromptRunner` implementation for the std-process CLI runner.

use super::*;

pub(super) mod live;
mod pipes;
pub(crate) mod warm;
use pipes::{NonWsTracker, confirm_input, pump_stdout_pipe, record_cli_stream_outcome, write_input};

fn cold_launch_trace(cmd: &mut Command) -> fw_core::trace_context::Span {
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Delegate);
    trace.set_success(false);
    cmd.env("TRACEPARENT", trace.context().traceparent())
        .env("TRACESTATE", trace.context().tracestate());
    trace
}

impl StdCliPromptRunner {
    /// Environment used to find the provider's own config files.
    fn config_env(&self, key: &str) -> Option<OsString> {
        #[cfg(test)]
        if let Some(home) = &self.home_override {
            return matches!(key, "HOME" | "USERPROFILE").then(|| home.clone().into_os_string());
        }
        std::env::var_os(key)
    }

    /// Directory the CLI starts in, or `None` for the daemon's own.
    fn working_dir(
        &self,
        program: &str,
        request: &ResolvedPromptRequest,
        has_api_key: bool,
    ) -> Result<Option<PathBuf>, PromptError> {
        // Image references for providers without a native image flag are relative to
        // the upload directory. Attachment preparation stores them in one directory.
        let upload_dir = if request.provider == "codex" || has_api_key {
            None
        } else {
            let paths = cli_image_paths(request)?;
            let mut parents = paths.iter().map(|path| {
                Path::new(path).parent().filter(|dir| !dir.as_os_str().is_empty())
            });
            let parent = parents.next().flatten();
            if !paths.is_empty() && (parent.is_none() || parents.any(|dir| dir != parent)) {
                return Err(PromptError::InvalidInput("images require a shared upload directory".into()));
            }
            parent.map(Path::to_path_buf)
        };
        if self.scheduled && program == "claude" {
            let configured = self.workspace_dir_override.clone().or_else(|| {
                std::env::var_os(CLI_WORKSPACE_DIR_ENV)
                    .filter(|dir| !dir.is_empty())
                    .map(PathBuf::from)
            });
            return scheduled_claude_workspace(
                configured.as_deref(),
                default_user_home_dir().as_deref(),
            )
            .map(Some);
        }
        Ok(upload_dir
            .or_else(|| self.workspace_dir_override.clone())
            .or_else(resolve_cli_workspace_dir))
    }

    fn provider_auth(&self, program: &str) -> Result<Option<crate::t3_provider::Auth>, PromptError> {
        let quota = match (&self.path_override, self.codex_api_dir.as_deref()) {
            (Some(_), _) => None,
            (_, Some(dir)) => crate::t3_quota::T3QuotaConfig::load(dir).ok(),
            _ => Some(Default::default()),
        };
        crate::t3_provider::discover(program, quota.as_ref())
            .map_err(|_| PromptError::Unavailable("provider_home_unavailable".into()))
    }
}

impl CliPromptRunner for StdCliPromptRunner {
    fn vision_provider_available(&self, provider: &str) -> bool {
        let path = self.path_override.clone().or_else(|| std::env::var_os("PATH"));
        let program = match provider {
            "claude" => "claude",
            "codex" => "codex",
            "gemini" | "antigravity" | "agy" => {
                if self.path_override.is_none()
                    && self.provider_auth("agy").is_ok_and(|a| a.is_some())
                    && find_agy_executable(path.as_deref(), true).is_some()
                {
                    return true;
                }
                "gemini"
            }
            _ => return false,
        };
        resolve_cli_target(program, path.as_deref()).is_some()
    }

    fn run_prompt(&self, request: &ResolvedPromptRequest) -> Result<PromptExecutionOutput, PromptError> {
        self.run_prompt_with_trace(request, self.trace_store.as_deref())
    }

    fn run_prompt_with_trace(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
    ) -> Result<PromptExecutionOutput, PromptError> {
        self.run_with_handoff(request, trace_store, &mut || {})
    }

    fn run_with_handoff(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        let trace = trace_store.or(self.trace_store.as_deref());
        let output = self.execute_cli(request, trace, handoff)?;
        if let (Some(dir), Some(store), Some(id), Some((thread, _))) = (
            self.media_state.as_deref(), trace, request.prompt_id.as_deref(), live::thread_of(request),
        ) {
            let execution = store.execution(id, &request.provider);
            let rag = store.snapshot(id, Some(usize::MAX)).rag.map(|r| r.injected_bytes);
            crate::prompt_budget_report::record_cli(
                dir, &thread, &request.provider, execution.get("usage").unwrap_or(&Value::Null), rag,
            );
        }
        Ok(output)
    }
}

impl StdCliPromptRunner {
    fn execute_cli(
        &self,
        request: &ResolvedPromptRequest,
        trace_store: Option<&PromptTraceStore>,
        handoff: &mut dyn FnMut(),
    ) -> Result<PromptExecutionOutput, PromptError> {
        let launch = self.launch_request(request)?;
        let budget = self.turn_budget();
        let request = &launch;
        let path_var = self
            .path_override
            .clone()
            .or_else(|| std::env::var_os("PATH"));

        let effective_trace = trace_store.or(self.trace_store.as_deref());
        let trace_prompt_id = request
            .prompt_id
            .as_deref()
            .map(str::trim)
            .filter(|id| is_valid_thread_output_id(id))
            .map(str::to_owned);
        let stream_json = trace_prompt_id.is_some();

        let started = Instant::now();
        let mut is_agy_json = false;
        let program;
        let mut resolved_model_override: Option<String> = None;

        let live = live::current(request, effective_trace);
        let mut api_key = None;
        let mut auth = None;
        // Set when the Codex config check needed the directory first, so both use the same one.
        let mut codex_working_dir = None;
        let (mut cmd, stdin_prompt): (Command, Option<String>) = if let Some(id) =
            fw_core::providers::codex_api_id(&request.provider)
        {
            let dir = self.codex_api_dir.as_deref()
                .ok_or_else(|| PromptError::Unavailable("codex_api_unavailable".into()))?;
            let profile = crate::codex_api::profile(dir, id)
                .ok_or_else(|| PromptError::Unavailable("codex_api_profile_unavailable".into()))?;
            let mut cli_request = request.clone();
            cli_request.provider = "codex".into();
            if cli_request.model.is_none() {
                cli_request.model = profile.model.clone();
                resolved_model_override = cli_request.model.clone();
            }
            let (provider_program, mut args, prompt) =
                build_cli_stdin_command_spec_for_runner(self, budget, &cli_request, stream_json)?;
            program = provider_program;
            // Keep the prompt on stdin, including for native executables. It must
            // never be parsed as an override of the endpoint or auth mode.
            // Place overrides immediately after "exec". Pin both HTTP and WebSocket
            // Responses to the selected endpoint, even when the CLI ignores the env URL.
            let after_exec = args.iter().position(|arg| arg == "exec").map(|exec| exec + 1)
                .ok_or_else(|| PromptError::Backend("codex_exec_missing".into()))?;
            args.splice(after_exec..after_exec, [
                "--ephemeral".into(), "--ignore-user-config".into(),
                "-c".into(), "forced_login_method=api".into(),
                "-c".into(), "cli_auth_credentials_store=file".into(),
                "-c".into(), format!("openai_base_url={}", profile.base_url),
            ]);
            let target = resolve_cli_target(program, path_var.as_deref())
                .ok_or_else(|| PromptError::Unavailable("cli_not_found".into()))?;
            let mut cmd = match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = cli_command(exe, program);
                    cmd.args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = cli_command(node_exe, program);
                    cmd.arg(script).args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(path) => cmd_shim_command(&path, &args, program)?,
            };
            api_key = Some(profile.configure(dir, id, &mut cmd)
                .map_err(|code| PromptError::Unavailable(code.into()))?);
            cmd.stdin(Stdio::piped());
            (cmd, Some(prompt))
        } else if matches!(
            request.provider.as_str(),
            "gemini" | "antigravity" | "agy"
        ) {
            let agy_home = self.provider_auth("agy")?;
            let agy_exe = agy_home
                .as_ref()
                .and_then(|_| find_agy_executable(path_var.as_deref(), self.path_override.is_none()));
            if let (Some(exe), Some(home_dir)) = (agy_exe, agy_home) {
                let (agy_args, agy_model) =
                    build_agy_command_args_for_mode(request, self.agy_timeout, stream_json)?;
                program = "agy";
                is_agy_json = true;
                resolved_model_override = Some(agy_model);
                let mut cmd = cli_command(exe, program);
                auth = Some(home_dir);
                cmd.args(&agy_args).stdin(Stdio::null());
                (cmd, None)
            } else {
                let (provider_program, direct_args) =
                    build_cli_command_spec_for_runner(self, budget, request, stream_json)?;
                program = provider_program;
                let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                    return Err(PromptError::Unavailable("cli_not_found".into()));
                };
                match target {
                    ResolvedCliTarget::Direct(exe) => {
                        let mut cmd = cli_command(exe, program);
                        cmd.args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::NodeScript { node_exe, script } => {
                        let mut cmd = cli_command(node_exe, program);
                        cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::CmdShim(cmd_path) => {
                        let (_, stdin_args, stdin_prompt) =
                            build_cli_stdin_command_spec_for_runner(self, budget, request, stream_json)?;
                        let mut cmd = cmd_shim_command(&cmd_path, &stdin_args, program)?;
                        cmd.stdin(Stdio::piped());
                        (cmd, Some(stdin_prompt))
                    }
                }
            }
        } else {
            let (provider_program, mut direct_args) = build_cli_command_spec_for_runner(self, budget, request, stream_json)?;
            program = provider_program;
            auth = self.provider_auth(program)?;
            if live.is_some() {
                direct_args = vec!["app-server".to_owned()];
                budget.stage_codex(&mut direct_args);
            }
            let codex_mcp_args = if program == "codex" && auth.is_none() {
                codex_working_dir = self
                    .working_dir(program, request, false)?
                    .or_else(|| std::env::current_dir().ok());
                crate::mcp_manager::codex_fw_mcp_env_var_args_from_env(
                    |key| self.config_env(key),
                    codex_working_dir.as_deref(),
                    effective_cli_permission_mode(program, request),
                )
                .map_err(|code| PromptError::Unavailable(code.into()))?
            } else {
                Vec::new()
            };
            if !codex_mcp_args.is_empty() {
                direct_args.splice(..0, codex_mcp_args.iter().cloned());
            }
            let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                return Err(PromptError::Unavailable("cli_not_found".into()));
            };
            match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = cli_command(exe, program);
                    cmd.args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = cli_command(node_exe, program);
                    cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(cmd_path) => {
                    let (_, mut stdin_args, stdin_prompt) =
                        build_cli_stdin_command_spec_for_runner(self, budget, request, stream_json)?;
                    if live.is_some() {
                        stdin_args = direct_args;
                    } else if !codex_mcp_args.is_empty() {
                        stdin_args.splice(..0, codex_mcp_args.iter().cloned());
                    }
                    let mut cmd = cmd_shim_command(&cmd_path, &stdin_args, program)?;
                    cmd.stdin(Stdio::piped());
                    (cmd, Some(stdin_prompt))
                }
            }
        };

        let live_prompt = live.as_ref().map(|_| format_cli_prompt_with_history(&request.prompt, &request.history));
        prompt_budget::validate(&cmd, live_prompt.as_deref().or(stdin_prompt.as_deref()))?;
        if live.is_some() {
            cmd.stdin(Stdio::piped());
        }

        let working_dir = match codex_working_dir {
            Some(dir) => Some(dir),
            None => self.working_dir(program, request, api_key.is_some())?,
        };
        if let Some(dir) = &working_dir {
            cmd.current_dir(dir);
        }

        let effective_mode = effective_cli_permission_mode(program, request);
        cli_command_spec::stage_env(&mut cmd, budget, program);
        cmd.env("FW_PERMISSION_MODE", effective_mode.as_str());
        let tool_profile = crate::runner::mcp_tool_profile(effective_mode);
        if tool_profile != fw_contract::tool_profile::IMPLEMENTATION {
            debug_assert_eq!(
                fw_contract::tool_profile::TOOL_PROFILE_ENV,
                "FW_MCP_TOOL_PROFILE"
            );
            cmd.env("FW_MCP_TOOL_PROFILE", tool_profile);
        }
        crate::mcp_manager::validate_standalone_json_mcp(
            program,
            auth.as_ref(),
            working_dir.or_else(|| std::env::current_dir().ok()).as_deref(),
            |key| self.config_env(key),
            effective_mode,
        )
        .map_err(|code| PromptError::Unavailable(code.into()))?;
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            cmd.creation_flags(CREATE_NO_WINDOW);
            // Node and agy expect a readable handle even with an argv prompt.
            if matches!(program, "agy" | "gemini") && stdin_prompt.is_none() {
                cmd.stdin(Stdio::piped());
            }
        }

        let push_trace = |ev: PromptTraceEvent| {
            if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                store.push_event(pid, ev);
            }
        };

        if thread_prompt_interrupted() {
            return Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        let warm_turn = trace_prompt_id.as_deref().zip(effective_trace).filter(|_| is_agy_json)
            .map(|(prompt_id, store)| warm::Turn {
                runner: self, request, cmd: &cmd, auth: auth.as_ref(), store, prompt_id, started,
                model: resolved_model_override.as_deref().unwrap_or_default(),
            });
        let warm = warm_turn.as_ref().and_then(warm::Plan::new);
        if let Some((plan, turn)) = warm.as_ref().zip(warm_turn.as_ref())
            && let Some(result) = plan.run(turn, handoff)
        {
            return result;
        }
        let private_home = auth.as_ref().map(|a| a.configure(&mut cmd)).transpose().map(Option::flatten)
            .map_err(|_| PromptError::Unavailable("provider_home_unavailable".into()))?;
        // API profiles run with a private CODEX_HOME set by profile.configure.
        let image_base = if stream_json && program == "codex" {
            cmd.get_envs()
                .find(|(key, _)| *key == "CODEX_HOME")
                .and_then(|(_, value)| value.map(PathBuf::from))
                .or_else(|| std::env::home_dir().map(|home| home.join(".codex")))
                .map(|home| home.join("generated_images"))
        } else {
            None
        };
        let outputs = generated_media::Outputs::new(
            program, image_base, private_home.as_ref().map(|h| h.path()),
        );
        // Per-turn IDs must never enter the reusable warm session key.
        let mut launch_trace = cold_launch_trace(&mut cmd);
        let mut child = match ChildGuard::spawn_in_tree(&mut cmd) {
            Ok(child) => child,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI not found",
                    "cli_not_found",
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Unavailable("cli_not_found".into()));
            }
            Err(err) => {
                let msg = secrets::redact_string(&format!("cli_spawn_failed: {}", err.kind()));
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI spawn failed",
                    &msg,
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Unavailable(msg));
            }
        };

        // Only these CLIs report every tool start as its own stream event.
        let reports_tools = stream_json && api_key.is_none() && matches!(program, "claude" | "codex");
        // An argv prompt is delivered by spawn. A piped prompt remains
        // recoverable until a writer can start sending it.
        if live.is_none() && stdin_prompt.is_none() {
            // Deliver EOF immediately, before waiting for provider output.
            drop(child.child_mut().stdin.take());
            handoff();
        }

        let mut route = json!({"provider": request.provider});
        if let Some(model) = resolved_model_override.as_ref().or(request.model.as_ref()) {
            route["model"] = json!(model);
        }
        let effort = if is_agy_json {
            let mut args = cmd.get_args();
            args.find(|arg| *arg == "--effort")
                .and_then(|_| normalize_agy_effort(args.next()?.to_str()))
        } else if matches!(request.provider.as_str(), "codex" | "claude") || api_key.is_some() {
            request.effort.as_deref().filter(|s| super::request_validation::model_effort(request.model.as_deref(), s) && *s != "auto")
        } else {
            None
        };
        if let Some(level) = effort {
            route["effort"] = json!(level);
        }
        push_trace(PromptTraceEvent::new(
            "status", &format!("Running {} CLI", request.provider), "", "running", 0,
        ).with_execution(route));
        if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
            store.cli_started(pid);
        }

        if let (Some(session), Some(prompt), Some(store)) = (live, live_prompt, effective_trace) {
            return session.run(self, &mut child, request, prompt, store, started, handoff, outputs);
        }
        let input = if let Some(prompt) = stdin_prompt {
            Some(write_input(child.child_mut().stdin.take(), prompt, handoff)?)
        } else {
            None
        };

        let Some(stdout) = child.child_mut().stdout.take() else {
            return Err(PromptError::Backend("cli_stdout_unavailable".into()));
        };
        let Some(stderr) = child.child_mut().stderr.take() else {
            return Err(PromptError::Backend("cli_stderr_unavailable".into()));
        };

        let max_out = self.max_output_bytes;
        let saw_terminal = AtomicBool::new(false);
        // API replies are scrubbed after assembling deltas so even a key split
        // across events cannot be replayed from the trace.
        let streaming = trace_prompt_id.is_some() && effective_trace.is_some();
        let last_activity_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // Detached reader threads report over channels so a descendant that keeps the pipes
        // open can never stall the caller past the deadline (no unbounded `join`).
        let saw_stdout_non_ws = Arc::new(AtomicBool::new(false));
        let saw_stderr_auth = Arc::new(AtomicBool::new(false));
        let (out_tx, out_rx) = pipes::stdout_channel();
        let out_activity = Arc::clone(&last_activity_ms);
        let out_non_ws = Arc::clone(&saw_stdout_non_ws);
        thread::spawn(move || {
            let reader = NonWsTracker { inner: stdout, flag: out_non_ws };
            pump_stdout_pipe(reader, max_out, stream_json, streaming, started, &out_activity, &out_tx);
        });
        let (err_tx, err_rx) = mpsc::sync_channel::<(Vec<u8>, bool, bool)>(1);
        // Background server diagnostics do not constitute interactive Gemini progress.
        let interactive_gemini = !self.scheduled && matches!(program, "agy" | "gemini");
        let err_activity = if interactive_gemini {
            Arc::default()
        } else {
            Arc::clone(&last_activity_ms)
        };
        let err_auth = Arc::clone(&saw_stderr_auth);
        thread::spawn(move || {
            let (mut out, mut cut) = (Vec::with_capacity(MAX_CLI_STDERR_BYTES), false);
            let clean_eof = drain_cli_pipe(stderr, started, &err_activity, |bytes| {
                let kept = bytes.len().min(MAX_CLI_STDERR_BYTES - out.len());
                cut |= kept < bytes.len();
                out.extend_from_slice(&bytes[..kept]);
                if is_agy_json && !err_auth.load(Ordering::Relaxed) && stderr_indicates_auth_prompt(&out) {
                    err_auth.store(true, Ordering::Release);
                }
            });
            let _ = err_tx.send((out, cut || !clean_eof, clean_eof));
        });
        let emit_line = |line: &[u8]| {
            if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                if line.is_empty() {
                    store.block_replay(pid);
                } else if api_key.is_none() {
                    emit_stream_line_to_trace(line, pid, store, started, &saw_terminal);
                } else {
                    let (events, unknown) =
                        stream_json::parse_cli_stream_line_observed(&String::from_utf8_lossy(line));
                    if unknown || events.iter()
                        .any(|ev| matches!(ev.kind.as_str(), "tool_call" | "tool_result"))
                    {
                        store.block_replay(pid);
                    }
                }
            }
        };
        let emit_repetition = || {
            push_trace(PromptTraceEvent::new(
                "status",
                "Possible repetition in CLI output",
                "cli_output_repetition",
                "running",
                elapsed_millis_u64(started),
            ));
        };
        let idle_timeout = self.output_timeout(program);
        let idle_timeout_ms = u64::try_from(idle_timeout.as_millis()).unwrap_or(u64::MAX);
        let hard_deadline = activity_deadline(started, idle_timeout);
        let timeout_err = |code: &'static str| {
            push_trace(PromptTraceEvent::new(
                "error",
                "Timed out",
                code,
                "error",
                elapsed_millis_u64(started),
            ));
            PromptError::Timeout(code.into())
        };
        let (out_bytes, images, _) = (|| -> Result<CliCapture, PromptError> {
            let mut stdout_done: Option<(CliCapture, bool)> = None;
            let mut auth_detected_at: Option<Instant> = None;
            let status = loop {
                if thread_prompt_interrupted() {
                    return Err(PromptError::InvalidInput("prompt_interrupted".into()));
                }
                while let Ok(msg) = out_rx.try_recv() {
                    match msg {
                        StdoutMsg::Repetition => emit_repetition(),
                        StdoutMsg::Line(l) => emit_line(&l),
                        StdoutMsg::Done(b) => stdout_done = Some((b, true)),
                        StdoutMsg::ReadError(b) => stdout_done = Some((b, false)),
                    }
                }
                match child.try_wait_exited() {
                    Ok(Some(status)) => {
                        child.kill_and_wait();
                        break Some(status);
                    }
                    Ok(None) => {
                        // Never hang 60s if non-interactive `agy` blocks on an OAuth prompt.
                        if is_agy_json
                            && saw_stderr_auth.load(Ordering::Acquire)
                            && !saw_stdout_non_ws.load(Ordering::Acquire)
                        {
                            let first = *auth_detected_at.get_or_insert_with(Instant::now);
                            if first.elapsed() >= Duration::from_millis(250) {
                                child.kill_and_wait();
                                break None;
                            }
                        }
                        let now_ms = elapsed_millis_u64(started);
                        let idle_ms = now_ms.saturating_sub(last_activity_ms.load(Ordering::Acquire));
                        if hard_deadline.is_some() && idle_ms >= idle_timeout_ms {
                            return Err(timeout_err("cli_idle_timeout"));
                        }
                        if hard_deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                            return Err(timeout_err("cli_timeout"));
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => {
                        push_trace(PromptTraceEvent::new(
                            "error",
                            "CLI wait failed",
                            "cli_wait_failed",
                            "error",
                            elapsed_millis_u64(started),
                        ));
                        // The reader may still hold undelivered tool starts.
                        if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                            store.block_replay(pid);
                        }
                        return Err(PromptError::Backend("cli_wait_failed".into()));
                    }
                }
            };

            // Bound pipe cleanup after process exit even for unlimited turns.
            let remaining_wait = || -> Option<(&'static str, Duration)> {
                let Some(hard_deadline) = hard_deadline else {
                    return Some(("cli_timeout", GEMINI_PIPE_DRAIN_TIMEOUT));
                };
                let now_ms = elapsed_millis_u64(started);
                let idle_ms = now_ms.saturating_sub(last_activity_ms.load(Ordering::Acquire));
                if idle_ms >= idle_timeout_ms {
                    return None;
                }
                let hard_rem = hard_deadline.saturating_duration_since(Instant::now());
                if hard_rem.is_zero() {
                    return None;
                }
                let idle_rem = Duration::from_millis(idle_timeout_ms.saturating_sub(idle_ms));
                if idle_rem <= hard_rem {
                    Some(("cli_idle_timeout", idle_rem))
                } else {
                    Some(("cli_timeout", hard_rem))
                }
            };

            let ((out_bytes, images, out_cut), stdout_complete) = match stdout_done {
                Some(done) => done,
                None => loop {
                    let Some((timeout_code, wait_dur)) = remaining_wait() else {
                        return Err(timeout_err("cli_idle_timeout"));
                    };
                    match out_rx.recv_timeout(wait_dur) {
                        Ok(StdoutMsg::Repetition) => emit_repetition(),
                        Ok(StdoutMsg::Line(l)) => emit_line(&l),
                        Ok(StdoutMsg::Done(b)) => break (b, true),
                        Ok(StdoutMsg::ReadError(b)) => break (b, false),
                        Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(PromptError::Backend("cli_stdout_read_failed".into()));
                        }
                    }
                },
            };
            let (err_bytes, err_cut, stderr_complete) = {
                let Some((timeout_code, wait_dur)) = remaining_wait() else {
                    return Err(timeout_err("cli_idle_timeout"));
                };
                match err_rx.recv_timeout(wait_dur) {
                    Ok(done) => done,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                    Err(mpsc::RecvTimeoutError::Disconnected) => (Vec::new(), true, false),
                }
            };
            record_cli_stream_outcome(
                trace_prompt_id.as_deref().zip(effective_trace),
                reports_tools, stdout_complete, stderr_complete,
            );
            if !stdout_complete {
                push_trace(PromptTraceEvent::new(
                    "error", "CLI stdout read failed", "cli_stdout_read_failed",
                    "error", elapsed_millis_u64(started),
                ));
                return Err(PromptError::Backend("cli_stdout_read_failed".into()));
            }

            let blocked = trace_prompt_id.as_deref().zip(effective_trace)
                .is_some_and(|(pid, store)| store.replay_blocked(pid));
            let complete = !(out_cut || err_cut || blocked);
            if let Some(error) = cli_runner_io::prompt_exit_error(
                (program, is_agy_json), status, &err_bytes, &out_bytes, complete,
            ) {
                cli_runner_io::report_account(self.media_state.as_deref(), program, api_key.is_some(), (&err_bytes, &out_bytes), Some(&error));
                if let Some((dir, key)) = self.codex_api_dir.as_deref().zip(api_key.as_ref()) {
                    crate::codex_api::report_run_failure(dir, key, &err_bytes, &out_bytes);
                }
                push_trace(PromptTraceEvent::new(
                    "error",
                    "CLI failed",
                    &error.to_string(),
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(error);
            }

            if let Some(input) = input
                && let Err(err) = confirm_input(input, remaining_wait, timeout_err)
            {
                if matches!(err, PromptError::Backend(_) | PromptError::ProviderOutage(_)) {
                    push_trace(PromptTraceEvent::new(
                        "error",
                        "CLI input incomplete",
                        &err.to_string(),
                        "error",
                        elapsed_millis_u64(started),
                    ));
                }
                return Err(err);
            }

            if out_bytes.len() > self.max_output_bytes {
                push_trace(PromptTraceEvent::new(
                    "error",
                    "Output too large",
                    "cli_output_too_large",
                    "error",
                    elapsed_millis_u64(started),
                ));
                return Err(PromptError::Backend("cli_output_too_large".into()));
            }

            Ok((out_bytes, images, out_cut))
        })()?;

        let raw_out = String::from_utf8_lossy(&out_bytes);
        let mut api_usage = Value::Null;
        let reply = if stream_json {
            let counters = api_key.is_some().then_some(&mut api_usage);
            let parsed = extract_cli_stream_reply_with_usage(&raw_out, counters);
            let parsed = outputs.merge(parsed, &images, self.media_state.as_deref());
            match parsed {
                Ok(text) => text,
                Err(_) if api_key.is_some() => {
                    let code = "codex_api_reply_failed";
                    push_trace(PromptTraceEvent::new(
                        "error", "CLI failed", code, "error", elapsed_millis_u64(started),
                    ));
                    return Err(PromptError::Backend(code.into()));
                }
                Err(err) => {
                    push_trace(PromptTraceEvent::new(
                        "error",
                        "Error",
                        &err.to_string(),
                        "error",
                        elapsed_millis_u64(started),
                    ));
                    return Err(err);
                }
            }
        } else {
            let parsed = if is_agy_json {
                parse_agy_json_reply(&raw_out)
            } else {
                let redacted = secrets::redact_string(raw_out.trim());
                if redacted.is_empty() {
                    Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()))
                } else {
                    Ok(redacted)
                }
            };
            outputs.merge(parsed, &images, self.media_state.as_deref())?
        };
        let reply = match &api_key {
            Some(key) => reply.replace(key.expose(), secrets::REDACTED),
            None => reply,
        };
        let model = resolved_model_override
            .or_else(|| {
                request
                    .model
                    .clone()
                    .filter(|m| !m.trim().is_empty())
            })
            .unwrap_or_else(|| format!("{}-cli", request.provider));
        let latency_ms = elapsed_millis_u64(started);

        if !saw_terminal.load(Ordering::Acquire) {
            push_trace(PromptTraceEvent::new(
                "done",
                "Done",
                &reply,
                "ok",
                latency_ms,
            ).with_execution(api_usage));
        }

        cli_runner_io::report_account(self.media_state.as_deref(), program, api_key.is_some(), (&[], &[]), None);
        if let Some(plan) = &warm {
            plan.remember_cold(request, &raw_out, &reply);
        }
        launch_trace.set_success(true);
        Ok(PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model,
            latency_ms: Some(latency_ms),
        })
    }
}

fn activity_deadline(started: Instant, idle: Duration) -> Option<Instant> {
    (!idle.is_zero()).then(|| started + cli_activity_hard_ceiling(idle))
}

#[cfg(test)]
mod input_tests;
