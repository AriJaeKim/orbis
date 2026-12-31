//! HTTP surface of the drift engine.
//!
//! - `GET` / `HEAD /v1/models/drift`: live per-model health, load state,
//!   drift reasons, config, `canary_tokens_spent_total`, and catalog drift alerts.
//! - `POST /v1/models/drift/outcome`: record one passive turn outcome.
//! - `PATCH /v1/models/drift/config`: strict partial config update.
//! - `GET` / `HEAD /v1/models/drift/catalog`: live catalog new-model / schema-drift alerts.
//! - `POST /v1/models/drift/catalog/ack`: acknowledge catalog drift alerts.

use super::{
    DriftError,
    catalog::{CatalogDriftAckRequest, MAX_CATALOG_ACK_BODY_BYTES},
    catalog_store::CatalogDriftFile,
    config::{
        DriftConfig, DriftConfigPatch, MAX_CANARY_TOKENS, MAX_CONFIG_BODY_BYTES,
        MAX_OUTCOME_BODY_BYTES,
    },
    store::{DriftFile, ModelDriftStore, ModelEntry, budget_key},
    telemetry::{Ewma, ModelTelemetry, Tracked, TurnOutcome},
};
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde_json::{Value, json};

/// Live drift view.
pub const MODEL_DRIFT_PATH: &str = "/v1/models/drift";
/// Passive outcome intake.
pub const MODEL_DRIFT_OUTCOME_PATH: &str = "/v1/models/drift/outcome";
/// User-editable thresholds.
pub const MODEL_DRIFT_CONFIG_PATH: &str = "/v1/models/drift/config";
/// Live catalog new-model / schema-drift notifications view.
pub const MODEL_DRIFT_CATALOG_PATH: &str = "/v1/models/drift/catalog";
/// Acknowledge newly discovered models or schema-drift entries.
pub const MODEL_DRIFT_CATALOG_ACK_PATH: &str = "/v1/models/drift/catalog/ack";

/// Which drift route a request hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftRoute {
    View,
    Outcome,
    Config,
    Catalog,
    CatalogAck,
}

impl DriftRoute {
    /// Methods each route accepts, for `Allow` headers.
    #[must_use]
    pub fn allow(self) -> &'static str {
        match self {
            Self::View | Self::Catalog => "GET, HEAD",
            Self::Outcome | Self::CatalogAck => "POST",
            Self::Config => "PATCH",
        }
    }

    /// Whether `method` is accepted.
    #[must_use]
    pub fn accepts(self, method: &str) -> bool {
        match self {
            Self::View | Self::Catalog => matches!(method, "GET" | "HEAD"),
            Self::Outcome | Self::CatalogAck => method == "POST",
            Self::Config => method == "PATCH",
        }
    }

    /// Request body ceiling.
    #[must_use]
    pub fn max_body_bytes(self) -> usize {
        match self {
            Self::View | Self::Catalog => 0,
            Self::Outcome => MAX_OUTCOME_BODY_BYTES,
            Self::Config => MAX_CONFIG_BODY_BYTES,
            Self::CatalogAck => MAX_CATALOG_ACK_BODY_BYTES,
        }
    }
}

fn map_error(err: DriftError) -> Response {
    match err {
        DriftError::InvalidInput(code) => error(400, code),
        DriftError::StoreUnavailable => error(503, "store_unavailable"),
    }
}

