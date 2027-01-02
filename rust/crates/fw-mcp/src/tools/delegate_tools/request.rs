/// Load the loopback endpoint from `<daemon_dir>/http_port` + `http_token`,
/// falling back to `<daemon_dir>/local-api.json` written by `fw-daemon`.
/// The host is always `127.0.0.1`; nothing in the files can redirect the connection elsewhere.
pub fn load_endpoint(daemon_dir: &Path) -> Result<DaemonEndpoint, &'static str> {
    match read_small_text(&daemon_dir.join(HTTP_PORT_FILE), MAX_PORT_FILE_BYTES) {
        Ok(port_text) => {
            let port = Some(port_text.as_str())
                .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u16>().ok())
                .filter(|&port| port >= MIN_TCP_PORT)
                .ok_or("invalid_http_port")?;
            let token = read_small_text(&daemon_dir.join(HTTP_TOKEN_FILE), MAX_TOKEN_FILE_BYTES)?;
            if !valid_bearer_token(&token) {
                return Err("invalid_bearer_token");
            }
            Ok(DaemonEndpoint {
                addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
                token,
            })
        }
        Err("daemon_unconfigured") => load_endpoint_from_local_api(&daemon_dir.join(LOCAL_API_FILE)),
        Err(reason) => Err(reason),
    }
}

fn load_endpoint_from_local_api(path: &Path) -> Result<DaemonEndpoint, &'static str> {
    let read = read_bytes(path, None, MAX_LOCAL_API_BYTES);
    let Some(bytes) = read.bytes else {
        return Err(match read.state {
            SourceState::Missing => "daemon_unconfigured",
            SourceState::UnsafePath => "daemon_config_unsafe_path",
            _ => "daemon_config_unreadable",
        });
    };
    let value = parse_strict_bytes(&bytes, MAX_FILE_JSON_DEPTH)
        .map_err(|_| "daemon_config_unreadable")?;
    let port_u64 = value
        .get("http_port")
        .and_then(Value::as_u64)
        .ok_or("daemon_http_disabled")?;
    let port = u16::try_from(port_u64)
        .ok()
        .filter(|&p| p >= MIN_TCP_PORT)
        .ok_or("invalid_http_port")?;
    let token = value
        .get("token")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| valid_bearer_token(t))
        .ok_or("invalid_bearer_token")?
        .to_owned();
    Ok(DaemonEndpoint {
        addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        token,
    })
}

fn reject_unknown_args(args: &Map<String, Value>, allowed: &[&str]) -> Result<(), BadArguments> {
    if args.keys().all(|key| allowed.contains(&key.as_str())) {
        Ok(())
    } else {
        Err(BadArguments("unknown argument".to_owned()))
    }
}

/// Whether `id` matches `^[A-Za-z0-9._-]{1,128}$` and contains no `..` (safe as a path segment).
pub fn is_safe_id(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !id.contains("..")
        && id != "."
}

fn required_id(args: &Map<String, Value>, key: &str) -> Result<String, BadArguments> {
    match args.get(key).and_then(Value::as_str) {
        Some(id) if is_safe_id(id) => Ok(id.to_owned()),
        _ => Err(BadArguments(format!(
            "{key} must be 1-128 characters of A-Z, a-z, 0-9, '.', '_' or '-' without '..'"
        ))),
    }
}

/// Optional bounded string without control characters (`None` when absent).
fn optional_text(
    args: &Map<String, Value>,
    key: &str,
    max_bytes: usize,
) -> Result<Option<String>, BadArguments> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    match value.as_str() {
        Some(text)
            if !text.trim().is_empty()
                && text.len() <= max_bytes
                && !text.chars().any(char::is_control) =>
        {
            Ok(Some(text.to_owned()))
        }
        _ => Err(BadArguments(format!(
            "{key} must be a non-empty string without control characters within its length limit"
        ))),
    }
}

/// Optional bounded string allowing `\t`, `\n`, and `\r`, without other control characters (`None` when absent).
fn optional_multiline_text(
    args: &Map<String, Value>,
    key: &str,
    max_bytes: usize,
) -> Result<Option<String>, BadArguments> {
    let Some(value) = args.get(key) else {
        return Ok(None);
    };
    match value.as_str() {
        Some(text)
            if !text.trim().is_empty()
                && text.len() <= max_bytes
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')) =>
        {
            Ok(Some(text.to_owned()))
        }
        _ => Err(BadArguments(format!(
            "{key} must be a non-empty string without non-whitespace control characters within its length limit"
        ))),
    }
}

