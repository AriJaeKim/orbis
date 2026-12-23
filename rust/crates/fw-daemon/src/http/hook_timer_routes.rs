//! HTTP hook timer routes (extracted from `http.rs`).

use super::*;

pub(super) fn is_schedule_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::Schedules
            | Resource::Schedule(_)
            | Resource::ScheduleRun(_)
            | Resource::ScheduleNotepad(_)
            | Resource::ScheduleIncidents
            | Resource::ScheduleIncident(_)
            | Resource::ScheduleArtifact(..)
            | Resource::ScheduleBlueprints
            | Resource::ScheduleBlueprint(_)
            | Resource::ScheduleBlueprintInstantiate(_)
    )
}

pub(super) fn is_hook_timer_resource(res: Resource<'_>) -> bool {
    matches!(
        res,
        Resource::HookTimers
            | Resource::HookTimer(_)
            | Resource::HookTimerRun(_)
            | Resource::HookTimerLogs(_)
    )
}

pub(super) fn map_hook_timer_error(err: HookTimerError) -> Response {
    match err {
        HookTimerError::InvalidInput(_) => error(400, "invalid_hook_timer"),
        HookTimerError::NotFound(_) => error(404, "not_found"),
        HookTimerError::CapacityExceeded => error(409, "hook_timer_limit_reached"),
        HookTimerError::Backlogged => error(429, "hook_timer_run_backlog_full"),
        HookTimerError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

pub(super) fn hook_timer_logs_query(query: Option<&str>) -> Result<(bool, Option<usize>), &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok((false, None));
    };
    let mut errors_only = None;
    let mut limit = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "errors_only" => {
                let parsed = match value {
                    "1" | "true" => true,
                    "0" | "false" => false,
                    _ => return Err("invalid_errors_only"),
                };
                if errors_only.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "limit" => {
                let parsed = value.parse::<usize>().map_err(|_| "invalid_limit")?;
                if !(1..=MAX_HOOK_TIMER_RUN_LOGS).contains(&parsed)
                    || limit.replace(parsed).is_some()
                {
                    return Err("invalid_limit");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((errors_only.unwrap_or(false), limit))
}

pub(super) fn require_empty_hook_run_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    match parse_json_body_with_limit::<Value>(body, MAX_HOOK_TIMER_RUN_BODY_BYTES)? {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(400, "invalid_request")),
    }
}

pub(super) fn respond_hook_timers(
    res: Resource<'_>,
    head: &Head<'_>,
    access: Option<&HookTimerAccess>,
    now: DateTime<Utc>,
) -> Response {
    let service = match access {
        None => return error(503, "endpoint_unavailable"),
        Some(HookTimerAccess::Disabled) => {
            return json_response(503, &json!({
                "schema_version": SCHEMA_VERSION,
                "error": {
                    "code": "hook_timers_disabled",
                    "message": crate::runtime_capabilities::ENABLE_TIMERS,
                },
            }));
        }
        Some(HookTimerAccess::StoreUnavailable) => {
            return error(503, "hook_timers_store_unavailable");
        }
        Some(HookTimerAccess::Ready(service)) => service,
    };
    let now_ms = now.timestamp_millis();
    match (res, head.method) {
        (Resource::HookTimers, "GET" | "HEAD") => match service.store().list() {
            Ok(timers) => {
                let with_status = |st| timers.iter().filter(|t| t.status == st).count();
                let failing = timers
                    .iter()
                    .filter(|t| t.last_status.is_some_and(crate::hook_timers::HookRunStatus::is_error))
                    .count();
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "hook_timers": timers,
                        "counts": {
                            "total": timers.len(),
                            "active": with_status(HookTimerStatus::Active),
                            "paused": with_status(HookTimerStatus::Paused),
                            "completed": with_status(HookTimerStatus::Completed),
                            "failing": failing,
                        }
                    }),
                )
            }
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimers, "POST") => {
            let input: CreateHookTimerRequest =
                match parse_json_body_with_limit(head.body, MAX_HOOK_TIMER_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().create(input, now_ms) {
                Ok(timer) => schedule_response(201, "hook_timer", &timer),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimer(id), "GET" | "HEAD") => match service.store().get(id) {
            Ok(Some(timer)) => schedule_response(200, "hook_timer", &timer),
            Ok(None) => error(404, "not_found"),
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimer(id), "PATCH") => {
            let patch: UpdateHookTimerRequest =
                match parse_json_body_with_limit(head.body, MAX_HOOK_TIMER_WRITE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match service.store().update(id, patch, now_ms) {
                Ok(timer) => schedule_response(200, "hook_timer", &timer),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimer(id), "DELETE") => match service.store().delete(id) {
            Ok(removed) => json_response(
                200,
                &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "id": removed.id}),
            ),
            Err(err) => map_hook_timer_error(err),
        },
        (Resource::HookTimerRun(id), "POST") => {
            if let Err(r) = require_empty_hook_run_body(head.body) {
                return r;
            }
            match service.request_run(id, now_ms) {
                Ok(timer) => json_response(
                    202,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "hook_timer": timer,
                        "queued": true,
                    }),
                ),
                Err(err) => map_hook_timer_error(err),
            }
        }
        (Resource::HookTimerLogs(id), "GET" | "HEAD") => {
            let (errors_only, limit) = match hook_timer_logs_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            match service.store().logs(id, errors_only, limit) {
                Ok(logs) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "errors_only": errors_only,
                        "count": logs.len(),
                        "logs": logs,
                    }),
                ),
                Err(err) => map_hook_timer_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}

