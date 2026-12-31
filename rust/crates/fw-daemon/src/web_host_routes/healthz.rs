use super::{Response, RuntimeEnvironment, error, json, json_response};

/// Route path for the Stage-1 liveness probe.
pub const HEALTHZ_PATH: &str = "/healthz";
/// Engine identifier reported by `GET /healthz`.
pub const ENGINE_NAME: &str = "fw-daemon-rust";

/// Handle `GET /healthz` (or `HEAD /healthz`).
pub fn respond_healthz(query: Option<&str>, environment: RuntimeEnvironment) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    json_response(
        200,
        &json!({
            "ok": true,
            "pid": std::process::id(),
            "engine": ENGINE_NAME,
            "version": env!("CARGO_PKG_VERSION"),
            "environment": environment.as_str(),
        }),
    )
}
