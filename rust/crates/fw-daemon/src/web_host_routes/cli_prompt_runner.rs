//! `CliPromptRunner` implementation for the std-process CLI runner.

use super::*;

pub(super) mod live;

impl StdCliPromptRunner {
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
                build_cli_stdin_command_spec_for_mode(&cli_request, stream_json)?;
            program = provider_program;
            // Keep the prompt on stdin, including for native executables. It must
            // never be parsed as an override of the endpoint or auth mode.
            // Place overrides immediately after "exec". Pin both HTTP and WebSocket
            // Responses to the selected endpoint, even when the CLI ignores the env URL.
            const AFTER_EXEC: usize = 1;
            args.splice(AFTER_EXEC..AFTER_EXEC, [
                "--ephemeral".into(), "--ignore-user-config".into(),
                "-c".into(), "forced_login_method=api".into(),
                "-c".into(), "cli_auth_credentials_store=file".into(),
                "-c".into(), format!("openai_base_url={}", profile.base_url),
            ]);
            let target = resolve_cli_target(program, path_var.as_deref())
                .ok_or_else(|| PromptError::Unavailable("cli_not_found".into()))?;
            let mut cmd = match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = Command::new(exe);
                    cmd.args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = Command::new(node_exe);
                    cmd.arg(script).args(&args);
                    cmd
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(path) => cmd_shim_command(&path, &args)?,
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
                let mut cmd = Command::new(exe);
                auth = Some(home_dir);
                cmd.args(&agy_args).stdin(Stdio::null());
                (cmd, None)
            } else {
                let (provider_program, direct_args) =
                    build_cli_command_spec_for_mode(request, stream_json)?;
                program = provider_program;
                let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                    return Err(PromptError::Unavailable("cli_not_found".into()));
                };
                match target {
                    ResolvedCliTarget::Direct(exe) => {
                        let mut cmd = Command::new(exe);
                        cmd.args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::NodeScript { node_exe, script } => {
                        let mut cmd = Command::new(node_exe);
                        cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                        (cmd, None)
                    }
                    #[cfg(windows)]
                    ResolvedCliTarget::CmdShim(cmd_path) => {
                        let (_, stdin_args, stdin_prompt) =
                            build_cli_stdin_command_spec_for_mode(request, stream_json)?;
                        let mut cmd = cmd_shim_command(&cmd_path, &stdin_args)?;
                        cmd.stdin(Stdio::piped());
                        (cmd, Some(stdin_prompt))
                    }
                }
            }
        } else {
            let (provider_program, mut direct_args) = build_cli_command_spec_for_mode(request, stream_json)?;
            program = provider_program;
            auth = self.provider_auth(program)?;
            if live.is_some() {
                direct_args = vec!["app-server".to_owned()];
            }
            let scheduled_claude = self.scheduled && program == "claude";
            if scheduled_claude {
                // Check once before selecting direct, Node, or Windows stdin shim arguments.
                let policy = fw_core::managed_policy::read_managed_policy_file(&self.managed_policy_path)
                    .map_err(|_| PromptError::Unavailable(crate::managed::UNAVAILABLE.into()))?;
                schedule_runner::admission::check_scheduled_mode(program, policy.as_ref())
                    .map_err(|code| PromptError::Unavailable(code.into()))?;
                direct_args.splice(..0, SCHEDULED_CLAUDE_ARGS.map(str::to_owned));
            }
            let Some(target) = resolve_cli_target(program, path_var.as_deref()) else {
                return Err(PromptError::Unavailable("cli_not_found".into()));
            };
            match target {
                ResolvedCliTarget::Direct(exe) => {
                    let mut cmd = Command::new(exe);
                    cmd.args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::NodeScript { node_exe, script } => {
                    let mut cmd = Command::new(node_exe);
                    cmd.arg(script).args(&direct_args).stdin(Stdio::null());
                    (cmd, None)
                }
                #[cfg(windows)]
                ResolvedCliTarget::CmdShim(cmd_path) => {
                    let (_, mut stdin_args, stdin_prompt) =
                        build_cli_stdin_command_spec_for_mode(request, stream_json)?;
                    if live.is_some() {
                        stdin_args = direct_args;
                    }
                    if scheduled_claude {
                        stdin_args.splice(..0, SCHEDULED_CLAUDE_ARGS.map(str::to_owned));
                    }
                    let mut cmd = cmd_shim_command(&cmd_path, &stdin_args)?;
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

        // Image references for providers without a native image flag are relative to
        // the upload directory. Attachment preparation stores them in one directory.
        let upload_dir = if request.provider == "codex" || api_key.is_some() {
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
            cmd.current_dir(scheduled_claude_workspace(
                configured.as_deref(),
                default_user_home_dir().as_deref(),
            )?);
        } else if let Some(working_dir) = upload_dir
            .or_else(|| self.workspace_dir_override.clone())
            .or_else(resolve_cli_workspace_dir)
        {
            cmd.current_dir(working_dir);
        }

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
        let _private_home = auth.as_ref().map(|a| a.configure(&mut cmd)).transpose()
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

        if let (Some(session), Some(prompt), Some(store)) = (live, live_prompt, effective_trace) {
            return session.run(self, &mut child, request, prompt, store, started, handoff, image_base);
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
        let streaming = api_key.is_none() && trace_prompt_id.is_some() && effective_trace.is_some();
        let last_activity_ms = Arc::new(std::sync::atomic::AtomicU64::new(0));
        // Detached reader threads report over channels so a descendant that keeps the pipes
        // open can never stall the caller past the deadline (no unbounded `join`).
        let saw_stdout_non_ws = Arc::new(AtomicBool::new(false));
        let saw_stderr_auth = Arc::new(AtomicBool::new(false));
        let (out_tx, out_rx) = mpsc::channel::<StdoutMsg>();
        let out_activity = Arc::clone(&last_activity_ms);
        let out_non_ws = Arc::clone(&saw_stdout_non_ws);
        thread::spawn(move || {
            let mut send_line = |line: &[u8]| {
                let _ = out_tx.send(StdoutMsg::Line(line.to_vec()));
            };
            let on_line: Option<&mut LineSink<'_>> =
                if streaming { Some(&mut send_line) } else { None };
            let report_repetition = || {
                let _ = out_tx.send(StdoutMsg::Repetition);
            };
            let capture = read_and_stream_stdout(
                NonWsTracker { inner: stdout, flag: out_non_ws },
                max_out,
                stream_json,
                on_line,
                report_repetition,
                started,
                &out_activity,
            );
            let _ = out_tx.send(StdoutMsg::Done(capture));
        });
        let (err_tx, err_rx) = mpsc::channel::<Vec<u8>>();
        // Background server diagnostics do not constitute interactive Gemini progress.
        let interactive_gemini = !self.scheduled && matches!(program, "agy" | "gemini");
        let err_activity = if interactive_gemini {
            Arc::default()
        } else {
            Arc::clone(&last_activity_ms)
        };
        let err_auth = Arc::clone(&saw_stderr_auth);
        thread::spawn(move || {
            let mut out = Vec::with_capacity(MAX_CLI_STDERR_BYTES);
            drain_cli_pipe(stderr, started, &err_activity, |bytes| {
                out.extend_from_slice(&bytes[..bytes.len().min(MAX_CLI_STDERR_BYTES - out.len())]);
                if is_agy_json && !err_auth.load(Ordering::Relaxed) && stderr_indicates_auth_prompt(&out) {
                    err_auth.store(true, Ordering::Release);
                }
            });
            let _ = err_tx.send(out);
        });
        let emit_line = |line: &[u8]| {
            if let (Some(pid), Some(store)) = (trace_prompt_id.as_deref(), effective_trace) {
                emit_stream_line_to_trace(line, pid, store, started, &saw_terminal);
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
        let (out_bytes, images) = (|| -> Result<CliCapture, PromptError> {
            let mut stdout_done: Option<CliCapture> = None;
            let mut auth_detected_at: Option<Instant> = None;
            let status = loop {
                if thread_prompt_interrupted() {
                    return Err(PromptError::InvalidInput("prompt_interrupted".into()));
                }
                while let Ok(msg) = out_rx.try_recv() {
                    match msg {
                        StdoutMsg::Repetition => emit_repetition(),
                        StdoutMsg::Line(l) => emit_line(&l),
                        StdoutMsg::Done(b) => stdout_done = Some(b),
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

            let (out_bytes, images) = match stdout_done {
                Some(b) => b,
                None => loop {
                    let Some((timeout_code, wait_dur)) = remaining_wait() else {
                        return Err(timeout_err("cli_idle_timeout"));
                    };
                    match out_rx.recv_timeout(wait_dur) {
                        Ok(StdoutMsg::Repetition) => emit_repetition(),
                        Ok(StdoutMsg::Line(l)) => emit_line(&l),
                        Ok(StdoutMsg::Done(b)) => break b,
                        Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err(PromptError::Backend("cli_stdout_read_failed".into()));
                        }
                    }
                },
            };
            let err_bytes = {
                let Some((timeout_code, wait_dur)) = remaining_wait() else {
                    return Err(timeout_err("cli_idle_timeout"));
                };
                match err_rx.recv_timeout(wait_dur) {
                    Ok(b) => b,
                    Err(mpsc::RecvTimeoutError::Timeout) => return Err(timeout_err(timeout_code)),
                    Err(mpsc::RecvTimeoutError::Disconnected) => Vec::new(),
                }
            };

            if !status.is_some_and(|s| s.success()) {
                let error = cli_exit_failure(
                    program, status.and_then(|s| s.code()), &err_bytes, &out_bytes,
                );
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
                if matches!(err, PromptError::Backend(_)) {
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

            Ok((out_bytes, images))
        })()?;

        let raw_out = String::from_utf8_lossy(&out_bytes);
        let mut api_usage = Value::Null;
        let reply = if stream_json {
            let counters = api_key.is_some().then_some(&mut api_usage);
            let parsed = extract_cli_stream_reply_with_usage(&raw_out, counters);
            let parsed = if let (Some(base), Some(state)) = (image_base, self.media_state.as_deref()) {
                super::generated_media::merge(parsed, &images, &base, state)
            } else {
                parsed
            };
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
        } else if is_agy_json {
            parse_agy_json_reply(&raw_out)?
        } else {
            let redacted = secrets::redact_string(raw_out.trim());
            if redacted.is_empty() {
                return Err(PromptError::Backend(CLI_EMPTY_OUTPUT.into()));
            }
            redacted
        };
        let reply = match api_key {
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

        Ok(PromptExecutionOutput {
            reply,
            provider: request.provider.clone(),
            model,
            latency_ms: Some(latency_ms),
        })
    }
}

fn write_input(
    stdin: Option<impl Write + Send + 'static>,
    prompt: String,
    handoff: &mut dyn FnMut(),
) -> Result<mpsc::Receiver<io::Result<()>>, PromptError> {
    let mut stdin = stdin.ok_or_else(|| PromptError::Backend("cli_stdin_unavailable".into()))?;
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new()
        .spawn(move || {
            let result = stdin.write_all(prompt.as_bytes());
            drop(stdin);
            let _ = tx.send(result);
        })
        .map_err(|_| PromptError::Backend("cli_stdin_write_failed".into()))?;
    handoff();
    Ok(rx)
}

fn confirm_input(
    input: mpsc::Receiver<io::Result<()>>,
    remaining_wait: impl Fn() -> Option<(&'static str, Duration)>,
    timeout_err: impl Fn(&'static str) -> PromptError,
) -> Result<(), PromptError> {
    loop {
        if thread_prompt_interrupted() {
            return Err(PromptError::InvalidInput("prompt_interrupted".into()));
        }
        let Some((code, remaining)) = remaining_wait() else {
            return Err(timeout_err("cli_idle_timeout"));
        };
        let interval = remaining.min(Duration::from_millis(20));
        match input.recv_timeout(interval) {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(PromptError::Backend("cli_stdin_write_failed".into()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) if interval == remaining => {
                return Err(timeout_err(code));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

struct NonWsTracker<R> {
    inner: R,
    flag: Arc<AtomicBool>,
}

impl<R: Read> Read for NonWsTracker<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if n > 0 && !self.flag.load(Ordering::Relaxed) && buf[..n].iter().any(|b| !b.is_ascii_whitespace()) {
            self.flag.store(true, Ordering::Release);
        }
        Ok(n)
    }
}

fn activity_deadline(started: Instant, idle: Duration) -> Option<Instant> {
    (!idle.is_zero()).then(|| started + cli_activity_hard_ceiling(idle))
}

#[cfg(test)]
mod input_tests {
    use super::*;

    #[test]
    fn interactive_gemini_has_no_default_silence_or_activity_deadline() {
        let started = Instant::now();
        let runner = StdCliPromptRunner {
            agy_timeout: resolve_cli_prompt_timeout(Duration::ZERO, None),
            ..StdCliPromptRunner::new()
        };
        let default = runner.output_timeout("gemini");
        assert_eq!(runner.output_timeout("agy"), default);
        assert!(!runner.output_timeout("codex").is_zero());
        assert_eq!(activity_deadline(started, default), None);
        let explicit = StdCliPromptRunner::new().with_timeout(Duration::from_secs(180));
        assert_eq!(explicit.output_timeout("agy"), Duration::from_secs(180));
        assert!(activity_deadline(started, explicit.output_timeout("agy")).is_some());
        assert!(activity_deadline(started, StdCliPromptRunner::for_scheduled().agy_timeout).is_some());
    }

    fn timeout(code: &'static str) -> PromptError {
        PromptError::Timeout(code.into())
    }

    #[test]
    fn missing_stdin_does_not_take_ownership() {
        let result = write_input(None::<io::Sink>, "prompt".into(), &mut || panic!("no writer"));
        assert!(matches!(result, Err(PromptError::Backend(code)) if code == "cli_stdin_unavailable"));
    }

    #[test]
    fn partial_write_then_broken_pipe_cannot_report_success() {
        struct ShortPipe(bool);
        impl Write for ShortPipe {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                if std::mem::replace(&mut self.0, true) {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                Ok(1)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let wait = || Some(("cli_timeout", Duration::from_secs(2)));
        let mut handed_off = false;
        let input = write_input(Some(ShortPipe(false)), "complete prompt".into(), &mut || {
            handed_off = true;
        }).unwrap();
        assert!(handed_off);
        assert!(matches!(confirm_input(input, wait, timeout),
            Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
        let input = write_input(Some(io::sink()), "complete prompt".into(), &mut || {}).unwrap();
        assert!(confirm_input(input, wait, timeout).is_ok());
    }

    #[test]
    fn zero_exit_and_nonempty_output_do_not_hide_closed_stdin() {
        // The test harness prints help and exits without reading stdin. No provider runs.
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .arg("--help")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(!output.stdout.is_empty());
        let input = write_input(Some(stdin), "unread".into(), &mut || {}).unwrap();
        let wait = || Some(("cli_timeout", Duration::from_secs(2)));
        assert!(matches!(confirm_input(input, wait, timeout),
            Err(PromptError::Backend(code)) if code == "cli_stdin_write_failed"));
    }

    #[test]
    fn input_confirmation_obeys_deadline_and_interrupt() {
        let (_tx, rx) = mpsc::sync_channel(1);
        assert!(matches!(confirm_input(rx, || None, timeout),
            Err(PromptError::Timeout(code)) if code == "cli_idle_timeout"));
        let cfg = WebHostConfig::new();
        let _active = cfg.begin_thread_prompt("interrupt").unwrap();
        assert_eq!(cfg.interrupt_thread_prompt("interrupt").status, 202);
        let (_tx, rx) = mpsc::sync_channel(1);
        assert!(matches!(confirm_input(rx, || None, timeout),
            Err(PromptError::InvalidInput(code)) if code == "prompt_interrupted"));
    }
}