/// Fixed error codes only: store paths and validation text never reach the client.
pub(super) fn map_schedule_error(err: ScheduleError) -> Response {
    match err {
        ScheduleError::RequestConflict => error(409, "client_request_id_conflict"),
        ScheduleError::InvalidInput(_) => error(400, "invalid_schedule"),
        ScheduleError::PinnedBonsaiQwen => error(400, "cannot_pin_bonsai_to_qwen_model"),
        ScheduleError::NotFound(_) => error(404, "not_found"),
        ScheduleError::CapacityExceeded => error(409, "schedule_limit_reached"),
        ScheduleError::NotepadValueTooLarge(_) => error(413, "notepad_value_too_large"),
        ScheduleError::NotepadFull(_) => error(409, "notepad_full"),
        ScheduleError::Backlogged => error(429, "schedule_run_backlog_full"),
        ScheduleError::Io(_) => crate::http_guards::internal_error_response(),
    }
}

pub(super) fn schedule_response<T: Serialize>(status: u16, key: &str, value: &T) -> Response {
    let mut body = Map::new();
    body.insert("schema_version".into(), json!(SCHEMA_VERSION));
    match serde_json::to_value(value) {
        Ok(value) => body.insert(key.into(), value),
        Err(_) => return error(500, "internal_error"),
    };
    json_response(status, &Value::Object(body))
}

/// `POST /v1/schedules/{id}/run` takes no input: an empty body or exactly `{}`.
pub(super) fn require_empty_run_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    match parse_json_body_with_limit::<Value>(body, MAX_SCHEDULE_RUN_BODY_BYTES)? {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(400, "invalid_request")),
    }
}

pub(super) fn respond_wake(
    res: Resource<'_>,
    head: &Head<'_>,
    router: Option<&Arc<crate::wake_router::WakeRouter>>,
) -> Response {
    if head.query.is_some() {
        return error(400, "wake_query_not_allowed");
    }
    let Some(router) = router else {
        return error(503, "wake_router_unavailable");
    };
    if res == Resource::WakeStatus {
        return json_response(200, &router.status());
    }
    if res == Resource::WakeDelivery {
        let feedback = match serde_json::from_slice(head.body) {
            Ok(feedback) => feedback,
            Err(_) => return error(400, "invalid_wake_delivery_feedback"),
        };
        return match router.delivery_feedback(feedback, Utc::now().timestamp_millis()) {
            Ok(()) => json_response(200, &json!({"accepted": true})),
            Err(code @ "delivery_ledger_unavailable") => error(503, code),
            Err(code) => error(400, code),
        };
    }
    match router.start() {
        Ok(true) => json_response(202, &json!({"accepted": true})),
        Ok(false) => error(409, "wake_poll_running"),
        Err(_) => error(503, "wake_worker_unavailable"),
    }
}
