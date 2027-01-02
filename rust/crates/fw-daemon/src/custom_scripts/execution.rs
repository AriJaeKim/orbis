impl CustomScriptsStore {
    fn try_acquire_run_slot(&self) -> Result<ActiveRunGuard, CustomScriptsError> {
        let mut cur = self.active_runs.load(Ordering::Acquire);
        loop {
            if cur >= MAX_CONCURRENT_SCRIPT_RUNS {
                return Err(CustomScriptsError::ConcurrencyLimit);
            }
            match self.active_runs.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(ActiveRunGuard(Arc::clone(&self.active_runs))),
                Err(observed) => cur = observed,
            }
        }
    }

    fn lock_store(&self) -> Result<std::sync::MutexGuard<'_, ()>, CustomScriptsError> {
        self.lock
            .lock()
            .map_err(|_| CustomScriptsError::StoreUnavailable("store mutex poisoned".into()))
    }

    fn lock_store_write(&self) -> Result<StoreWriteGuard<'_>, CustomScriptsError> {
        let mutex = self.lock_store()?;
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let sidecar =
            fw_core::storage::lock_sidecar(&self.lock_path, STORE_LOCK_WAIT, STORE_LOCK_POLL).map_err(unavailable)?;
        Ok(StoreWriteGuard {
            _sidecar: sidecar,
            _mutex: mutex,
        })
    }

    fn default_document(&self) -> CustomScriptsDocument {
        CustomScriptsDocument {
            schema_version: CUSTOM_SCRIPTS_SCHEMA_VERSION,
            allowed_dirs: vec![self.default_scripts_dir.to_string_lossy().into_owned()],
            scripts: Vec::new(),
        }
    }

    fn load_document_locked(&self) -> Result<CustomScriptsDocument, CustomScriptsError> {
        verify_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let exists = regular_exists_no_follow(&self.file_path).map_err(unavailable)?;
        if !exists {
            return Ok(self.default_document());
        }
        let bytes = read(&self.file_path, MAX_SCRIPT_FILE_BYTES).map_err(unavailable)?;
        let val = parse_strict(&bytes, Limits::default()).map_err(unavailable)?;
        let doc: CustomScriptsDocument = serde_json::from_value(val).map_err(unavailable)?;
        if doc.schema_version != CUSTOM_SCRIPTS_SCHEMA_VERSION {
            return Err(CustomScriptsError::StoreUnavailable(format!(
                "unsupported schema_version {}",
                doc.schema_version
            )));
        }
        for script in &doc.scripts {
            validate_env_map(&script.env).map_err(|e| {
                CustomScriptsError::StoreUnavailable(format!(
                    "invalid stored env for script '{}': {e}",
                    script.id
                ))
            })?;
            validate_env_passthrough(&script.permissions.allow_env_passthrough).map_err(|e| {
                CustomScriptsError::StoreUnavailable(format!(
                    "invalid stored allow_env_passthrough for script '{}': {e}",
                    script.id
                ))
            })?;
        }
        Ok(doc)
    }

    fn save_document_locked(&self, doc: &CustomScriptsDocument) -> Result<(), CustomScriptsError> {
        ensure_dir_no_reparse(&self.state_dir).map_err(unavailable)?;
        let bytes = serde_json::to_vec_pretty(doc).map_err(unavailable)?;
        atomic(&self.file_path, &bytes, None)
            .map_err(unavailable)
    }
}

fn spawn_bounded_pipe_reader<R>(
    pipe: Option<R>,
    is_stdout: bool,
    max_bytes: usize,
    tx: mpsc::Sender<(bool, Vec<u8>, bool)>,
) where
    R: Read + Send + 'static,
{
    let Some(mut reader) = pipe else {
        let _ = tx.send((is_stdout, Vec::new(), false));
        return;
    };
    let name = if is_stdout { "fw-script-stdout" } else { "fw-script-stderr" };
    let tx_worker = tx.clone();
    if thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut captured = Vec::new();
            let mut truncated = false;
            let mut buf = [0u8; SCRIPT_READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if captured.len() < max_bytes {
                            let take = (max_bytes - captured.len()).min(n);
                            captured.extend_from_slice(&buf[..take]);
                            if take < n {
                                truncated = true;
                            }
                        } else {
                            truncated = true;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = tx_worker.send((is_stdout, captured, truncated));
        })
        .is_err()
    {
        let _ = tx.send((is_stdout, Vec::new(), false));
    }
}

