impl LocalLlm {
    pub(crate) fn respond(&self, action: Action, root: &Path, body: &[u8]) -> Response {
        match self.handle(action, root, body) {
            Ok(status) => json_response(200, &status),
            Err(ApiError(status, code, message)) => {
                json_response(status, &json!({"error": code, "message": message}))
            }
        }
    }

    fn invalidate_status_cache(&self) {
        let mut cache = self
            .status_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cache.generation = cache.generation.wrapping_add(1);
        cache.entry = None;
    }

    fn handle(&self, action: Action, root: &Path, body: &[u8]) -> Result<Value, ApiError> {
        if action != Action::Config && !body.is_empty() {
            return Err(ApiError(
                400,
                "unexpected_body",
                "This action takes no request body.",
            ));
        }
        let config_path = root.join(CONFIG_FILE);
        if action == Action::Status {
            let config_fp = ConfigFingerprint::of(&config_path);
            let cache_gen = {
                let cache = self
                    .status_cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = &cache.entry
                    && entry.root == root
                    && entry.config_fp == config_fp
                    && entry.generation == cache.generation
                    && entry.cached_at.elapsed()
                        < Duration::from_secs(LOCAL_LLM_STATUS_CACHE_TTL_SECS)
                {
                    return Ok(entry.value.clone());
                }
                cache.generation
            };
            // Snapshot managed process state and release the lifecycle mutex BEFORE
            // executing config reads, endpoint probes, or filesystem discovery.
            let (snapshot, child_unverified) = {
                let mut state = self.state.try_lock().map_err(|_| {
                    ApiError(
                        503,
                        "local_llm_busy",
                        "Another Local LLM request is in progress. Try again.",
                    )
                })?;
                let child_unverified = state.refresh_child().is_err();
                (state.snapshot(), child_unverified)
            };
            let config = match load_config(&config_path) {
                Ok(config) => config,
                Err(message) => return Ok(unknown_config_from_snapshot(&snapshot, message)),
            };
            let endpoint = Endpoint::from_config(&config);
            let probe = endpoint.probe();
            let value = status_from_snapshot(root, &snapshot, config, Some(probe), child_unverified);
            let mut cache = self
                .status_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if cache.generation == cache_gen {
                cache.entry = Some(StatusCacheEntry {
                    root: root.to_path_buf(),
                    config_fp,
                    generation: cache_gen,
                    cached_at: Instant::now(),
                    value: value.clone(),
                });
            }
            return Ok(value);
        }

        let mut state = self.state.try_lock().map_err(|_| {
            ApiError(
                503,
                "local_llm_busy",
                "Another Local LLM request is in progress. Try again.",
            )
        })?;
        self.invalidate_status_cache();
        let child_status = state.refresh_child();
        if child_status.is_err() {
            return Err(ApiError(
                503,
                "process_unverified",
                "Orbis could not check the managed process. Try again.",
            ));
        }
        if action == Action::Config {
            if state.managed.is_some() {
                return Err(ApiError(
                    409,
                    "managed_process_active",
                    "Stop the managed Local LLM before saving changes.",
                ));
            }
            if body.len() > MAX_CONFIG_BYTES {
                return Err(ApiError(
                    413,
                    "payload_too_large",
                    "The Local LLM configuration is too large.",
                ));
            }
            let config = parse_config(body)
                .map_err(|message| ApiError(400, "invalid_local_llm_config", message))?;
            for (path, kind) in [
                (config.binary_path.as_deref(), FileKind::Binary),
                (config.model_path.as_deref(), FileKind::Model),
                (
                    config
                        .dflash2
                        .as_ref()
                        .and_then(|s| s.draft_model_path.as_deref()),
                    FileKind::Model,
                ),
            ] {
                // Keep the stable Homebrew link in the saved config. Resolve
                // and revalidate it again at launch after formula upgrades.
                #[cfg(target_os = "macos")]
                if matches!(kind, FileKind::Binary)
                    && path.is_some_and(|p| resolve_brew_link(p, &BREW_PREFIXES).is_some())
                {
                    continue;
                }
                if path.is_some_and(|path| !kind.valid_path(path)) {
                    return Err(ApiError(400, "invalid_local_llm_config", kind.path_error()));
                }
            }
            let encoded = serde_json::to_vec(&config).map_err(|_| {
                ApiError(
                    500,
                    "config_encode_failed",
                    "Could not encode the Local LLM configuration.",
                )
            })?;
            if encoded.len() > MAX_CONFIG_BYTES {
                return Err(ApiError(
                    413,
                    "payload_too_large",
                    "The Local LLM configuration is too large.",
                ));
            }
            ensure_dir_no_reparse(root)
                .and_then(|()| atomic(&config_path, &encoded, None))
                .map_err(|_| {
                    ApiError(503, "config_write_failed", "Could not save local-llm.json.")
                })?;
            state.unexpected_exit = false;
            self.invalidate_status_cache();
            return Ok(status(root, &state, config, None, false));
        }

        // Keep the saved launch endpoint and child handle usable if the configuration
        // was edited or removed by another program while this child was running.
        let stopped_endpoint = if action == Action::Stop && state.managed.is_some() {
            Some(stop_managed(&mut state)?)
        } else {
            None
        };
        let config = match load_config(&config_path) {
            Ok(config) => config,
            Err(message) if stopped_endpoint.is_some() => {
                self.invalidate_status_cache();
                return Ok(unknown_config(&state, message));
            }
            Err(message) => return Err(ApiError(409, "invalid_local_llm_config", message)),
        };
        let endpoint = Endpoint::from_config(&config);
        let probe = if stopped_endpoint == Some(endpoint) {
            Probe::Closed
        } else {
            endpoint.probe()
        };
        let result = match action {
            Action::Start => start(root, &mut state, config, endpoint, probe),
            Action::Stop if probe != Probe::Closed && stopped_endpoint.is_none() => {
                Err(unmanaged_port_error(probe))
            }
            _ => Ok(status(
                root,
                &state,
                config,
                Some(probe),
                child_status.is_err(),
            )),
        };
        self.invalidate_status_cache();
        result
    }
}