/// Parse and validate the arguments for delegate tool `name`.
pub fn parse_request(name: &str, args: &Map<String, Value>) -> Result<DelegateRequest, BadArguments> {
    match name {
        DELEGATE_TASK => {
            let descriptor = delegate_task_descriptor();
            let props = descriptor["inputSchema"]["properties"].as_object().unwrap();
            if args.keys().any(|key| !props.contains_key(key)) {
                return Err(BadArguments("unknown argument".into()));
            }
            let mut task = Map::new();
            for key in ["task_kind", "risk_level", "scope_size", "author_provider", "reviewer_family", "touched_paths",
                "touches_ml", "prompt_context", "text_only", "isolation", "output_schema"] {
                if let Some(value) = args.get(key) {
                    task.insert(key.into(), value.clone());
                }
            }
            super::daemon_client::validate(&json!({"inputSchema":{"required":[],"properties":props}}), &task)?;
            task.extend(super::delegate_lineage::parse(args)?);
            let (target, handoff) = super::delegate_target::parse(args)?;
            task.extend(target);
            let parent_thread_id = match args.get("parent_thread_id") {
                None => DEFAULT_PARENT_THREAD_ID.to_owned(),
                Some(_) => required_id(args, "parent_thread_id")?,
            };
            let prompt = match args.get("prompt").and_then(Value::as_str) {
                Some(text)
                    if !text.trim().is_empty() && text.len() <= MAX_PROMPT_BYTES && !text.contains('\0') =>
                {
                    text.to_owned()
                }
                _ => {
                    return Err(BadArguments(
                        "prompt is required and must be a non-empty string within the prompt byte limit"
                            .to_owned(),
                    ))
                }
            };
            let provider = match args.get("provider") {
                None => DEFAULT_PROVIDER.to_owned(),
                Some(value) => match value.as_str() {
                    Some(text)
                        if (1..=MAX_PROVIDER_BYTES).contains(&text.len())
                            && text
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) =>
                    {
                        text.to_owned()
                    }
                    _ => {
                        return Err(BadArguments(
                            "provider must be 1-64 characters of A-Z, a-z, 0-9, '.', '_' or '-'"
                                .to_owned(),
                        ))
                    }
                },
            };
            let permission_mode = match args.get("permission_mode") {
                None => handoff.then(|| PermissionMode::ReadOnly.as_str().to_owned()),
                Some(Value::String(mode)) if PermissionMode::ALL.iter().any(|allowed| allowed.as_str() == mode) => {
                    Some(mode.clone())
                }
                Some(_) => return Err(BadArguments("invalid permission_mode".into())),
            };
            let model = optional_text(args, "model", MAX_MODEL_BYTES)?;
            let worktree = optional_text(args, "worktree", MAX_WORKTREE_BYTES)?;
            let batch = match (args.get("batch_group_id"), args.get("batch_size")) {
                (None, None) => None,
                (Some(_), Some(size)) => {
                    let group_id = required_id(args, "batch_group_id")?;
                    let size = size
                        .as_u64()
                        .filter(|size| (MIN_DELEGATE_BATCH_SIZE..=MAX_DELEGATE_BATCH_SIZE).contains(size))
                        .ok_or_else(|| BadArguments(format!(
                            "batch_size must be an integer from {MIN_DELEGATE_BATCH_SIZE} through {MAX_DELEGATE_BATCH_SIZE}"
                        )))?;
                    Some((group_id, size))
                }
                _ => {
                    return Err(BadArguments(
                        "batch_group_id and batch_size must be supplied together".into(),
                    ))
                }
            };
            let client_request_id = match args.get("client_request_id") {
                // The daemon records every handoff, so it needs a key even for a single try.
                None => handoff.then(|| super::delegate_batch::generated_id("handoff")),
                Some(_) => Some(required_id(args, "client_request_id")?),
            };
            Ok(DelegateRequest::Create {
                parent_thread_id,
                prompt,
                provider,
                permission_mode,
                model,
                worktree,
                batch,
                client_request_id,
                task: Box::new(task),
            })
        }
        TASK_STATUS => {
            reject_unknown_args(args, &["task_id"])?;
            Ok(DelegateRequest::Status {
                task_id: required_id(args, "task_id")?,
            })
        }
        TASK_CANCEL => {
            reject_unknown_args(args, &["task_id", "reason"])?;
            Ok(DelegateRequest::Cancel {
                task_id: required_id(args, "task_id")?,
                reason: optional_multiline_text(args, "reason", MAX_CANCEL_REASON_BYTES)?,
            })
        }
        RULES => {
            reject_unknown_args(args, &["project_id"])?;
            Ok(DelegateRequest::Rules { project_id: required_id(args, "project_id")? })
        }
        TASK_LIST => {
            reject_unknown_args(args, &["limit", "cursor"])?;
            let limit = match args.get("limit") {
                None => DEFAULT_LIST_LIMIT,
                Some(value) => value
                    .as_u64()
                    .filter(|n| (MIN_LIST_LIMIT..=MAX_LIST_LIMIT).contains(n))
                    .ok_or_else(|| {
                        BadArguments("limit must be an integer from 1 to 100".to_owned())
                    })?,
            };
            let cursor = match args.get("cursor") {
                None => None,
                Some(value) => value
                    .as_str()
                    .filter(|s| {
                        (2..=MAX_DELEGATE_CURSOR_BYTES).contains(&s.len())
                            && s.len() % 2 == 0
                            && s.bytes().all(|b| b.is_ascii_hexdigit())
                    })
                    .map(str::to_owned)
                    .map(Some)
                    .ok_or_else(|| BadArguments("cursor must be an even-length hex token".to_owned()))?,
            };
            Ok(DelegateRequest::List { limit, cursor })
        }
        _ => Err(BadArguments("unknown tool".to_owned())),
    }
}