fn unavailable(err: impl fmt::Display) -> CustomScriptsError {
    CustomScriptsError::StoreUnavailable(err.to_string())
}

/// Open `path` and hash it. On Windows the returned handle keeps the content fixed; elsewhere
/// a writer can still change the file between this check and the interpreter reading it.
fn hash_script(path: &Path) -> io::Result<(fs::File, String)> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, FILE_SHARE_READ);
    let (mut file, _) = crate::storage::regular(path, &mut options)?;
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut file, &mut hasher)?;
    Ok((file, hasher.finalize().to_hex().to_string()))
}

/// The pin to store. `None` (file absent or unreadable) makes the first run ask again.
fn content_pin(policy: RunPolicy, path: &Path) -> Option<String> {
    (policy == RunPolicy::Confirm).then(|| hash_script(path).ok())?.map(|(_, hash)| hash)
}

/// Whether `node --version` output names a release with the stable `--permission` flag, and
/// whether that release also gates the network behind `--allow-net`.
fn node_permission_support(version: &str) -> (bool, bool) {
    let mut parts = version.trim().trim_start_matches('v').split('.').map(str::parse::<u32>);
    let (Some(Ok(major)), Some(Ok(minor))) = (parts.next(), parts.next()) else {
        return (false, false);
    };
    (major >= 24 || (major == 23 && minor >= 5) || (major == 22 && minor >= 13), major >= 25)
}

fn probe_node_version() -> Option<String> {
    let mut cmd = child_env::command("node", child_env::Child::Tool);
    probe_stdout(cmd.arg("--version"), NODE_PROBE_TIMEOUT)
}

/// What `cmd` prints if it succeeds within `timeout`. Its process tree is gone on return.
fn probe_stdout(cmd: &mut Command, timeout: Duration) -> Option<String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let mut guard = ChildGuard::spawn_in_tree(cmd).ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match guard.try_wait_exited().ok()? {
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(SCRIPT_POLL_INTERVAL_MS)),
            // On a timeout, dropping the guard kills and reaps the tree.
            exited => break exited?,
        }
    };
    guard.kill_and_wait();
    let mut text = String::new();
    guard.child_mut().stdout.take()?.read_to_string(&mut text).ok()?;
    status.success().then_some(text)
}

fn node_permission_flags_for_version(
    version: &str,
    perms: &ScriptPermissions,
    script_dir: Option<&Path>,
    working_dir: &Path,
) -> Vec<String> {
    let (supported, gates_network) = node_permission_support(version);
    if !supported {
        return Vec::new();
    }
    let mut flags = vec!["--permission".to_owned()];
    let mut allowed_read_dirs = Vec::new();
    for candidate in script_dir.into_iter().chain(std::iter::once(working_dir)) {
        let cleaned = crate::cli_paths::strip_windows_verbatim_prefix(candidate.to_path_buf());
        if !cleaned.as_os_str().is_empty() && !allowed_read_dirs.contains(&cleaned) {
            allowed_read_dirs.push(cleaned);
        }
    }
    for dir in allowed_read_dirs {
        flags.push(format!("--allow-fs-read={}", dir.to_string_lossy()));
    }
    if gates_network && perms.allow_network {
        flags.push("--allow-net".to_owned());
    }
    flags
}

