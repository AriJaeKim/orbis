impl CustomScriptsStore {
    /// Create a registry backed by `<state_dir>/custom-scripts.json`.
    pub fn new(state_dir: impl AsRef<Path>) -> Self {
        let state_dir = state_dir.as_ref().to_path_buf();
        let file_path = state_dir.join(CUSTOM_SCRIPTS_FILE_NAME);
        let lock_path = state_dir.join(CUSTOM_SCRIPTS_LOCK_FILE_NAME);
        let default_scripts_dir = state_dir.join(DEFAULT_SCRIPTS_DIR_NAME);
        Self {
            state_dir,
            file_path,
            lock_path,
            default_scripts_dir,
            lock: Arc::new(Mutex::new(())),
            active_runs: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// Default allowlisted scripts directory (`<state_dir>/scripts`).
    pub fn default_scripts_dir(&self) -> &Path {
        &self.default_scripts_dir
    }

    /// Persisted JSON registry file path.
    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Return the current registry configuration (allowlisted dirs + default dir).
    pub fn config(&self) -> Result<CustomScriptsConfig, CustomScriptsError> {
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        Ok(CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        })
    }

    /// Replace the allowlisted directories list.
    pub fn set_allowed_dirs(
        &self,
        dirs: Vec<String>,
    ) -> Result<CustomScriptsConfig, CustomScriptsError> {
        let normalized = validate_allowed_dirs(&dirs)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        doc.allowed_dirs = normalized;
        self.save_document_locked(&doc)?;
        Ok(CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        })
    }

    /// List all registered scripts alongside the active allowlisted directories.
    pub fn list(
        &self,
    ) -> Result<(CustomScriptsConfig, Vec<CustomScriptRecord>), CustomScriptsError> {
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        let cfg = CustomScriptsConfig {
            allowed_dirs: doc.allowed_dirs,
            default_scripts_dir: self.default_scripts_dir.to_string_lossy().into_owned(),
        };
        Ok((cfg, doc.scripts))
    }

    /// Fetch a single registered script by ID.
    pub fn get(&self, id: &str) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store()?;
        let doc = self.load_document_locked()?;
        doc.scripts
            .into_iter()
            .find(|s| s.id == id)
            .ok_or(CustomScriptsError::NotFound)
    }

    /// Register a new custom script after validating path containment, symlink/reparse
    /// safety, shell-free invocation constraints, and secret-free configuration.
    pub fn create(
        &self,
        req: CreateCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRecord, CustomScriptsError> {
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        if doc.scripts.len() >= MAX_SCRIPTS {
            return Err(CustomScriptsError::CapacityFull);
        }

        let id = match req.id {
            Some(raw) => {
                validate_script_id(&raw)?;
                raw
            }
            None => generate_script_id()?,
        };
        if doc.scripts.iter().any(|s| s.id == id) {
            return Err(CustomScriptsError::DuplicateId);
        }

        validate_name(&req.name)?;
        validate_description(&req.description)?;
        validate_args(&req.default_args)?;
        validate_env_map(&req.env)?;
        validate_permissions(&req.permissions, &doc.allowed_dirs)?;

        let resolved_path = resolve_and_validate_script_path(
            &req.path,
            req.permissions.policy,
            &doc.allowed_dirs,
            req.invocation,
            false,
        )?;

        let script_blake3 = content_pin(req.permissions.policy, &resolved_path);
        let now_ms = now.timestamp_millis();
        let record = CustomScriptRecord {
            id,
            name: req.name.trim().to_owned(),
            description: req.description.trim().to_owned(),
            path: resolved_path.to_string_lossy().into_owned(),
            invocation: req.invocation,
            default_args: req.default_args,
            env: req.env,
            permissions: req.permissions,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            script_blake3,
            last_run_at_ms: None,
            last_exit_code: None,
        };

        doc.scripts.push(record.clone());
        self.save_document_locked(&doc)?;
        Ok(record)
    }

    /// Update an existing registered script by ID.
    pub fn update(
        &self,
        id: &str,
        req: UpdateCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let allowed_dirs = doc.allowed_dirs.clone();
        let Some(existing) = doc.scripts.iter_mut().find(|s| s.id == id) else {
            return Err(CustomScriptsError::NotFound);
        };

        let mut candidate = existing.clone();
        if let Some(name) = req.name {
            validate_name(&name)?;
            candidate.name = name.trim().to_owned();
        }
        if let Some(description) = req.description {
            validate_description(&description)?;
            candidate.description = description.trim().to_owned();
        }
        if let Some(invocation) = req.invocation {
            candidate.invocation = invocation;
        }
        if let Some(path) = req.path {
            candidate.path = path;
        }
        if let Some(default_args) = req.default_args {
            validate_args(&default_args)?;
            candidate.default_args = default_args;
        }
        if let Some(env) = req.env {
            validate_env_map(&env)?;
            candidate.env = env;
        }
        if let Some(permissions) = req.permissions {
            validate_permissions(&permissions, &allowed_dirs)?;
            candidate.permissions = permissions;
        }

        let resolved_path = resolve_and_validate_script_path(
            &candidate.path,
            candidate.permissions.policy,
            &allowed_dirs,
            candidate.invocation,
            false,
        )?;
        candidate.script_blake3 = content_pin(candidate.permissions.policy, &resolved_path);
        candidate.path = resolved_path.to_string_lossy().into_owned();
        candidate.updated_at_ms = now
            .timestamp_millis()
            .max(candidate.updated_at_ms.saturating_add(1));

        *existing = candidate.clone();
        self.save_document_locked(&doc)?;
        Ok(candidate)
    }

    /// Delete a registered script by ID.
    pub fn delete(&self, id: &str) -> Result<CustomScriptRecord, CustomScriptsError> {
        validate_script_id(id)?;
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let Some(pos) = doc.scripts.iter().position(|s| s.id == id) else {
            return Err(CustomScriptsError::NotFound);
        };
        let removed = doc.scripts.remove(pos);
        self.save_document_locked(&doc)?;
        Ok(removed)
    }

    /// Execute a registered custom script with shell-free spawning, bounded
    /// stdout/stderr capture, wall-clock timeout enforcement, and secret redaction.
    pub fn run(
        &self,
        id: &str,
        req: RunCustomScriptRequest,
        now: DateTime<Utc>,
    ) -> Result<CustomScriptRunResult, CustomScriptsError> {
        validate_script_id(id)?;
        validate_args(&req.args)?;
        validate_env_map(&req.env)?;
        if let Some(stdin) = &req.stdin
            && stdin.len() > MAX_SCRIPT_STDIN_BYTES
        {
            return Err(CustomScriptsError::InvalidInput("stdin_too_large"));
        }

        let (record, allowed_dirs) = {
            let _guard = self.lock_store()?;
            let doc = self.load_document_locked()?;
            let rec = doc
                .scripts
                .iter()
                .find(|s| s.id == id)
                .cloned()
                .ok_or(CustomScriptsError::NotFound)?;
            (rec, doc.allowed_dirs)
        };

        if record.permissions.policy == RunPolicy::Confirm
            && req.confirmed_revision != Some(record.updated_at_ms)
        {
            return Err(CustomScriptsError::ConfirmationRequired);
        }
        // The confirmation covers the saved script only, so unseen overrides fail closed.
        if record.permissions.policy == RunPolicy::Confirm
            && !(req.args.is_empty() && req.env.is_empty())
        {
            return Err(CustomScriptsError::InvalidInput("confirm_run_overrides_forbidden"));
        }
        if !record.permissions.enabled {
            return Err(CustomScriptsError::ScriptDisabled);
        }

        // Re-validate stored env and passthrough allowlist as defense-in-depth before execution.
        validate_env_map(&record.env)?;
        validate_env_passthrough(&record.permissions.allow_env_passthrough)?;

        let total_args = record.default_args.len().saturating_add(req.args.len());
        if total_args > MAX_SCRIPT_ARGS {
            return Err(CustomScriptsError::InvalidInput("too_many_args"));
        }

        let effective_timeout_ms = match req.timeout_ms {
            Some(ms) => {
                validate_timeout_ms(ms)?;
                ms.min(record.permissions.timeout_ms)
            }
            None => record.permissions.timeout_ms,
        };
        let effective_max_output = match req.max_output_bytes {
            Some(bytes) => {
                validate_max_output_bytes(bytes)?;
                bytes.min(record.permissions.max_output_bytes)
            }
            None => record.permissions.max_output_bytes,
        };

        // Re-validate script path and working directory right before spawn to prevent TOCTOU.
        let canonical_script = resolve_and_validate_script_path(
            &record.path,
            record.permissions.policy,
            &allowed_dirs,
            record.invocation,
            true,
        )?;
        let working_dir = match &record.permissions.working_dir {
            Some(wd) => {
                resolve_and_validate_working_dir(wd, record.permissions.policy, &allowed_dirs)?
            }
            None => canonical_script
                .parent()
                .ok_or(CustomScriptsError::PathForbidden("missing_script_parent"))?
                .to_path_buf(),
        };

        let _run_slot = self.try_acquire_run_slot()?;
        // Held until the run ends, so on Windows the approved bytes are the executed bytes.
        let _approved_file = if record.permissions.policy == RunPolicy::Confirm {
            let (file, found) = hash_script(&canonical_script).map_err(|err| {
                CustomScriptsError::ExecutionFailed(format!("script unreadable: {}", err.kind()))
            })?;
            if record.script_blake3.as_ref() != Some(&found) {
                self.repin(&record, found, now)?;
                return Err(CustomScriptsError::ConfirmationRequired);
            }
            Some(file)
        } else {
            None
        };

        let mut all_args = Vec::with_capacity(total_args);
        all_args.extend(record.default_args.iter().cloned());
        all_args.extend(req.args.iter().cloned());

        let mut merged_env = record.env.clone();
        for (k, v) in req.env {
            merged_env.insert(k, v);
        }
        if merged_env.len() > MAX_SCRIPT_ENV_KEYS {
            return Err(CustomScriptsError::InvalidInput("too_many_env_vars"));
        }

        let runtime_flags = runtime_permission_flags(
            record.invocation,
            &record.permissions,
            canonical_script.parent(),
            &working_dir,
        );
        let mut cmd = build_shell_free_command(
            &record,
            &canonical_script,
            &working_dir,
            &all_args,
            &merged_env,
            &runtime_flags,
            req.stdin.is_some(),
        );

        let started_at_ms = now.timestamp_millis();
        let start = Instant::now();
        let deadline = start + Duration::from_millis(effective_timeout_ms);

        let (mut child_guard, process_mode) = ChildGuard::spawn_sandboxed(
            &mut cmd,
            SCRIPT_MEMORY_LIMIT_BYTES,
            SCRIPT_MAX_PROCESSES,
            record.permissions.read_only_fs,
        )
        .map_err(|err| {
            let detail = format!("spawn failed: {err}");
            CustomScriptsError::ExecutionFailed(sanitize_stream_text(&detail))
        })?;
        let (enforcement_mode, unenforced) = enforcement(&record, process_mode, &runtime_flags);

        let stdin_pipe = child_guard.child_mut().stdin.take();
        let stdout_pipe = child_guard.child_mut().stdout.take();
        let stderr_pipe = child_guard.child_mut().stderr.take();

        if let (Some(mut pipe), Some(stdin_payload)) = (stdin_pipe, req.stdin) {
            let _ = thread::Builder::new()
                .name("fw-script-stdin".into())
                .spawn(move || {
                    let _ = pipe.write_all(stdin_payload.as_bytes());
                    let _ = pipe.flush();
                });
        }

        let (pipe_tx, pipe_rx) = mpsc::channel::<(bool, Vec<u8>, bool)>();
        spawn_bounded_pipe_reader(stdout_pipe, true, effective_max_output, pipe_tx.clone());
        spawn_bounded_pipe_reader(stderr_pipe, false, effective_max_output, pipe_tx);

        let mut exit_code: Option<i32> = None;
        let mut timed_out = false;
        let poll_interval = Duration::from_millis(SCRIPT_POLL_INTERVAL_MS);

        loop {
            match child_guard.try_wait_exited() {
                Ok(Some(status)) => {
                    exit_code = status.code();
                    break;
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        timed_out = true;
                        break;
                    }
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    thread::sleep(poll_interval.min(remaining));
                }
                Err(err) => {
                    let survivors = child_guard.kill_and_report();
                    if let Some(note) = survivors.note() {
                        eprintln!("custom script {} cleanup: {note}", record.id);
                    }
                    let detail = format!("wait failed: {err}");
                    return Err(CustomScriptsError::ExecutionWaitFailed {
                        detail: sanitize_stream_text(&with_survivor_note(&detail, survivors)),
                        survivors,
                    });
                }
            }
        }

        // Kill the timed-out script, or any grandchildren left after a normal exit.
        let survivors = child_guard.kill_and_report();
        if let Some(note) = survivors.note() {
            eprintln!("custom script {} cleanup: {note}", record.id);
        }
        drop(child_guard);

        let drain_deadline = Instant::now() + Duration::from_millis(SCRIPT_PIPE_DRAIN_GRACE_MS);
        let mut raw_stdout = Vec::new();
        let mut raw_stderr = Vec::new();
        let mut stdout_truncated = false;
        let mut stderr_truncated = false;

        for _ in 0..SCRIPT_PIPE_READER_COUNT {
            let remaining = drain_deadline.saturating_duration_since(Instant::now());
            match pipe_rx.recv_timeout(remaining) {
                Ok((is_stdout, bytes, truncated)) => {
                    if is_stdout {
                        raw_stdout = bytes;
                        stdout_truncated = truncated;
                    } else {
                        raw_stderr = bytes;
                        stderr_truncated = truncated;
                    }
                }
                Err(_) => break,
            }
        }

        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let finished_at_ms =
            started_at_ms.saturating_add(i64::try_from(duration_ms).unwrap_or(i64::MAX));

        let stdout = sanitize_stream_text(&String::from_utf8_lossy(&raw_stdout));
        let stderr = sanitize_stream_text(&String::from_utf8_lossy(&raw_stderr));
        let success = !timed_out && exit_code == Some(0);

        // Best-effort metadata update for last_run_at_ms / last_exit_code.
        if let Ok(_guard) = self.lock_store_write()
            && let Ok(mut doc) = self.load_document_locked()
            && let Some(entry) = doc.scripts.iter_mut().find(|s| s.id == id)
        {
            entry.last_run_at_ms = Some(finished_at_ms);
            entry.last_exit_code = exit_code;
            let _ = self.save_document_locked(&doc);
        }

        Ok(CustomScriptRunResult {
            script_id: record.id,
            invocation: record.invocation,
            exit_code,
            success,
            timed_out,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            duration_ms,
            started_at_ms,
            finished_at_ms,
            survivors,
            enforcement_mode,
            unenforced,
        })
    }

    /// Record new content under a new revision, so no earlier approval covers it.
    fn repin(
        &self,
        seen: &CustomScriptRecord,
        found: String,
        now: DateTime<Utc>,
    ) -> Result<(), CustomScriptsError> {
        let _guard = self.lock_store_write()?;
        let mut doc = self.load_document_locked()?;
        let current =
            |s: &&mut CustomScriptRecord| s.id == seen.id && s.updated_at_ms == seen.updated_at_ms;
        if let Some(entry) = doc.scripts.iter_mut().find(current) {
            entry.script_blake3 = Some(found);
            entry.updated_at_ms = now
                .timestamp_millis()
                .max(seen.updated_at_ms.saturating_add(1));
            self.save_document_locked(&doc)?;
        }
        Ok(())
    }
}
