//! HTTP misc routes (extracted from `http.rs`).

use super::*;

mod deliveries;
pub(super) use deliveries::{DeliveryRoute, respond_deliveries};
mod messages;
pub(super) use messages::{
    MAX_MESSAGE_ACK_BODY_BYTES, MAX_MESSAGE_HTTP_BODY_BYTES, respond_messages,
};

pub(super) struct WakeInboxQuery {
    pub(super) thread_id: Option<String>,
    pub(super) since: u64,
    pub(super) limit: usize,
}

/// `?thread_id=&since=&limit=` for `GET /v1/wake/inbox` (all optional, no repeats).
pub(super) fn wake_inbox_query(query: Option<&str>) -> Result<WakeInboxQuery, &'static str> {
    let mut out = WakeInboxQuery {
        thread_id: None,
        since: 0,
        limit: crate::wake_inbox::DEFAULT_POLL_LIMIT,
    };
    let mut seen = [false; 3];
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        let slot = match key {
            "thread_id" => 0,
            "since" => 1,
            "limit" => 2,
            _ => return Err("unknown_query_parameter"),
        };
        if std::mem::replace(&mut seen[slot], true) {
            return Err("duplicate_query_parameter");
        }
        match slot {
            0 => {
                validate_id(&value).map_err(|_| "invalid_thread_id")?;
                out.thread_id = Some(value);
            }
            1 => out.since = value.parse().map_err(|_| "invalid_since")?,
            _ => {
                let limit: usize = value.parse().map_err(|_| "invalid_limit")?;
                if !(1..=crate::wake_inbox::MAX_POLL_LIMIT).contains(&limit) {
                    return Err("invalid_limit");
                }
                out.limit = limit;
            }
        }
    }
    Ok(out)
}

pub(super) struct CiLogsQuery {
    diagnostic: Option<bool>,
    pub(super) run_id: Option<u64>,
    pub(super) max_bytes: Option<usize>,
}