/// Flags that make the runtime itself enforce the permissions. Deno starts from deny-all,
/// so only grants need a flag; `.` is the working directory. Child processes stay denied.
/// Node's `--allow-fs-read` is scoped strictly to the script and working directories.
fn runtime_permission_flags(
    invocation: InvocationMethod,
    perms: &ScriptPermissions,
    script_dir: Option<&Path>,
    working_dir: &Path,
) -> Vec<String> {
    match invocation {
        InvocationMethod::Deno => {
            let net = if perms.allow_network { "--allow-net" } else { "--cached-only" };
            let mut flags = vec![
                "--deny-run".to_owned(),
                "--deny-ffi".to_owned(),
                net.to_owned(),
            ];
            if !perms.read_only_fs {
                flags.extend(["--allow-read=.".to_owned(), "--allow-write=.".to_owned()]);
            }
            flags
        }
        InvocationMethod::Node if perms.read_only_fs => probe_node_version()
            .map(|v| node_permission_flags_for_version(&v, perms, script_dir, working_dir))
            .unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// What actually contained a run, and which denied permissions nothing enforced.
fn enforcement(
    record: &CustomScriptRecord,
    process_mode: &str,
    runtime_flags: &[String],
) -> (String, Vec<String>) {
    let by_runtime = !runtime_flags.is_empty();
    let mode = if by_runtime {
        format!("{process_mode}+{}_permissions", record.invocation.as_str())
    } else {
        process_mode.to_owned()
    };
    let mut unenforced = Vec::new();
    if !record.permissions.allow_network && record.invocation != InvocationMethod::Deno {
        unenforced.push("network".to_owned());
    }
    if record.permissions.read_only_fs && !cfg!(windows) && !by_runtime {
        unenforced.push("filesystem".to_owned());
    }
    let has_node_perm = runtime_flags.iter().any(|flag| flag == "--permission");
    let has_wildcard_read = runtime_flags
        .iter()
        .any(|flag| flag == "--allow-fs-read=*");
    if record.invocation == InvocationMethod::Node
        && record.permissions.read_only_fs
        && (!has_node_perm || has_wildcard_read)
    {
        unenforced.push("filesystem_read".to_owned());
    }
    (mode, unenforced)
}

#[cfg(windows)]
fn python_executable() -> &'static str {
    "python"
}

#[cfg(not(windows))]
fn python_executable() -> &'static str {
    "python3"
}

fn generate_script_id() -> Result<String, CustomScriptsError> {
    let raw = nonce().map_err(unavailable)?;
    Ok(format!("{SCRIPT_ID_PREFIX}{}", &raw[..GENERATED_ID_HEX_LEN]))
}

/// Validate a script identifier (`[A-Za-z0-9_-]`, non-empty, not reserved `"config"`).
pub fn validate_script_id(id: &str) -> Result<(), CustomScriptsError> {
    if id.is_empty() || id.len() > MAX_SCRIPT_ID_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_script_id"));
    }
    if id.eq_ignore_ascii_case(RESERVED_CONFIG_SEGMENT) {
        return Err(CustomScriptsError::InvalidInput("reserved_script_id"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_script_id"));
    }
    Ok(())
}

fn validate_name(name: &str) -> Result<(), CustomScriptsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCRIPT_NAME_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_script_name"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CustomScriptsError::InvalidInput("invalid_script_name"));
    }
    Ok(())
}

fn validate_description(description: &str) -> Result<(), CustomScriptsError> {
    if description.len() > MAX_SCRIPT_DESCRIPTION_LEN {
        return Err(CustomScriptsError::InvalidInput("description_too_long"));
    }
    if description
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_description"));
    }
    Ok(())
}

fn validate_args(args: &[String]) -> Result<(), CustomScriptsError> {
    if args.len() > MAX_SCRIPT_ARGS {
        return Err(CustomScriptsError::InvalidInput("too_many_args"));
    }
    for arg in args {
        if arg.len() > MAX_SCRIPT_ARG_LEN || arg.bytes().any(|b| b == 0) {
            return Err(CustomScriptsError::InvalidInput("invalid_script_arg"));
        }
    }
    Ok(())
}

