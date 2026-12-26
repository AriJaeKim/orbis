//! HTTP surface of the drift engine.
//!
//! - `GET` / `HEAD /v1/models/drift`: live per-model health, load state,
//!   drift reasons, config and `canary_tokens_spent_total`.
//! - `POST /v1/models/drift/outcome`: record one passive turn outcome.
//! - `PATCH /v1/models/drift/config`: strict partial config update.

use super::{
    DriftError,
    config::{DriftConfigPatch, MAX_CANARY_TOKENS, MAX_CONFIG_BODY_BYTES, MAX_OUTCOME_BODY_BYTES},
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

/// Which drift route a request hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftRoute {
    View,
    Outcome,
    Config,
}

impl DriftRoute {
    /// Methods each route accepts, for `Allow` headers.
    #[must_use]
    pub fn allow(self) -> &'static str {
        match self {
            Self::View => "GET, HEAD",
            Self::Outcome => "POST",
            Self::Config => "PATCH",
        }
    }

    /// Whether `method` is accepted.
    #[must_use]
    pub fn accepts(self, method: &str) -> bool {
        match self {
            Self::View => matches!(method, "GET" | "HEAD"),
            Self::Outcome => method == "POST",
            Self::Config => method == "PATCH",
        }
    }

    /// Request body ceiling.
    #[must_use]
    pub fn max_body_bytes(self) -> usize {
        match self {
            Self::View => 0,
            Self::Outcome => MAX_OUTCOME_BODY_BYTES,
            Self::Config => MAX_CONFIG_BODY_BYTES,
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

/// Full JSON view served by `GET /v1/models/drift`.
#[must_use]
pub fn drift_view(file: &DriftFile, now_ms: i64) -> Value {
    let models: Vec<Value> = file
        .models
        .values()
        .map(|e| entry_view(e, file, now_ms))
        .collect();
    json!({
        "schema_version": SCHEMA_VERSION,
        "enabled": file.config.enabled,
        "advisory_only": true,
        "config": file.config,
        "max_canary_tokens": MAX_CANARY_TOKENS,
        "canary_tokens_spent_total": file.canary_tokens_spent_total,
        "models": models,
        "history": file.history,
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
        DriftRoute::View => match (store.load(), store.canary_guard_enabled()) {
            (Ok(file), Ok(enabled)) => {
                let mut view = drift_view(&file, now_ms);
                view["mutation_and_drift_canaries"] = json!(enabled);
                view["canaries_enabled"] =
                    json!(enabled && file.config.enabled && file.config.canaries_enabled);
                json_response(200, &view)
            }
            (Err(err), _) | (_, Err(err)) => map_error(err),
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
            match store.patch_config(&patch, now_ms) {
                Ok(config) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "ok": true, "config": config}),
                ),
                Err(err) => map_error(err),
            }
        }
    }
}
