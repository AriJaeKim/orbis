//! Session service error mapping.

use super::*;

pub(super) fn map_service_error(err: ServiceError) -> Response {
    match err {
        ServiceError::InvalidInput(code) if code == "protected_context_too_large" => {
            error(413, "protected_context_too_large")
        }
        ServiceError::InvalidInput(code) if code == "invalid_permission_ceiling" => {
            error(400, "invalid_permission_ceiling")
        }
        ServiceError::InvalidInput(code) if code == "invalid_effort" => error(400, "invalid_effort"),
        ServiceError::InvalidInput(_) => error(400, "invalid_request"),
        ServiceError::NotFound(_) => error(404, "not_found"),
        ServiceError::Conflict(code) if code == "claude_ml_context_excluded" => error(409, &code),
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