fn parse_config(bytes: &[u8]) -> Result<Config, &'static str> {
    let config: Config = serde_json::from_slice(bytes)
        .map_err(|_| "Use a JSON object with valid Local LLM configuration fields.")?;
    config.validate()?;
    Ok(config)
}

fn load_config(path: &Path) -> Result<Config, &'static str> {
    match read(path, MAX_CONFIG_BYTES) {
        Ok(bytes) => parse_config(fw_core::json::strip_utf8_bom(&bytes)).map_err(
            |_| "local-llm.json is invalid. Open Configuration and save corrected values.",
        ),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(_) => Err("Could not read local-llm.json. Check its location, permissions, and size."),
    }
}

fn status(
    root: &Path,
    state: &State,
    config: Config,
    probe: Option<Probe>,
    child_unverified: bool,
) -> Value {
    status_from_snapshot(root, &state.snapshot(), config, probe, child_unverified)
}

fn status_from_snapshot(
    root: &Path,
    state: &StateSnapshot,
    config: Config,
    probe: Option<Probe>,
    child_unverified: bool,
) -> Value {
    let endpoint = Endpoint::from_config(&config);
    let probe = probe.unwrap_or_else(|| endpoint.probe());
    let managed = state.managed.as_ref();
    let (status, message) = if child_unverified {
        ("unknown", Some("Could not check the managed process."))
    } else if managed.is_some_and(|process| process.endpoint != endpoint) {
        (
            "unknown",
            Some(
                "The saved endpoint changed while the server was running. Stop the managed server before restarting.",
            ),
        )
    } else {
        match (probe, managed.is_some()) {
            (Probe::Healthy, _) => ("running", None),
            (Probe::Closed | Probe::Loading, true) => ("starting", None),
            (Probe::Closed, false) => (
                "stopped",
                state.unexpected_exit.then_some("The local server exited with an error. Check the selected runtime and model before retrying."),
            ),
            (Probe::Loading, false) => ("unknown", Some("A server started outside Orbis is loading a model.")),
            (Probe::Unverified, _) => ("unknown", Some("Could not verify local server health on the configured port.")),
        }
    };
    let selected = colibri::profile(root, &config);
    let (files, binary_configured, model_configured) = match &selected {
        Ok(Some(profile)) => (profile.files(), true, true),
        Ok(None) => {
            let files = Files::resolve(root, &config);
            let binary = files
                .binary
                .as_deref()
                .is_some_and(|p| FileKind::Binary.valid_path(p));
            let model = files
                .model
                .as_deref()
                .is_some_and(|p| FileKind::Model.valid_path(p));
            (files, binary, model)
        }
        Err(_) => (
            Files {
                binary: None,
                model: None,
            },
            false,
            false,
        ),
    };
    let stopped = status == "stopped";
    let launch = selected
        .as_ref()
        .map_err(|error| error.2)
        .and_then(|profile| {
            if stopped && let Some(profile) = profile {
                profile.command().map_err(|error| error.2)?;
            }
            Ok(())
        });
    let message = if stopped && let Err(reason) = &launch {
        Some(*reason)
    } else {
        message
    };
    let runtime = managed
        .map(|process| process.runtime)
        .or_else(|| (stopped && matches!(selected, Ok(Some(_)))).then_some(colibri::RUNTIME));
    // A launch setting cannot identify a server started outside Orbis.
    let model_name = match managed {
        Some(process) => Some(process.model_name.as_str()),
        None if !stopped => None,
        None if runtime == Some(colibri::RUNTIME) => Some(colibri::MODEL),
        None => config
            .alias
            .as_deref()
            .or_else(|| files.model.as_deref()?.file_stem()?.to_str()),
    };
    json!({
        "status": status,
        "external": managed.is_none() && matches!(probe, Probe::Healthy | Probe::Loading),
        "message": message,
        "managed_pid": managed.map(|process| process.pid),
        "started_at": managed.map(|process| process.started_at),
        "port": config.port,
        "model_name": model_name,
        "runtime": runtime,
        "model_label": (runtime == Some(colibri::RUNTIME)).then_some("Qwen4 35B A3B · Colibri"),
        "can_start": stopped && launch.is_ok(),
        "binary_configured": binary_configured,
        "model_configured": model_configured,
        "resolved_binary_path": files.binary,
        "resolved_model_path": files.model,
        "config": config,
    })
}

