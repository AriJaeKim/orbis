fn require_empty_or_empty_object_body(body: &[u8]) -> Result<(), Response> {
    if body.is_empty() {
        return Ok(());
    }
    let limits = Limits {
        max_bytes: MAX_UPDATER_BODY_BYTES,
        ..Limits::default()
    };
    let value =
        parse_strict(body, limits).map_err(|_| error(HTTP_STATUS_BAD_REQUEST, "invalid_json"))?;
    match value {
        Value::Object(fields) if fields.is_empty() => Ok(()),
        _ => Err(error(HTTP_STATUS_BAD_REQUEST, "invalid_request")),
    }
}

fn map_updater_error(err: RepoUpdaterError) -> Response {
    match err {
        RepoUpdaterError::Managed => error(403, "managed_updates_disabled"),
        RepoUpdaterError::Removed => error(HTTP_STATUS_GONE, "updater_removed"),
        RepoUpdaterError::StoreUnavailable(_) => {
            error(HTTP_STATUS_SERVICE_UNAVAILABLE, "updater_store_unavailable")
        }
        RepoUpdaterError::InvalidInput(_) => error(HTTP_STATUS_BAD_REQUEST, "invalid_request"),
        RepoUpdaterError::ReleaseNotFound => error(HTTP_STATUS_NOT_FOUND, "release_not_found"),
        RepoUpdaterError::RateLimited => {
            error(HTTP_STATUS_TOO_MANY_REQUESTS, "upstream_rate_limited")
        }
        RepoUpdaterError::UpstreamUnavailable(_) => {
            error(HTTP_STATUS_BAD_GATEWAY, "updater_upstream_unavailable")
        }
        RepoUpdaterError::InvalidReleasePayload(_) => {
            error(HTTP_STATUS_BAD_GATEWAY, "invalid_release_payload")
        }
        RepoUpdaterError::ScheduleCleanupFailed(_) => error(
            HTTP_STATUS_SERVICE_UNAVAILABLE,
            "updater_schedule_cleanup_failed",
        ),
    }
}

/// Handle `/v1/updater/{status,check,remove,restore}` after bearer-auth preflight.
pub(crate) fn respond_updater(
    route: UpdaterRoute,
    head: &Head<'_>,
    updater: Option<&Arc<RepoUpdater>>,
    schedules: Option<&ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(HTTP_STATUS_BAD_REQUEST, "unknown_query_parameter");
    }
    match route {
        UpdaterRoute::Status => {
            if !matches!(head.method, "GET" | "HEAD") {
                return error_with_allow(
                    HTTP_STATUS_METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    Some("GET, HEAD"),
                );
            }
        }
        UpdaterRoute::Check | UpdaterRoute::Remove | UpdaterRoute::Restore => {
            if head.method != "POST" {
                return error_with_allow(
                    HTTP_STATUS_METHOD_NOT_ALLOWED,
                    "method_not_allowed",
                    Some("POST"),
                );
            }
            if let Err(resp) = require_empty_or_empty_object_body(head.body) {
                return resp;
            }
        }
    }
    let Some(updater) = updater else {
        return error(HTTP_STATUS_SERVICE_UNAVAILABLE, "endpoint_unavailable");
    };
    match route {
        UpdaterRoute::Status => match updater.status() {
            Ok(status) => json_response(HTTP_STATUS_OK, &json!(status)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Check => match updater.check(now) {
            Ok(status) => json_response(HTTP_STATUS_OK, &json!(status)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Remove => match updater.remove(schedules, now) {
            Ok(result) => json_response(HTTP_STATUS_OK, &json!(result)),
            Err(err) => map_updater_error(err),
        },
        UpdaterRoute::Restore => match updater.restore() {
            Ok(result) => json_response(HTTP_STATUS_OK, &json!(result)),
            Err(err) => map_updater_error(err),
        },
    }
}
