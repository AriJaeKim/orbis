use super::*;
use chrono::{DateTime, Utc};
use fw_core::json::{Limits, parse_strict};
use fw_http_proto::{Head, Response, SCHEMA_VERSION, error, error_with_allow, json_response};
use serde::Deserialize;
use serde_json::json;

fn parse_safe_json_body<T: for<'de> Deserialize<'de>>(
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
    if let Err(err) = reject_forbidden_secret_keys(&value) {
        return Err(map_provider_error(err));
    }
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

fn map_provider_error(err: ProviderIngestError) -> Response {
    match err {
        ProviderIngestError::EstopActive => error(503, crate::estop::BLOCKED),
        ProviderIngestError::StoreUnavailable => error(503, "custom_providers_unavailable"),
        ProviderIngestError::InvalidInput(code) => error(400, code),
        ProviderIngestError::NotFound => error(404, "not_found"),
        ProviderIngestError::CapacityExceeded => error(409, "custom_provider_limit_reached"),
        ProviderIngestError::UpstreamFailed(_) => error(502, "upstream_probe_failed"),
    }
}

/// HTTP responder for `GET`/`HEAD`/`POST /v1/providers/custom` and
/// `DELETE /v1/providers/custom/:id`.
pub(crate) fn respond_custom_providers(
    head: &Head<'_>,
    delete_id: Option<&str>,
    store: Option<&CustomProviderStore>,
    secrets: Option<&dyn SecretLookup>,
    now: DateTime<Utc>,
) -> Response {
    let Some(store) = store else {
        return error(503, "custom_providers_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let default_secrets = EnvSecretLookup;
    let secret_lookup = secrets.unwrap_or(&default_secrets);

    match (delete_id, head.method) {
        (None, "GET" | "HEAD") => match store.list() {
            Ok(records) => {
                let views: Vec<CustomProviderView> =
                    records.iter().map(|r| r.to_view(secret_lookup)).collect();
                json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "providers": views,
                        "count": views.len(),
                    }),
                )
            }
            Err(err) => map_provider_error(err),
        },
        (None, "POST") => {
            let input: UpsertCustomProviderRequest =
                match parse_safe_json_body(head.body, MAX_CUSTOM_PROVIDER_BODY_BYTES) {
                    Ok(v) => v,
                    Err(resp) => return resp,
                };
            match store.upsert(input, now) {
                Ok((record, created)) => {
                    let view = record.to_view(secret_lookup);
                    let status = if created { 201 } else { 200 };
                    json_response(
                        status,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "created": created,
                            "provider": view,
                        }),
                    )
                }
                Err(err) => map_provider_error(err),
            }
        }
        (Some(id), "DELETE") => match store.delete(id) {
            Ok(removed) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "deleted": true,
                    "id": removed.id,
                }),
            ),
            Err(err) => map_provider_error(err),
        },
        (None, _) => error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST")),
        (Some(_), _) => error_with_allow(405, "method_not_allowed", Some("DELETE")),
    }
}

/// HTTP responder for `POST /v1/providers/ingest`.
pub(crate) fn respond_provider_ingest(
    head: &Head<'_>,
    store: Option<&CustomProviderStore>,
    transport: Option<&dyn ProviderIngestTransport>,
    secrets: Option<&dyn SecretLookup>,
    drift: Option<&crate::model_drift::ModelDriftStore>,
    events: Option<&crate::sse::EventBus>,
    now: DateTime<Utc>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    let Some(store) = store else {
        return error(503, "custom_providers_unavailable");
    };
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let input: ProviderIngestRequest =
        match parse_safe_json_body(head.body, MAX_PROVIDER_INGEST_BODY_BYTES) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
    let default_transport = LoopbackIngestTransport;
    let default_secrets = EnvSecretLookup;
    let fallback_drift;
    let effective_drift = match drift {
        Some(d) => Some(d),
        None => {
            fallback_drift = crate::model_drift::ModelDriftStore::new(store.state_dir());
            Some(&fallback_drift)
        }
    };
    match ingest::ingest_provider_models_with_drift(
        store,
        input,
        transport.unwrap_or(&default_transport),
        secrets.unwrap_or(&default_secrets),
        effective_drift,
        events,
        now,
    ) {
        Ok(report) => match serde_json::to_value(&report) {
            Ok(value) => json_response(200, &value),
            Err(_) => error(500, "internal_error"),
        },
        Err(err) => map_provider_error(err),
    }
}
