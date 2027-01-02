fn validate_allowed_dirs(dirs: &[String]) -> Result<Vec<String>, CustomScriptsError> {
    if dirs.len() > MAX_ALLOWED_DIRS {
        return Err(CustomScriptsError::InvalidInput("too_many_allowed_dirs"));
    }
    let mut out = Vec::with_capacity(dirs.len());
    for raw in dirs {
        reject_path_syntax(raw)?;
        let trimmed = raw.trim();
        let path = Path::new(trimmed);
        if !path.is_absolute() {
            return Err(CustomScriptsError::InvalidInput(
                "allowed_dir_must_be_absolute",
            ));
        }
        verify_dir_no_reparse(path)
            .map_err(|_| CustomScriptsError::PathForbidden("redirected_allowed_dir"))?;
        let canonical_or_clean = normalize_existing_or_lexical(path)?;
        let as_str = canonical_or_clean.to_string_lossy().into_owned();
        if !out.contains(&as_str) {
            out.push(as_str);
        }
    }
    Ok(out)
}

/// Normalize `path` by canonicalizing the deepest existing ancestor (which MUST already
/// have been verified free of symlinks/reparse points) and re-appending remaining normal
/// components. This gives OS-consistent casing/prefixes on Windows without following links.
fn normalize_existing_or_lexical(path: &Path) -> Result<PathBuf, CustomScriptsError> {
    let mut existing = path.to_path_buf();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            return Ok(path.to_path_buf());
        };
        tail.push(name.to_os_string());
        if !existing.pop() {
            return Ok(path.to_path_buf());
        }
    }
    let mut base = fs::canonicalize(&existing)
        .map_err(|_| CustomScriptsError::PathForbidden("path_canonicalize_failed"))?;
    for part in tail.into_iter().rev() {
        base.push(part);
    }
    Ok(base)
}

fn is_contained_in_allowed_dirs(
    normalized_target: &Path,
    allowed_dirs: &[String],
) -> Result<bool, CustomScriptsError> {
    for dir_str in allowed_dirs {
        let dir_path = Path::new(dir_str);
        verify_dir_no_reparse(dir_path)
            .map_err(|_| CustomScriptsError::PathForbidden("redirected_allowed_dir"))?;
        let normalized_dir = normalize_existing_or_lexical(dir_path)?;
        if normalized_target.starts_with(&normalized_dir) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn validate_direct_executable_safety(path: &Path) -> Result<(), CustomScriptsError> {
    if let Some(name) = crate::subprocess_runner::normalized_win32_file_name(path) {
        let normalized = Path::new(name);
        if let Some(ext) = normalized.extension().and_then(|e| e.to_str()) {
            let lower_ext = ext.to_ascii_lowercase();
            if FORBIDDEN_SHELL_EXTENSIONS.contains(&lower_ext.as_str()) {
                return Err(CustomScriptsError::PathForbidden(
                    "shell_script_extension_forbidden",
                ));
            }
        }
        if let Some(stem) = normalized.file_stem().and_then(|s| s.to_str()) {
            let lower_stem = stem.to_ascii_lowercase();
            if FORBIDDEN_SHELL_PROGRAMS.contains(&lower_stem.as_str()) {
                return Err(CustomScriptsError::PathForbidden("shell_binary_forbidden"));
            }
        }
    }
    if crate::subprocess_runner::has_invalid_win32_path_component(path) {
        return Err(CustomScriptsError::PathForbidden(
            "invalid_win32_path_component",
        ));
    }
    Ok(())
}

fn resolve_and_validate_script_path(
    raw: &str,
    policy: RunPolicy,
    allowed_dirs: &[String],
    invocation: InvocationMethod,
    require_exists: bool,
) -> Result<PathBuf, CustomScriptsError> {
    reject_path_syntax(raw)?;
    if allowed_dirs.is_empty() {
        return Err(CustomScriptsError::PathForbidden("no_allowed_dirs"));
    }

    let trimmed = raw.trim();
    let candidate = {
        let p = Path::new(trimmed);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&allowed_dirs[0]).join(p)
        }
    };

    // Double-check the joined path has no `..` components.
    if candidate
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CustomScriptsError::PathForbidden("path_traversal_rejected"));
    }

    verify_parent_no_reparse(&candidate)
        .map_err(|_| CustomScriptsError::PathForbidden("redirected_script_parent"))?;

    if require_exists {
        verify_file_no_reparse(&candidate)
            .map_err(|_| CustomScriptsError::PathForbidden("script_file_invalid_or_missing"))?;
    } else {
        match regular_exists_no_follow(&candidate) {
            Ok(_) => {}
            Err(_) => {
                return Err(CustomScriptsError::PathForbidden(
                    "redirected_or_non_regular_script",
                ));
            }
        }
    }

    let normalized = normalize_existing_or_lexical(&candidate)?;
    if policy != RunPolicy::Unrestricted
        && !is_contained_in_allowed_dirs(&normalized, allowed_dirs)?
    {
        return Err(CustomScriptsError::PathForbidden(
            "script_outside_allowed_dirs",
        ));
    }

    if invocation == InvocationMethod::Direct {
        validate_direct_executable_safety(&candidate)?;
        validate_direct_executable_safety(&normalized)?;
    }

    Ok(normalized)
}