/// `?run_id=&max_bytes=&view=` for `GET /v1/prs/{id}/ci-logs`.
pub(super) fn ci_logs_query(query: Option<&str>) -> Result<CiLogsQuery, &'static str> {
    let mut out = CiLogsQuery {
        diagnostic: None,
        run_id: None,
        max_bytes: None,
    };
    for pair in query
        .unwrap_or_default()
        .split('&')
        .filter(|p| !p.is_empty())
    {
        let (key, raw) = pair.split_once('=').ok_or("invalid_query")?;
        let value = decode_query_component(raw)?;
        match key {
            "view" => {
                out.diagnostic = Some(match (out.diagnostic, value.as_str()) {
                    (None, "diagnostic") => true,
                    (None, "full") => false,
                    _ => return Err("invalid_view"),
                });
            }
            "run_id" => {
                let run: u64 = value.parse().map_err(|_| "invalid_run_id")?;
                if run == 0 || out.run_id.replace(run).is_some() {
                    return Err("invalid_run_id");
                }
            }
            "max_bytes" => {
                let bytes: usize = value.parse().map_err(|_| "invalid_max_bytes")?;
                if bytes == 0 || out.max_bytes.replace(bytes).is_some() {
                    return Err("invalid_max_bytes");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(out)
}

pub(super) fn pr_watch_error(err: crate::pr_watch::PrWatchError) -> Response {
    error(err.status, err.code)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrWatchSettings {
    enabled: bool,
}

fn save_pr_watch_settings(head: &Head<'_>, svc: &SessionService) -> Result<Response, Response> {
    let Some(path) = &svc.pr_watch_config else {
        return Err(error(503, "pr_watch_settings_unavailable"));
    };
    if head.query.is_some() {
        return Err(error(400, "unknown_query_parameter"));
    }
    let PrWatchSettings { enabled } =
        parse_json_body_with_limit(head.body, MAX_PR_WATCH_BODY_BYTES)?;
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let _guard = fw_core::storage::lock_sidecar(
        std::path::Path::new(&lock_path),
        Duration::from_millis(500),
        Duration::from_millis(25),
    )
    .map_err(|_| error(503, "config_unavailable"))?;
    let mut config =
        read_existing_json_object(path).map_err(|_| error(503, "config_unavailable"))?;
    let section = config.entry("pr_watch").or_insert_with(|| json!({}));
    if !section.is_object() {
        return Err(error(503, "config_unavailable"));
    }
    if enabled {
        svc.prepare_pr_watcher()
            .map_err(|_| error(503, "pr_watch_unavailable"))?;
    }
    section["enabled"] = json!(enabled);
    write_json_object(path, &config).map_err(|_| error(500, "config_write_failed"))?;
    svc.pr_watch_enabled
        .store(enabled, std::sync::atomic::Ordering::Release);
    Ok(json_response(200, &json!({"enabled":enabled})))
}

/// Watch operations require opt-in. Settings remain accessible while polling is off.
pub(super) fn respond_pr_watch(
    res: Resource<'_>,
    head: &Head<'_>,
    svc: &SessionService,
    now: DateTime<Utc>,
) -> Response {
    if matches!((res, head.method), (Resource::PrWatchSettings, "PUT")) {
        return save_pr_watch_settings(head, svc).unwrap_or_else(|response| response);
    }
    let Some(watcher) = svc.pr_watcher() else {
        return error(503, "pr_watch_unavailable");
    };
    let result = match (res, head.method) {
        (Resource::PrWatches, "GET" | "HEAD") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            Ok((200, watcher.list()))
        }
        (Resource::PrWatchCreate, "POST") => {
            let input: WatchPrBody =
                match parse_json_body_with_limit(head.body, MAX_PR_WATCH_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            watcher
                .watch(&input.url, input.thread_id.as_deref(), now)
                .map(|body| (if body["created"] == true { 201 } else { 200 }, body))
        }
        (Resource::PrUnwatch(id), "DELETE") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            watcher.unwatch(id).map(|body| (200, body))
        }
        (Resource::PrLinkCreate, "POST") => {
            let input: LinkPrBody =
                match parse_json_body_with_limit(head.body, MAX_PR_WATCH_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            watcher
                .link(&input.url, &input.thread_id, now)
                .map(|body| (if body["created"] == true { 201 } else { 200 }, body))
        }
        (Resource::PrUnlink(id), "DELETE") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            watcher.unlink(id).map(|body| (200, body))
        }
        (Resource::PrCiLogs(id), "GET" | "HEAD") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let query = match ci_logs_query(head.query) {
                Ok(query) => query,
                Err(code) => return error(400, code),
            };
            watcher
                .ci_logs(id, query.run_id, query.max_bytes)
                .map(|mut body| {
                    // The diagnostic view is capped at 2 KiB and already carries class and action.
                    if query.diagnostic == Some(true) {
                        return (200, crate::pr_watch::diagnostic_view(body));
                    }
                    if let Some(advice) = watcher.ci_logs_heal_advice(id, &body) {
                        body["heal_advice"] = advice;
                    }
                    (200, body)
                })
        }
        (Resource::PrCiRerun(id), "POST") => {
            if validate_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let input = if head.body.is_empty() {
                CiRerunBody::default()
            } else {
                match parse_json_body_with_limit::<CiRerunBody>(head.body, MAX_PR_WATCH_BODY_BYTES)
                {
                    Ok(v) => v,
                    Err(r) => return r,
                }
            };
            watcher.ci_rerun(id, input.run_id).map(|body| (202, body))
        }
        _ => return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    };
    match result {
        Ok((status, mut body)) => {
            if let Some(map) = body.as_object_mut() {
                map.insert("schema_version".into(), json!(SCHEMA_VERSION));
            }
            json_response(status, &body)
        }
        Err(err) => pr_watch_error(err),
    }
}

pub(super) fn feature_request_list_query(
    query: Option<&str>,
) -> Result<(Option<String>, Option<FeatureRequestStatus>, bool), &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok((None, None, false));
    }
    let mut project_id = None;
    let mut status = None;
    let mut ready: Option<bool> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            return Err("invalid_query");
        }
        let Some((name, raw_value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        match name {
            "project_id" => {
                let decoded = decode_query_component(raw_value)?;
                let validated = validate_project_id(&decoded).map_err(|_| "invalid_project_id")?;
                if project_id.replace(validated).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "status" => {
                let parsed = FeatureRequestStatus::parse(raw_value).ok_or("invalid_status")?;
                if status.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "ready" => {
                let parsed = match raw_value {
                    "true" | "1" => true,
                    "false" | "0" => false,
                    _ => return Err("invalid_ready"),
                };
                if ready.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((project_id, status, ready.unwrap_or(false)))
}

pub(super) fn map_feature_request_error(err: FeatureRequestError) -> Response {
    match err {
        FeatureRequestError::InvalidInput(_) => error(400, "invalid_request"),
        FeatureRequestError::NotFound(_) => error(404, "not_found"),
        FeatureRequestError::AlreadyExists(_) => error(409, "conflict"),
        FeatureRequestError::CapacityExceeded => error(409, "capacity_exceeded"),
        FeatureRequestError::StoreUnavailable(_) => error(503, "feature_requests_unavailable"),
    }
}

pub(super) fn respond_feature_requests(
    res: Resource<'_>,
    head: &Head<'_>,
    store: Option<&FeatureRequestStore>,
    dispatcher: Option<&FeatureRequestDispatcher>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "feature_requests_unavailable");
    };
    match (res, head.method) {
        (Resource::FeatureRequests, "GET" | "HEAD") => {
            let (project_id, status, ready_only) = match feature_request_list_query(head.query) {
                Ok(parsed) => parsed,
                Err(code) => return error(400, code),
            };
            let result = if ready_only {
                store.list_ready(project_id.as_deref(), status)
            } else {
                store.list(project_id.as_deref(), status)
            };
            let dispatcher_status = dispatcher
                .map(FeatureRequestDispatcher::status)
                .unwrap_or_default();
            match result {
                Ok(list) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "items": list.items,
                        "counts": list.counts,
                        "dispatcher": dispatcher_status,
                    }),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequests, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: CreateFeatureRequest =
                match parse_json_body_with_limit(head.body, MAX_FEATURE_REQUEST_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match store.create(input, now.timestamp_millis()) {
                Ok(item) => json_response(
                    201,
                    &json!({"schema_version": SCHEMA_VERSION, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequest(id), "PATCH") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if validate_feature_request_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let patch: FeatureRequestPatch =
                match parse_json_body_with_limit(head.body, MAX_FEATURE_REQUEST_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match store.update(id, patch, now.timestamp_millis()) {
                Ok(item) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        (Resource::FeatureRequest(id), "DELETE") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if validate_feature_request_id(id).is_err() {
                return error(400, "invalid_id");
            }
            match store.delete(id) {
                Ok(item) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "deleted": true, "item": item}),
                ),
                Err(err) => map_feature_request_error(err),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
