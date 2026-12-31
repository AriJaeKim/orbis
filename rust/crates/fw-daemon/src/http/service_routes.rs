//! Schedule preview, local model, and license handlers.

use super::*;

pub(super) fn respond_schedule_preview(head: &Head<'_>, now: DateTime<Utc>) -> Response {
    if head.method != "POST" {
        return error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::SchedulePreview)),
        );
    }
    let input: SchedulePreviewRequest =
        match parse_json_body_with_limit(head.body, MAX_SCHEDULE_PREVIEW_BODY_BYTES) {
            Ok(v) => v,
            Err(r) => return r,
        };
    let (cadence, time_zone, after_ms, count) = match input.into_parts() {
        Ok(parts) => parts,
        Err(ScheduleError::InvalidInput(_)) => return error(400, "invalid_request"),
        Err(_) => return error(500, "internal_error"),
    };
    let anchor_ms = after_ms.unwrap_or_else(|| now.timestamp_millis());
    let preview = match preview_schedule_local_times(&cadence, &time_zone, anchor_ms, count) {
        Ok(preview) => preview,
        Err(ScheduleError::InvalidInput(_)) => return error(400, "invalid_schedule"),
        Err(_) => return error(500, "internal_error"),
    };
    let body = json!({
        "schema_version": SCHEMA_VERSION,
        "cadence": preview.cadence,
        "schedule_timezone": preview.schedule_timezone,
        "schedule_label": preview.schedule_label,
        "local_timezone": preview.local_timezone,
        "clock_change_detected": preview.clock_change_detected,
        "clock_change_note": preview.clock_change_note,
        "occurrences": preview.occurrences,
    });
    json_response(200, &body)
}

pub(super) fn respond_local_llm(
    action: crate::local_llm::Action,
    head: &Head<'_>,
    web_host: Option<&WebHostConfig>,
    live_services: Option<&crate::live_routes::LiveServices>,
    token: Option<&BearerToken>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(web_host) = web_host else {
        return error(503, "local_llm_unavailable");
    };
    let default_dir;
    let root = if let Some(dir) = live_services.and_then(|s| s.fw_dir.as_deref()) {
        dir
    } else {
        default_dir = crate::web_host_routes::default_fw_dir();
        let Some(dir) = default_dir.as_deref() else {
            return error(503, "local_llm_unavailable");
        };
        dir
    };
    let mut response = web_host.local_llm.respond(action, root, head.body);
    if action == crate::local_llm::Action::Status
        && head.method == "GET"
        && web_host.has_web_ui()
        && let Some(token) = token.filter(|token| token.authorizes_cookie(head.cookie))
    {
        response
            .headers
            .push((LOCAL_LLM_BEARER_HEADER, local_llm_browser_bearer(token)));
    }
    response
}

pub(super) fn respond_license(
    res: Resource<'_>,
    head: &Head<'_>,
    license: Option<&LicenseConfig>,
    has_token: bool,
    now: i64,
) -> Response {
    match (res, head.method) {
        (Resource::License, "GET" | "HEAD") => match license {
            Some(license) => json_response(200, &license.status(now)),
            None => error(503, "license_unavailable"),
        },
        (Resource::LicenseImport, "POST") => {
            if !has_token {
                return error(401, "unauthorized");
            }
            let Some(license) = license else {
                return error(503, "license_unavailable");
            };
            if head.body.is_empty() {
                return error(400, "empty_body");
            }
            match license.import(head.body, now) {
                Ok(status) => json_response(200, &status),
                Err(ImportError::KeyUnavailable) => error(503, "license_key_unavailable"),
                Err(ImportError::Invalid) => error(400, "invalid_license"),
                Err(ImportError::Storage) => error(500, "internal_error"),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