fn resolve_and_validate_working_dir(
    raw: &str,
    policy: RunPolicy,
    allowed_dirs: &[String],
) -> Result<PathBuf, CustomScriptsError> {
    reject_path_syntax(raw)?;
    if allowed_dirs.is_empty() {
        return Err(CustomScriptsError::PathForbidden("no_allowed_dirs"));
    }
    let candidate = {
        let p = Path::new(raw.trim());
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            Path::new(&allowed_dirs[0]).join(p)
        }
    };
    verify_dir_no_reparse(&candidate)
        .map_err(|_| CustomScriptsError::PathForbidden("redirected_working_dir"))?;
    let normalized = normalize_existing_or_lexical(&candidate)?;
    if policy != RunPolicy::Unrestricted
        && !is_contained_in_allowed_dirs(&normalized, allowed_dirs)?
    {
        return Err(CustomScriptsError::PathForbidden(
            "working_dir_outside_allowed_dirs",
        ));
    }
    let meta = fs::symlink_metadata(&candidate).map_err(|e| {
        if e.kind() == io::ErrorKind::NotFound {
            CustomScriptsError::InvalidInput("working_dir_not_found")
        } else {
            CustomScriptsError::PathForbidden("working_dir_invalid")
        }
    })?;
    if !meta.file_type().is_dir() {
        return Err(CustomScriptsError::InvalidInput(
            "working_dir_not_a_directory",
        ));
    }
    Ok(normalized)
}

fn map_store_err(err: CustomScriptsError) -> Response {
    let (status, code) = err.http_status_and_code();
    if let CustomScriptsError::ExecutionWaitFailed { survivors, .. } = err
        && let Some(note) = survivors.note()
    {
        return json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": { "code": code, "message": note },
                "survivors": survivors,
            }),
        );
    }
    error(status, code)
}

fn parse_json_body<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Response> {
    let val = parse_strict(bytes, Limits::default()).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(val).map_err(|_| error(400, "invalid_json"))
}

/// HTTP responder for `GET`/`HEAD`/`POST /v1/custom-scripts`.
pub(crate) fn respond_scripts_collection(
    head: &Head,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.list() {
            Ok((config, scripts)) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "allowed_dirs": config.allowed_dirs,
                    "default_scripts_dir": config.default_scripts_dir,
                    "count": scripts.len(),
                    "scripts": scripts,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "POST" => {
            let req: CreateCustomScriptRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.create(req, now) {
                Ok(script) => json_response(
                    201,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "script": script,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(COLLECTION_ALLOW)),
    }
}

/// HTTP responder for `GET`/`HEAD`/`PUT /v1/custom-scripts/config`.
pub(crate) fn respond_scripts_config(head: &Head, store: Option<&CustomScriptsStore>) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.config() {
            Ok(config) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "allowed_dirs": config.allowed_dirs,
                    "default_scripts_dir": config.default_scripts_dir,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "PUT" => {
            let req: UpdateScriptsConfigRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.set_allowed_dirs(req.allowed_dirs) {
                Ok(config) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "allowed_dirs": config.allowed_dirs,
                        "default_scripts_dir": config.default_scripts_dir,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(CONFIG_ALLOW)),
    }
}

/// HTTP responder for `GET`/`HEAD`/`PUT`/`PATCH`/`DELETE /v1/custom-scripts/{id}`.
pub(crate) fn respond_script_item(
    head: &Head,
    id: &str,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => match store.get(id) {
            Ok(script) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "script": script,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        "PUT" | "PATCH" => {
            let req: UpdateCustomScriptRequest = match parse_json_body(head.body) {
                Ok(req) => req,
                Err(resp) => return resp,
            };
            match store.update(id, req, now) {
                Ok(script) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "script": script,
                    }),
                ),
                Err(err) => map_store_err(err),
            }
        }
        "DELETE" => match store.delete(id) {
            Ok(script) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "deleted": true,
                    "script": script,
                }),
            ),
            Err(err) => map_store_err(err),
        },
        _ => error_with_allow(405, "method_not_allowed", Some(ITEM_ALLOW)),
    }
}

/// HTTP responder for `POST /v1/custom-scripts/{id}/run`.
pub(crate) fn respond_script_run(
    head: &Head,
    id: &str,
    store: Option<&CustomScriptsStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "script_store_unavailable");
    };
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some(RUN_ALLOW));
    }
    let req = if head.body.is_empty() {
        RunCustomScriptRequest::default()
    } else {
        match parse_json_body::<RunCustomScriptRequest>(head.body) {
            Ok(parsed) => parsed,
            Err(resp) => return resp,
        }
    };
    match store.run(id, req, now) {
        Ok(result) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "result": result,
            }),
        ),
        Err(err) => map_store_err(err),
    }
}
