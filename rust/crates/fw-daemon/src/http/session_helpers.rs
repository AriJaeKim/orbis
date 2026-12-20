//! Session service error mapping and legacy thread query parsing.

use super::*;

pub(super) fn map_service_error(err: ServiceError) -> Response {
    match err {
        ServiceError::InvalidInput(code) if code == "protected_context_too_large" => {
            error(413, "protected_context_too_large")
        }
        ServiceError::InvalidInput(_) => error(400, "invalid_request"),
        ServiceError::NotFound(_) => error(404, "not_found"),
        ServiceError::Conflict(_) => error(409, "conflict"),
        ServiceError::RunnerUnconfigured => error(501, "runner_unconfigured"),
        ServiceError::ManagedProviderDenied => error(403, crate::managed::DENIED),
        ServiceError::RuntimeModeCeiling => error(403, "runtime_mode_ceiling_exceeded"),
        ServiceError::Runner(crate::runner::RunnerError::AtCapacity { .. }) => {
            error(503, "runner_at_capacity")
        }
        ServiceError::Runner(_) => error(502, "runner_error"),
        ServiceError::Internal(_) => crate::http_guards::internal_error_response(),
        ServiceError::Unavailable(code) => error(503, code),
    }
}

pub(super) fn legacy_thread_id_query(query: Option<&str>) -> Result<String, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Err("missing_id");
    }
    let mut id: Option<String> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query");
        }
        let Some((key, raw_value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if key != "id" {
            return Err("unknown_query_parameter");
        }
        let decoded = decode_query_component(raw_value)?;
        if decoded.is_empty() {
            return Err("invalid_id");
        }
        if id.replace(decoded).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    id.ok_or("missing_id")
}