fn unknown_config(state: &State, message: &'static str) -> Value {
    unknown_config_from_snapshot(&state.snapshot(), message)
}

fn unknown_config_from_snapshot(state: &StateSnapshot, message: &'static str) -> Value {
    let managed = state.managed.as_ref();
    json!({
        "status": "unknown",
        "message": message,
        "managed_pid": managed.map(|process| process.pid),
        "started_at": managed.map(|process| process.started_at),
        "port": managed.map(|process| process.endpoint.address.port()),
        "model_name": managed.map(|process| process.model_name.as_str()),
        "binary_configured": null,
        "model_configured": null,
        "config": null,
    })
}

fn unmanaged_port_error(probe: Probe) -> ApiError {
    let message = if probe == Probe::Unverified {
        "Orbis could not verify the port is free. Check what is using it or choose a different port."
    } else {
        "This server was started outside Orbis. Stop it from its original launcher or choose a different port."
    };
    ApiError(409, "port_not_verified_free", message)
}

fn start(
    root: &Path,
    state: &mut State,
    config: Config,
    endpoint: Endpoint,
    probe: Probe,
) -> Result<Value, ApiError> {
    if let Some(managed) = &state.managed
        && managed.endpoint != endpoint
    {
        return Err(ApiError(
            409,
            "managed_process_active",
            "Stop the managed Local LLM before starting on another port.",
        ));
    }
    let already_running = probe == Probe::Healthy;
    if !already_running && state.managed.is_none() {
        if probe != Probe::Closed {
            return Err(unmanaged_port_error(probe));
        }
        let (mut command, runtime, model_name) = match colibri::profile(root, &config)? {
            Some(profile) => (
                profile.command()?,
                colibri::RUNTIME,
                colibri::MODEL.to_owned(),
            ),
            None => llama_launch(root, &config, endpoint)?,
        };
        let mut child = ChildGuard::spawn_in_tree(&mut command).map_err(|_| {
            ApiError(
                503,
                "launch_failed",
                "Could not start the configured local server.",
            )
        })?;
        state.managed = Some(Managed {
            pid: child.child_mut().id(),
            child,
            endpoint,
            started_at: Utc::now(),
            model_name,
            runtime,
        });
        state.unexpected_exit = false;
    }
    let mut result = status(root, state, config, Some(probe), false);
    result["already_running"] = json!(already_running);
    Ok(result)
}

