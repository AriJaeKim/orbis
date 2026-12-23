use super::*;

fn map_error(err: ProviderEvalError) -> Response {
    match err {
        ProviderEvalError::InvalidInput(code) => error(400, code),
        ProviderEvalError::EstopActive => error(503, crate::estop::BLOCKED),
        ProviderEvalError::ProbeUnavailable => error(503, "probe_unavailable"),
        ProviderEvalError::StoreUnavailable => error(503, "store_unavailable"),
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

fn parse_capabilities_query(
    query: Option<&str>,
) -> Result<(Option<&str>, Option<&str>), &'static str> {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return Ok((None, None));
    };
    let mut provider = None;
    let mut model = None;
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            return Err("invalid_query_parameter");
        };
        match key {
            "provider" => {
                if provider.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            "model" => {
                if model.replace(value).is_some() {
                    return Err("duplicate_query_parameter");
                }
            }
            _ => return Err("unknown_query_parameter"),
        }
    }
    Ok((provider, model))
}

/// Handle `GET` / `HEAD /v1/providers/capabilities`.
pub(crate) fn respond_provider_capabilities(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    let (provider, model) = match parse_capabilities_query(head.query) {
        Ok(parsed) => parsed,
        Err(code) => return error(400, code),
    };
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    match store.list_profiles(provider, model) {
        Ok(profiles) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "profiles": profiles,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/providers/eval`.
pub(crate) fn respond_provider_eval(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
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
    let req: SmokeEvalRequest = match parse_json_object(head.body, MAX_EVAL_BODY_BYTES) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match store.run_smoke_eval(&req, now.timestamp_millis()) {
        Ok(profile) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "profile": profile,
            }),
        ),
        Err(err) => map_error(err),
    }
}

/// Handle `POST /v1/providers/outcome`.
pub(crate) fn respond_provider_outcome(
    head: &Head<'_>,
    store: Option<&ProviderEvalStore>,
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
    let req: RecordOutcomeRequest = match parse_json_object(head.body, MAX_OUTCOME_BODY_BYTES) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    match store.record_outcome(&req, now.timestamp_millis()) {
        Ok(profile) => {
            // Passive, zero-token drift signal. Advisory only: a drift-store
            // failure or a disabled engine never affects this response.
            store.drift().try_record_passive(
                &crate::model_drift::telemetry::TurnOutcome {
                    provider: req.provider.clone(),
                    model: req.model.clone(),
                    task_kind: crate::model_drift::store::task_kind_from_category(
                        req.category.as_deref(),
                    ),
                    first_try_verify_pass: Some(req.outcome == TaskOutcome::Pass),
                    ..Default::default()
                },
                now.timestamp_millis(),
            );
            json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "ok": true,
                    "profile": profile,
                }),
            )
        }
        Err(err) => map_error(err),
    }
}
