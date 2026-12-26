fn run_detached_worker(
    executor: &dyn PromptExecutor,
    resolved: &ResolvedPromptRequest,
    trace_store: Option<&PromptTraceStore>,
    route: DetachedRoute,
    handoff: &mut dyn FnMut(),
) -> Result<crate::web_host_routes::PromptExecutionOutput, PromptError> {
    match route {
        DetachedRoute::Auto(ctx) => dispatch_auto(executor, resolved, trace_store, *ctx, handoff)
            .map(|success| success.output)
            .map_err(|failure| failure.error),
        DetachedRoute::Explicit(mut policy) => {
            // Retrieval and workspace grounding can introduce ML context after admission.
            resolved.inspect_outbound(&mut policy);
            if let Some(code) =
                policy.explicit_ml_exclusion(&resolved.provider, resolved.model.as_deref())
            {
                return Err(PromptError::Unavailable(code.into()));
            }
            executor.execute_with_handoff(resolved, trace_store, None, handoff)
        }
    }
}

fn parse_list_query(
    query: Option<&str>,
) -> Result<(Option<String>, Option<AdHocStatus>), &'static str> {
    let Some(raw) = query.filter(|q| !q.is_empty()) else {
        return Ok((None, None));
    };
    let mut project: Option<String> = None;
    let mut status: Option<AdHocStatus> = None;
    for pair in raw.split('&') {
        let Some((key, val)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match key {
            "project" | "project_id" => {
                if validate_project_id(val).is_err() {
                    return Err("invalid_project");
                }
                if project.replace(val.to_owned()).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "status" => {
                let parsed = AdHocStatus::parse(val).ok_or("invalid_status")?;
                if status.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((project, status))
}

fn map_adhoc_error(err: AdHocError) -> Response {
    match err {
        AdHocError::InvalidInput(code) => error(400, code),
        AdHocError::ManagedPolicy(status, code) => error(status, code),
        AdHocError::ForbiddenModel => error(400, "forbidden_model"),
        AdHocError::NotFound => error(404, "not_found"),
        AdHocError::StillRunning => error(409, "adhoc_still_running"),
        AdHocError::ConcurrencyLimit => error(429, "adhoc_concurrency_limit"),
        AdHocError::CapacityFull => error(429, "adhoc_capacity_full"),
        AdHocError::ExecutorUnavailable => error(503, "prompt_executor_unavailable"),
        AdHocError::NoEligibleProvider => error(503, "no_eligible_provider"),
        AdHocError::Vision(err) => vision_error_response(&err),
        AdHocError::Attachment(response) => response,
        AdHocError::StoreUnavailable(_) => error(503, "adhoc_unavailable"),
    }
}

/// Handle `GET` / `HEAD` / `POST /v1/adhoc`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn respond_adhoc_collection(
    head: &Head<'_>,
    snap: &Snapshot<'_>,
    store: Option<&AdHocStore>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    match head.method {
        "GET" | "HEAD" => {
            let (project, status) = match parse_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match store.list(project.as_deref(), status) {
                Ok((threads, counts)) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "threads": threads,
                        "counts": counts,
                        "active_workers": store.active_workers(),
                        "max_concurrent": MAX_ADHOC_CONCURRENT,
                    }),
                ),
                Err(err) => map_adhoc_error(err),
            }
        }
        "POST" => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if head.body.is_empty() {
                return error(400, "empty_body");
            }
            if head.body.len() > MAX_ADHOC_BODY_BYTES {
                return error(413, "payload_too_large");
            }
            let limits = Limits {
                max_bytes: MAX_ADHOC_BODY_BYTES,
                ..Limits::default()
            };
            let parsed = match parse_strict(head.body, limits) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_json"),
            };
            let req: AdHocCreateRequest = match serde_json::from_value(parsed) {
                Ok(v) => v,
                Err(_) => return error(400, "invalid_request"),
            };
            match store.spawn_detached(req, snap, web_host, auto_policy, provider_eval, now) {
                Ok(thread) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "detached": true,
                        "ad_hoc": true,
                        "thread": thread,
                    }),
                ),
                Err(err) => map_adhoc_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST")),
    }
}

/// Handle `GET` / `HEAD` / `DELETE /v1/adhoc/<id>`.
pub(crate) fn respond_adhoc_item(
    head: &Head<'_>,
    id: &str,
    store: Option<&AdHocStore>,
) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    match head.method {
        "GET" | "HEAD" => match store.get(id) {
            Ok(thread) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "thread": thread,
                }),
            ),
            Err(err) => map_adhoc_error(err),
        },
        "DELETE" => match store.dismiss(id) {
            Ok(()) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "dismissed": true,
                    "id": id,
                }),
            ),
            Err(err) => map_adhoc_error(err),
        },
        _ => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, DELETE")),
    }
}

/// Convenience helper for `POST /v1/prompt` when `ad_hoc: true` is set.
#[allow(clippy::too_many_arguments)]
pub fn spawn_adhoc_from_prompt(
    store: Option<&AdHocStore>,
    req: AdHocCreateRequest,
    snap: &Snapshot<'_>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    spawn_adhoc_tracked(
        &mut false,
        store,
        req,
        snap,
        web_host,
        auto_policy,
        provider_eval,
        now,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_adhoc_tracked(
    mutated: &mut bool,
    store: Option<&AdHocStore>,
    req: AdHocCreateRequest,
    snap: &Snapshot<'_>,
    web_host: Option<&WebHostConfig>,
    auto_policy: Option<&AutoPolicyStore>,
    provider_eval: Option<&ProviderEvalStore>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "adhoc_unavailable");
    };
    match store.spawn_tracked(
        req,
        snap,
        web_host,
        auto_policy,
        provider_eval,
        now,
        mutated,
    ) {
        Ok(thread) => json_response(
            202,
            &json!({
                "ok": true,
                "detached": true,
                "ad_hoc": true,
                "thread_id": thread.id,
                "prompt_id": thread.prompt_id,
                "status": thread.status,
                "provider": thread.provider,
                "model": thread.model,
                "thread": thread,
            }),
        ),
        Err(err) => map_adhoc_error(err),
    }
}

/// Read-only helper returning the redacted error code for invalid store states in tests.
pub fn is_store_unavailable(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::InvalidData || err.kind() == io::ErrorKind::PermissionDenied
}

fn validate_spawn_input(req: &AdHocCreateRequest) -> Result<Option<String>, AdHocError> {
    let prompt = &req.prompt;
    if prompt.trim().is_empty() {
        return Err(AdHocError::InvalidInput("empty_prompt"));
    }
    if prompt.len() > MAX_ADHOC_PROMPT_BYTES {
        return Err(AdHocError::InvalidInput("prompt_too_large"));
    }
    if req.touched_paths.len() > MAX_CLASSIFY_TOUCHED_PATHS {
        return Err(AdHocError::InvalidInput("too_many_touched_paths"));
    }
    if req
        .touched_paths
        .iter()
        .any(|p| p.len() > MAX_TOUCHED_PATH_LEN || p.bytes().any(|b| b.is_ascii_control()))
    {
        return Err(AdHocError::InvalidInput("invalid_touched_path"));
    }
    let project = match req
        .project
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !auto_project(s))
    {
        Some(raw) => {
            if validate_project_id(raw).is_err() {
                return Err(AdHocError::InvalidInput("invalid_project"));
            }
            Some(raw.to_owned())
        }
        None => None,
    };
    Ok(project)
}