fn is_forbidden_env_key(key: &str) -> bool {
    FORBIDDEN_ENV_KEYS
        .iter()
        .any(|forbidden| key.eq_ignore_ascii_case(forbidden))
        || key
            .get(..FW_SCRIPT_ENV_PREFIX.len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(FW_SCRIPT_ENV_PREFIX))
}

fn validate_env_key(key: &str) -> Result<(), CustomScriptsError> {
    if key.is_empty() || key.len() > MAX_SCRIPT_ENV_KEY_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_env_key"));
    }
    let first = key.as_bytes()[0];
    if !(first.is_ascii_alphabetic() || first == b'_')
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(CustomScriptsError::InvalidInput("invalid_env_key"));
    }
    if secrets::is_forbidden_secret_field(key) {
        return Err(CustomScriptsError::InvalidInput("forbidden_secret_env_key"));
    }
    if is_forbidden_env_key(key) {
        return Err(CustomScriptsError::InvalidInput("forbidden_env_key"));
    }
    Ok(())
}

fn validate_env_passthrough(keys: &[String]) -> Result<(), CustomScriptsError> {
    if keys.len() > MAX_ENV_PASSTHROUGH_KEYS {
        return Err(CustomScriptsError::InvalidInput(
            "too_many_env_passthrough_keys",
        ));
    }
    for key in keys {
        validate_env_key(key)?;
    }
    Ok(())
}

fn validate_env_map(env: &BTreeMap<String, String>) -> Result<(), CustomScriptsError> {
    if env.len() > MAX_SCRIPT_ENV_KEYS {
        return Err(CustomScriptsError::InvalidInput("too_many_env_vars"));
    }
    for (key, value) in env {
        validate_env_key(key)?;
        if value.len() > MAX_SCRIPT_ENV_VALUE_LEN || value.bytes().any(|b| b == 0) {
            return Err(CustomScriptsError::InvalidInput("invalid_env_value"));
        }
        if secrets::looks_like_raw_secret(value, false) || secrets::has_url_credentials(value) {
            return Err(CustomScriptsError::InvalidInput("secret_env_value_rejected"));
        }
    }
    Ok(())
}

fn validate_timeout_ms(timeout_ms: u64) -> Result<(), CustomScriptsError> {
    if !(MIN_SCRIPT_TIMEOUT_MS..=MAX_SCRIPT_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(CustomScriptsError::InvalidInput("invalid_timeout_ms"));
    }
    Ok(())
}

fn validate_max_output_bytes(max_output_bytes: usize) -> Result<(), CustomScriptsError> {
    if !(MIN_SCRIPT_MAX_OUTPUT_BYTES..=MAX_SCRIPT_MAX_OUTPUT_BYTES).contains(&max_output_bytes) {
        return Err(CustomScriptsError::InvalidInput("invalid_max_output_bytes"));
    }
    Ok(())
}

fn validate_permissions(
    perms: &ScriptPermissions,
    allowed_dirs: &[String],
) -> Result<(), CustomScriptsError> {
    validate_timeout_ms(perms.timeout_ms)?;
    validate_max_output_bytes(perms.max_output_bytes)?;
    validate_env_passthrough(&perms.allow_env_passthrough)?;
    if let Some(wd) = &perms.working_dir {
        resolve_and_validate_working_dir(wd, perms.policy, allowed_dirs)?;
    }
    Ok(())
}

fn reject_path_syntax(raw: &str) -> Result<(), CustomScriptsError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SCRIPT_PATH_LEN {
        return Err(CustomScriptsError::InvalidInput("invalid_path"));
    }
    if trimmed.bytes().any(|b| b == 0) {
        return Err(CustomScriptsError::InvalidInput("invalid_path"));
    }
    if Path::new(trimmed)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CustomScriptsError::PathForbidden("path_traversal_rejected"));
    }
    Ok(())
}