fn llama_launch(
    root: &Path,
    config: &Config,
    endpoint: Endpoint,
) -> Result<(Command, &'static str, String), ApiError> {
    let files = Files::resolve(root, config);
    let binary = files
        .binary
        .as_deref()
        .filter(|path| FileKind::Binary.valid_path(path))
        .ok_or(ApiError(
            409,
            "binary_missing",
            FileKind::Binary.path_error(),
        ))?;
    let model = files
        .model
        .as_deref()
        .filter(|path| FileKind::Model.valid_path(path))
        .ok_or(ApiError(409, "model_missing", FileKind::Model.path_error()))?;
    let mut command = build_command(binary, model, config, endpoint);
    dflash2::configure(&mut command, config, || dflash2::probe(binary))?;
    let name = config.alias.clone().unwrap_or_else(|| {
        model
            .file_stem()
            .unwrap_or(model.as_os_str())
            .to_string_lossy()
            .into_owned()
    });
    Ok((command, "llama.cpp", name))
}

fn build_command(binary: &Path, model: &Path, config: &Config, endpoint: Endpoint) -> Command {
    let mut command = server_command(binary);
    command
        .arg("--model")
        .arg(model)
        .arg("--host")
        .arg(endpoint.address.ip().to_string())
        .arg("--port")
        .arg(endpoint.address.port().to_string())
        .args(&config.extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(alias) = &config.alias {
        command.arg("--alias").arg(alias);
    }
    command
}

// The capability probe and managed launch must see the same sanitized environment.
fn server_command(binary: &Path) -> Command {
    let mut command = fw_core::child_env::command(binary, fw_core::child_env::Child::LlamaServer);
    for (key, _) in std::env::vars_os() {
        if key
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("LLAMA_ARG_")
        {
            command.env_remove(key);
        }
    }
    command
}

fn stop_managed(state: &mut State) -> Result<Endpoint, ApiError> {
    let managed = state.managed.as_mut().expect("managed child checked");
    let endpoint = managed.endpoint;
    let deadline = Instant::now() + Duration::from_millis(LOCAL_LLM_STOP_TIMEOUT_MS);
    let stop_error = || {
        ApiError(
            503,
            "stop_failed",
            "Could not stop the managed local server. Try again.",
        )
    };
    managed.child.terminate_tree();
    while Instant::now() < deadline {
        if let Some(process) = &mut state.managed
            && process
                .child
                .try_wait_exited()
                .map_err(|_| stop_error())?
                .is_some()
        {
            state.managed = None;
            state.unexpected_exit = false;
        }
        if state.managed.is_none()
            && matches!(
                endpoint.connect(
                    deadline
                        .min(Instant::now() + Duration::from_millis(LOCAL_LLM_HEALTH_TIMEOUT_MS))
                ),
                Ok(None)
            )
        {
            return Ok(endpoint);
        }
        thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(STOP_POLL_INTERVAL_MS)),
        );
    }
    Err(ApiError(
        503,
        "stop_unverified",
        "Could not confirm the process exited and released its port. Check the port before starting again.",
    ))
}
