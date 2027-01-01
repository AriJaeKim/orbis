//! Authenticated modular choice handlers.

use super::*;
use crate::schedules::{ScheduleAccess, ScheduleError};
use chrono::{DateTime, Utc};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde_json::json;

fn map_error(err: ModularChoicesError) -> Response {
    match err {
        ModularChoicesError::StoreUnavailable => error(503, "store_unavailable"),
        ModularChoicesError::InvalidInput(code) => error(400, code),
    }
}

fn parse_json_object<T: serde::de::DeserializeOwned>(
    body: &[u8],
    max_bytes: usize,
) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max_bytes {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn parse_catalog_query(query: Option<&str>) -> Result<Option<LoopCategory>, &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok(None);
    };
    let mut category = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "category" => {
                let Some(parsed) = LoopCategory::from_str_filter(value) else {
                    return Err("invalid_category");
                };
                if category.replace(parsed).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok(category)
}

/// Handle `GET` / `HEAD` / `POST /v1/rag/engine` after auth preflight.
pub(crate) fn respond_rag_engine(
    head: &Head<'_>,
    store: Option<&ModularChoicesStore>,
    now: DateTime<Utc>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "POST") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST"));
    }
    let probe_external = match head.query.filter(|q| !q.is_empty()) {
        None => false,
        Some("probe=1" | "probe=true") if matches!(head.method, "GET" | "HEAD") => true,
        Some(_) => return error(400, "unknown_query_parameter"),
    };
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let build_payload = |config: &RagEngineConfig, include_ok: bool| {
        let bge_status = crate::rag_bge_embedder::inspect_bge_availability(
            store.state_dir(),
            config.bge_model_dir.as_deref(),
        );
        let external_health = if probe_external && config.engine == RagEngineType::ExternalHttp {
            Some(crate::rag_external_http::probe_external_rag(config))
        } else {
            None
        };
        let mut payload = json!({
            "schema_version": SCHEMA_VERSION,
            "engine": config.engine,
            "external_url": config.external_url,
            "external_adapter": config.external_adapter,
            "external_api_key_env": config.external_api_key_env,
            "external_collection": config.external_collection,
            "external_timeout_ms": config.external_timeout_ms,
            "send_local_bge_query_vector": config.send_local_bge_query_vector,
            "bge_model_dir": config.bge_model_dir,
            "bge_status": bge_status,
            "updated_at_ms": config.updated_at_ms,
            "config": config,
            "choices": rag_engine_choices(),
        });
        if include_ok {
            payload["ok"] = json!(true);
        }
        if let Some(health) = external_health {
            payload["external_health"] = json!(health);
        }
        payload
    };
    if matches!(head.method, "GET" | "HEAD") {
        return match store.load_rag_engine() {
            Ok(config) => json_response(200, &build_payload(&config, false)),
            Err(err) => map_error(err),
        };
    }

    let update: RagEngineUpdate = match parse_json_object(head.body, MAX_RAG_ENGINE_BODY_BYTES) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    match store.set_rag_engine(&update, now.timestamp_millis()) {
        Ok(config) => json_response(200, &build_payload(&config, true)),
        Err(err) => map_error(err),
    }
}

fn scheduler_status(
    schedules: Option<&crate::schedules::ScheduleAccess>,
) -> crate::schedules::SchedulerStatus {
    schedules.map_or_else(
        crate::schedules::SchedulerStatus::unavailable,
        crate::schedules::ScheduleAccess::scheduler_status,
    )
}

/// Handle `GET` / `HEAD /v1/loops/catalog` after auth preflight.
pub(crate) fn respond_loops_catalog(
    head: &Head<'_>,
    store: Option<&ModularChoicesStore>,
    schedules: Option<&crate::schedules::ScheduleAccess>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    let category = match parse_catalog_query(head.query) {
        Ok(c) => c,
        Err(code) => return error(400, code),
    };
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    match store.resolved_catalog(category) {
        Ok(mut resolved) => {
            let scheduler = scheduler_status(schedules);
            resolved.apply_scheduler(&scheduler);
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "groups": resolved.groups,
                    "calibration": crate::calibration::status(store.state_dir(), Utc::now()),
                    "loops": resolved.loops,
                    "scheduler": scheduler,
                    "updated_at_ms": resolved.updated_at_ms,
                }),
            )
        }
        Err(err) => map_error(err),
    }
}

// Keep one-shot and reset commands disjoint from persistent edits.
#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum LoopCommand {
    Run { id: String, run_now: bool },
    Reset { id: String, reset: bool },
    Edit(LoopToggleRequest),
}

fn enqueue_loop(schedules: Option<&ScheduleAccess>, id: &str, now_ms: i64) -> Response {
    let Some(service) = schedules.and_then(ScheduleAccess::service) else {
        return error(503, "scheduler_unavailable");
    };
    match service.run_catalog_loop_now(id, now_ms) {
        Ok(occurrence_id) => json_response(
            202,
            &json!({
                "schema_version": SCHEMA_VERSION, "ok": true, "queued": true,
                "id": id, "occurrence_id": occurrence_id,
            }),
        ),
        Err(ScheduleError::NotFound(_)) => error(400, "unknown_loop_id"),
        Err(ScheduleError::Backlogged) => error(429, "schedule_run_backlog_full"),
        Err(_) => error(503, "scheduler_unavailable"),
    }
}

/// Handle `POST /v1/loops/toggle` after auth preflight.
pub(crate) fn respond_loops_toggle(
    head: &Head<'_>,
    store: Option<&ModularChoicesStore>,
    schedules: Option<&crate::schedules::ScheduleAccess>,
    now: DateTime<Utc>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let req: LoopCommand = match parse_json_object(head.body, MAX_LOOPS_TOGGLE_BODY_BYTES) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    let now_ms = now.timestamp_millis();
    let changed = match req {
        LoopCommand::Run { id, run_now: true } => return enqueue_loop(schedules, &id, now_ms),
        LoopCommand::Reset { id, reset: true } => store.reset_loop(&id, now_ms),
        LoopCommand::Edit(edit) => store.toggle_loop(&edit, now_ms),
        _ => return error(400, "invalid_request"),
    };
    match changed {
        Ok((mut entry, mut resolved)) => {
            let scheduler = scheduler_status(schedules);
            entry.apply_scheduler(&scheduler);
            resolved.apply_scheduler(&scheduler);
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "loop": entry,
                    "groups": resolved.groups,
                    "scheduler": scheduler,
                    "updated_at_ms": resolved.updated_at_ms,
                }),
            )
        }
        Err(err) => map_error(err),
    }
}
