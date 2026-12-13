use super::*;

fn status_json_response(status: ColabStatus) -> Response {
    let status = status.sanitized();
    let mut payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": status.status,
        "gpu_tier": status.gpu_tier,
        "model": status.model,
        "settled_cu": status.settled_cu,
        "daily_settled_cu": status.daily_settled_cu,
        "cap_cu": status.cap_cu,
        "daily_cu_cap": status.daily_cu_cap,
        "idle_timeout_s": status.idle_timeout_s,
        "always_active": status.always_active,
    });
    if let Some(last_error) = status.last_error
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("last_error".to_owned(), Value::String(last_error));
    }
    json_response(200, &payload)
}

pub(super) fn map_colab_error(err: ColabError) -> Response {
    match err {
        ColabError::Unavailable(detail) => match sanitize_colab_error_detail(&detail) {
            Some(message) => json_response(
                503,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "error": {
                        "code": "colab_controller_unavailable",
                        "message": message,
                    }
                }),
            ),
            None => error(503, "colab_controller_unavailable"),
        },
        ColabError::CuCapReached { settled_cu, cap_cu } => json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": {
                    "code": "cu_cap_reached",
                    "settled_cu": settled_cu,
                    "cap_cu": cap_cu,
                }
            }),
        ),
        ColabError::CuBudgetUnknown => error(503, "cu_budget_unknown"),
        ColabError::InvalidRequest(_) => error(400, "invalid_request"),
        ColabError::Conflict(_) => error(409, "colab_state_conflict"),
        ColabError::Internal(_) => error(500, "colab_internal_error"),
    }
}

fn parse_strict_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    if body.len() > MAX_COLAB_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: MAX_COLAB_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn reject_query(head: &Head<'_>) -> Result<(), Response> {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    Ok(())
}

/// Handle `GET` / `HEAD` `/v1/colab/status`.
///
/// When no [`ColabController`] is attached, returns `200` with
/// [`ColabStatus::unknown()`] (`status: "unknown"`, `settled_cu: null`,
/// `cap_cu: null`) so unknown state is never coerced to `0`.
pub(crate) fn respond_colab_status(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let Some(controller) = controller else {
        return status_json_response(ColabStatus::unknown());
    };
    match controller.status() {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/start`.
///
/// Validates optional `{ "tier": "t4" | "l4" | "a100" | "g4" | "h100", "project": "..." }`,
/// checks CU cap fail-closed via `controller.status()`, and triggers startup.
pub(crate) fn respond_colab_start(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let req: ColabStartRequest = if head.body.iter().all(u8::is_ascii_whitespace) {
        ColabStartRequest::default()
    } else {
        match parse_strict_json(head.body) {
            Ok(parsed) => parsed,
            Err(resp) => return resp,
        }
    };
    if let Some(project) = req.project.as_deref()
        && !validate_project_name(project)
    {
        return error(400, "invalid_project");
    }
    let Some(controller) = controller else {
        return error(503, "colab_controller_unavailable");
    };
    let current = match controller.status() {
        Ok(status) => status,
        Err(err) => return map_colab_error(err),
    };
    if let Err(err) = check_cu_cap(&current) {
        return map_colab_error(err);
    }
    match controller.start(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/stop`.
///
/// Triggers clean Colab runtime shutdown via [`ColabController`]. Rejects any
/// unexpected non-empty body fail-closed.
pub(crate) fn respond_colab_stop(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if !head.body.iter().all(u8::is_ascii_whitespace) {
        return error(400, "unexpected_body");
    }
    let Some(controller) = controller else {
        return error(503, "colab_controller_unavailable");
    };
    match controller.stop() {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `PATCH /v1/colab/settings`.
///
/// Updates `{ "always_active": bool, "daily_cu_cap": f64 }` fail-closed.
pub(crate) fn respond_colab_settings(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "PATCH" {
        return error_with_allow(405, "method_not_allowed", Some("PATCH"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if head.body.is_empty() {
        return error(400, "empty_body");
    }
    let req: ColabSettingsRequest = match parse_strict_json(head.body) {
        Ok(parsed) => parsed,
        Err(resp) => return resp,
    };
    if let Err(code) = validate_settings_request(&req) {
        return error(400, code);
    }
    let Some(controller) = controller else {
        return error(503, "colab_controller_unavailable");
    };
    match controller.update_settings(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}