fn caller_delegate_blocker(permission_mode: Option<&str>) -> Option<ToolOutput> {
    super::daemon_client::caller_requires_full_access(
        permission_mode,
        "delegate_requires_full_access",
        "Limited agent sessions cannot spawn delegates via delegate_task because delegates can target threads with higher permissions.",
    )
}

/// Handle one `tools/call` for a delegate tool, resolving `daemon_dir` from the environment.
pub fn handle_call(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    let caller_mode = std::env::var(super::daemon_client::PERMISSION_MODE_ENV).ok();
    handle_call_with_permission(name, args, skill_dir, caller_mode.as_deref())
}

fn handle_call_with_permission(
    name: &str,
    args: &Map<String, Value>,
    skill_dir: &Path,
    caller_permission_mode: Option<&str>,
) -> Result<ToolOutput, BadArguments> {
    let is_batch = name == DELEGATE_TASK && super::delegate_batch::is_batch(args);
    let request = if is_batch {
        super::delegate_batch::validate(args)?;
        None
    } else {
        Some(parse_request(name, args)?)
    };
    if name == DELEGATE_TASK {
        if let Some(blocker) = caller_delegate_blocker(caller_permission_mode) {
            return Ok(blocker);
        }
        let run_id = std::env::var(super::delegate_lineage::RUN_ID_ENV).ok();
        if let Some(blocker) = super::delegate_lineage::worker_blocker(run_id.as_deref()) {
            return Ok(blocker);
        }
    }
    let dir = resolve_daemon_dir(skill_dir);
    if is_batch {
        return super::delegate_batch::handle_call_in(args, &dir);
    }
    Ok(dispatch(request.expect("non-batch parsed request"), &dir))
}

/// Test entry against an explicit `daemon_dir`. It skips the permission check, so production
/// calls must go through [`handle_call_with_permission`].
#[cfg(test)]
fn handle_call_in(
    name: &str,
    args: &Map<String, Value>,
    daemon_dir: &Path,
) -> Result<ToolOutput, BadArguments> {
    if name == DELEGATE_TASK && super::delegate_batch::is_batch(args) {
        return super::delegate_batch::handle_call_in(args, daemon_dir);
    }
    Ok(dispatch(parse_request(name, args)?, daemon_dir))
}

fn dispatch(request: DelegateRequest, daemon_dir: &Path) -> ToolOutput {
    match load_endpoint(daemon_dir) {
        Ok(endpoint) => execute(&endpoint, &request, Duration::from_millis(REQUEST_TIMEOUT_MS)),
        Err(reason) => failure(request.tool(), reason, None, None, ""),
    }
}

/// Run a validated request against a loopback endpoint and build the MCP payload.
pub fn execute(endpoint: &DaemonEndpoint, request: &DelegateRequest, timeout: Duration) -> ToolOutput {
    let tool = request.tool();
    if !endpoint.addr.ip().is_loopback() {
        return failure(tool, "non_loopback_endpoint", None, None, &endpoint.token);
    }
    let (method, route, body) = request.http_parts();
    let deadline = Instant::now() + timeout;
    match loopback_request(endpoint, method, &route, &body, deadline) {
        Err(err) => failure(tool, err.reason(), None, None, &endpoint.token),
        Ok(resp) if (HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&resp.status) => {
            let body = if tool == RULES {
                resp.body.and_then(|v| v.get("active_rules").cloned())
            } else { resp.body };
            let result = body.map(|v| redact_value(v, &endpoint.token));
            let payload = json!({
                "available": true,
                "reason": null,
                "tool": tool,
                "http_status": resp.status,
                "result": result,
            });
            ToolOutput {
                payload: bound_payload(payload),
                is_error: false,
            }
        }
        Ok(resp) => {
            let reason = match resp.status {
                HTTP_STATUS_REDIRECT_MIN..=HTTP_STATUS_REDIRECT_MAX => "daemon_redirect_refused",
                HTTP_STATUS_UNAUTHORIZED | HTTP_STATUS_FORBIDDEN => "daemon_auth_rejected",
                _ => "daemon_http_error",
            };
            failure(tool, reason, Some(resp.status), resp.body, &endpoint.token)
        }
    }
}