fn parse_body<T: serde::de::DeserializeOwned>(body: &[u8], max: usize) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > max {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: max,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn tracked_view(t: &Tracked) -> Value {
    json!({
        "live": t.live.value,
        "baseline": t.baseline.value,
        "samples": t.live.samples,
        // The baseline stops learning while a model is degraded, so its count can lag.
        "baseline_samples": t.baseline.samples,
    })
}

fn rate_view(e: &Ewma) -> Value {
    json!({"value": e.value, "samples": e.samples})
}

fn telemetry_view(t: &ModelTelemetry) -> Value {
    json!({
        "ttft_ms": tracked_view(&t.ttft_ms),
        "tokens_per_sec": tracked_view(&t.tokens_per_sec),
        "tool_parse_error_rate": rate_view(&t.tool_parse_error_rate),
        "truncation_or_empty_rate": rate_view(&t.truncation_or_empty_rate),
        "http_429_5xx_rate": rate_view(&t.http_429_5xx_rate),
        "first_try_verify_pass_rate": tracked_view(&t.first_try_verify_pass_rate),
        "blind_review_accept_rate": tracked_view(&t.blind_review_accept_rate),
        "user_retry_rate": tracked_view(&t.user_retry_rate),
    })
}

fn entry_view(e: &ModelEntry, file: &DriftFile, now_ms: i64) -> Value {
    let live = file.snapshot(e, now_ms);
    json!({
        "provider": e.provider,
        "model": e.model,
        "task_kind": e.task_kind,
        "load_state": e.tracker.state,
        "state_since_ms": e.tracker.since_ms,
        "health_score": e.health,
        "reasons": e.reasons,
        "samples": e.telemetry.samples,
        "recovery_probe_eligible": live.recovery_probe_eligible,
        "last_seen_ms": e.last_seen_ms,
        "telemetry": telemetry_view(&e.telemetry),
        "canary": e.canary,
        "canary_check": {
            "canary_id": e.canary.canary_id,
            "last_checked_at": e.canary.last_checked_at,
            "status": e.canary.last_result,
        },
        "canary_budget": file.canary_budgets.get(&budget_key(&e.provider, &e.model)),
    })
}

fn config_view(cfg: &DriftConfig, webhook_url: Option<&str>) -> Value {
    let mut obj = serde_json::to_value(cfg).unwrap_or_else(|_| json!({}));
    if let (Some(map), Some(url)) = (obj.as_object_mut(), webhook_url) {
        map.insert("catalog_drift_webhook_url".to_owned(), json!(url));
    }
    obj
}

/// Full JSON view served by `GET /v1/models/drift` (without catalog sidecar entries).
#[must_use]
pub fn drift_view(file: &DriftFile, now_ms: i64) -> Value {
    drift_view_with_catalog(file, &CatalogDriftFile::default(), now_ms)
}

/// Full JSON view served by `GET /v1/models/drift` combining telemetry and catalog sidecar.
#[must_use]
pub fn drift_view_with_catalog(
    file: &DriftFile,
    catalog: &CatalogDriftFile,
    now_ms: i64,
) -> Value {
    let models: Vec<Value> = file
        .models
        .values()
        .map(|e| entry_view(e, file, now_ms))
        .collect();
    let unacknowledged: Vec<_> = catalog
        .catalog_drift
        .iter()
        .filter(|e| !e.acknowledged)
        .collect();
    json!({
        "schema_version": SCHEMA_VERSION,
        "enabled": file.config.enabled,
        "advisory_only": true,
        "config": config_view(&file.config, catalog.catalog_drift_webhook_url.as_deref()),
        "max_canary_tokens": MAX_CANARY_TOKENS,
        "canary_tokens_spent_total": file.canary_tokens_spent_total,
        "models": models,
        "history": file.history,
        "catalog_drift": catalog.catalog_drift,
        "unacknowledged_catalog_drift": unacknowledged,
        "unacknowledged_catalog_drift_count": unacknowledged.len(),
    })
}

/// JSON view served by `GET /v1/models/drift/catalog`.
#[must_use]
pub fn catalog_drift_view(catalog: &CatalogDriftFile) -> Value {
    let unacknowledged: Vec<_> = catalog
        .catalog_drift
        .iter()
        .filter(|e| !e.acknowledged)
        .collect();
    json!({
        "schema_version": SCHEMA_VERSION,
        "total_count": catalog.catalog_drift.len(),
        "unacknowledged_count": unacknowledged.len(),
        "unacknowledged": unacknowledged,
        "items": catalog.catalog_drift,
    })
}

/// Dispatch one drift request. `store` is `None` when the daemon has no
/// state directory wired, which answers `503`.
pub(crate) fn respond(
    route: DriftRoute,
    head: &Head<'_>,
    store: Option<&ModelDriftStore>,
    now: DateTime<Utc>,
) -> Response {
    if !route.accepts(head.method) {
        return error_with_allow(405, "method_not_allowed", Some(route.allow()));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    let now_ms = now.timestamp_millis();
    match route {
        DriftRoute::View => match (
            store.load(),
            store.load_catalog_drift(),
            store.canary_guard_enabled(),
        ) {
            (Ok(file), Ok(catalog), Ok(enabled)) => {
                let mut view = drift_view_with_catalog(&file, &catalog, now_ms);
                view["mutation_and_drift_canaries"] = json!(enabled);
                view["canaries_enabled"] =
                    json!(enabled && file.config.enabled && file.config.canaries_enabled);
                json_response(200, &view)
            }
            (Err(err), _, _) | (_, Err(err), _) | (_, _, Err(err)) => map_error(err),
        },
        DriftRoute::Outcome => {
            let outcome: TurnOutcome = match parse_body(head.body, MAX_OUTCOME_BODY_BYTES) {
                Ok(o) => o,
                Err(resp) => return resp,
            };
            match store.record_outcome(&outcome, now_ms) {
                Ok(report) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "ok": true, "outcome": report}),
                ),
                Err(err) => map_error(err),
            }
        }
        DriftRoute::Config => {
            let patch: DriftConfigPatch = match parse_body(head.body, MAX_CONFIG_BODY_BYTES) {
                Ok(p) => p,
                Err(resp) => return resp,
            };
            match store.patch_config_with_webhook(&patch, now_ms) {
                Ok((config, webhook_url)) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "config": config_view(&config, webhook_url.as_deref()),
                    }),
                ),
                Err(err) => map_error(err),
            }
        }
        DriftRoute::Catalog => match store.load_catalog_drift() {
            Ok(catalog) => json_response(200, &catalog_drift_view(&catalog)),
            Err(err) => map_error(err),
        },
        DriftRoute::CatalogAck => {
            let req: CatalogDriftAckRequest =
                match parse_body(head.body, MAX_CATALOG_ACK_BODY_BYTES) {
                    Ok(r) => r,
                    Err(resp) => return resp,
                };
            match store.acknowledge_catalog_drift(&req, now) {
                Ok(result) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "ok": true,
                        "acknowledged_count": result.acknowledged_count,
                        "unacknowledged_count": result.unacknowledged_count,
                    }),
                ),
                Err(err) => map_error(err),
            }
        }
    }
}