fn failure(
    tool: &str,
    reason: &str,
    http_status: Option<u16>,
    error_body: Option<Value>,
    token: &str,
) -> ToolOutput {
    let payload = json!({
        "available": false,
        "reason": reason,
        "tool": tool,
        "http_status": http_status,
        "error": error_body.map(|v| redact_value(v, token)),
    });
    ToolOutput {
        payload: bound_payload(payload),
        is_error: true,
    }
}

fn is_secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SECRET_KEY_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn redact_string(text: &str, token: &str) -> String {
    let scrubbed = if token.is_empty() {
        text.to_owned()
    } else {
        text.replace(token, REDACTED)
    };
    redact_secrets(&scrubbed)
}

/// Recursively redact a daemon JSON value: secret-named keys, the bearer token, and secret patterns.
fn redact_value(value: Value, token: &str) -> Value {
    match value {
        Value::String(text) => Value::String(redact_string(&text, token)),
        Value::Array(items) => Value::Array(items.into_iter().map(|v| redact_value(v, token)).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(key, val)| {
                    let val = if is_secret_key(&key) && val.is_string() {
                        Value::String(REDACTED.to_owned())
                    } else {
                        redact_value(val, token)
                    };
                    (redact_string(&key, token), val)
                })
                .collect(),
        ),
        other => other,
    }
}

/// Largest array directly under `value` (or `value` itself), for trimming oversized payloads.
fn largest_array(value: &mut Value) -> Option<&mut Vec<Value>> {
    match value {
        Value::Array(items) => Some(items),
        Value::Object(map) => map
            .values_mut()
            .filter_map(|v| match v {
                Value::Array(items) if !items.is_empty() => Some(items),
                _ => None,
            })
            .max_by_key(|items| items.len()),
        _ => None,
    }
}

/// Keep the payload within [`MAX_DELEGATE_MCP_BYTES`]: drop `command_plan` / trailing list items first, then the body.
fn bound_payload(mut payload: Value) -> Value {
    if serialized_len(&payload) <= MAX_DELEGATE_MCP_BYTES {
        return payload;
    }
    let body_key = if payload.get("result").is_some() { "result" } else { "error" };
    let dropped_plan = payload
        .get_mut(body_key)
        .and_then(Value::as_object_mut)
        .and_then(|obj| obj.remove("command_plan"))
        .is_some();
    if dropped_plan {
        if let Some(map) = payload.as_object_mut() {
            map.insert("truncated".to_owned(), Value::Bool(true));
        }
        if serialized_len(&payload) <= MAX_DELEGATE_MCP_BYTES {
            return payload;
        }
    }
    if let Some(body) = payload.get_mut(body_key) {
        while serialized_len(body) > MAX_DELEGATE_MCP_BYTES {
            match largest_array(body) {
                Some(items) if !items.is_empty() => {
                    items.pop();
                }
                _ => break,
            }
        }
    }
    if let Some(map) = payload.as_object_mut() {
        map.insert("truncated".to_owned(), Value::Bool(true));
    }
    if serialized_len(&payload) > MAX_DELEGATE_MCP_BYTES {
        if let Some(map) = payload.as_object_mut() {
            map.insert(body_key.to_owned(), Value::Null);
        }
    }
    payload
}

fn loopback_request(
    endpoint: &DaemonEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Result<DaemonResponse, CallError> {
    if !endpoint.addr.ip().is_loopback() {
        return Err(CallError::Unreachable);
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CallError::Timeout);
    }
    let connect_budget = remaining.min(Duration::from_millis(CONNECT_TIMEOUT_MS));
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, connect_budget)
        .map_err(|_| CallError::Unreachable)?;
    // A zero timeout is an error, so a spent budget ends here too.
    stream
        .set_write_timeout(Some(deadline.saturating_duration_since(Instant::now())))
        .map_err(|_| CallError::Timeout)?;
    let run_id = std::env::var_os(super::delegate_lineage::RUN_ID_ENV);
    let run_id = super::delegate_lineage::run_id_header(run_id.as_deref()).ok_or(CallError::InvalidRunId)?;
    let trace_headers = fw_core::trace_context::mcp_headers();
    let mut request = format!(
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\n{run_id}Accept: application/json\r\nConnection: close\r\n{trace_headers}",
        endpoint.addr, endpoint.token
    );
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
    }
    if method == "POST" || !body.is_empty() {
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .map_err(|_| CallError::Timeout)?;
    read_response(&mut stream, deadline)
}
