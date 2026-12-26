//! HTTP readiness views (extracted from `http.rs`).

use super::*;

pub(super) fn hidden_key(key: &str) -> bool {
    secrets::is_forbidden_secret_field(key)
        || secrets::looks_like_raw_secret(key, false)
        || PRIVATE_KEYS.iter().any(|k| k.eq_ignore_ascii_case(key))
}

/// Remove credential-like keys at every depth (any casing or separator style,
/// e.g. `x-api-key`, `accessToken`, `headers`), redact string values that carry
/// raw secrets or URL credentials, and bound nesting.
pub fn sanitize(value: &Value) -> Value {
    fn walk(value: &Value, depth: usize) -> Value {
        if depth >= MAX_SNAPSHOT_DEPTH {
            return Value::Null;
        }
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(k, _)| !hidden_key(k))
                    .map(|(k, v)| (k.clone(), walk(v, depth + 1)))
                    .collect::<Map<_, _>>(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, depth + 1)).collect()),
            Value::String(s) => Value::String(secrets::redact_string(s)),
            other => other.clone(),
        }
    }
    walk(value, 0)
}

/// Project the pacing fields of a daemon status. Missing fields are `null`, never 0.
pub fn pacing_view(status: &Value) -> Value {
    Value::Object(
        PACING_FIELDS
            .iter()
            .map(|&k| (k.to_owned(), status.get(k).cloned().unwrap_or(Value::Null)))
            .collect(),
    )
}

/// Parse `/v1/ready`'s query: absent or empty, or exactly one
/// `max_snapshot_age=<seconds>` with a finite value greater than 0. Anything else is
/// an error code; the presented value is never echoed.
pub(super) fn ready_max_age(query: Option<&str>) -> Result<f64, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(READY_DEFAULT_MAX_AGE_S);
    }
    let mut max_age = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != READY_MAX_AGE_PARAM {
            return Err("unknown_query_parameter");
        }
        let seconds = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid_max_snapshot_age")?;
        if max_age.replace(seconds).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    max_age.ok_or("invalid_query")
}

/// Strict readiness from the status snapshot alone, matching
/// `usage_watch.py status --check-ready`: it needs a zoned RFC 3339 `snapshot_at`
/// that is at most `max_age_s` old and at most [`READY_FUTURE_TOLERANCE_S`] ahead.
/// `updated_at` is never used, so a live heartbeat over a stale snapshot is not ready.
/// Returns `(ready, ready_reason, snapshot_age_s)`; every doubt fails closed.
pub fn readiness(
    status: &Value,
    now: DateTime<Utc>,
    max_age_s: f64,
) -> (bool, &'static str, Option<f64>) {
    let Some(status) = status.as_object() else {
        return (false, "status_missing_or_unreadable", None);
    };
    let Some(raw) = status.get("snapshot_at").and_then(Value::as_str) else {
        return (false, "snapshot_at_missing", None);
    };
    // RFC 3339 requires an offset, so a naive timestamp is invalid, never assumed UTC.
    let Ok(stamp) = DateTime::parse_from_rfc3339(raw.trim()) else {
        return (false, "snapshot_at_invalid", None);
    };
    let age = now.signed_duration_since(stamp).num_milliseconds() as f64 / MILLIS_PER_SECOND;
    if age < -READY_FUTURE_TOLERANCE_S {
        (false, "snapshot_at_in_future", Some(age))
    } else if age > max_age_s {
        (false, "snapshot_stale", Some(age))
    } else {
        (true, "ok", Some(age))
    }
}

/// `/v1/ready`: 200 when ready, 503 otherwise, 400 for a bad query. Time-varying,
/// so it is `no-store` and carries no ETag.
pub(super) fn ready_response(query: Option<&str>, snap: &Snapshot, now: DateTime<Utc>) -> Response {
    let max_age = match ready_max_age(query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let (ready, reason, age) = readiness(snap.status, now, max_age);
    let mut value = json!(fw_contract::payload::ReadyResponse {
        schema_version: SCHEMA_VERSION,
        ready,
        ready_reason: reason.into(),
        snapshot_age_s: age,
        max_snapshot_age_s: max_age,
    });
    if crate::demo::is_demo_snapshot(snap.status) {
        crate::demo::label(&mut value);
    }
    let body = serde_json::to_vec(&value).expect("finite JSON numbers");
    let mut headers = base_headers("no-store");
    headers.push(("Content-Type", "application/json".into()));
    headers.push(("Content-Length", body.len().to_string()));
    Response {
        status: if ready { 200 } else { 503 },
        headers,
        body,
    }
}

/// Parse `/v1/integrations/t3/quota-source`'s optional query: absent/empty, or exactly one
/// `max_age=<seconds>` with a finite positive number. Never echoes presented input.
pub(super) fn t3_quota_max_age(query: Option<&str>) -> Result<Option<f64>, &'static str> {
    let query = query.unwrap_or_default();
    if query.is_empty() {
        return Ok(None);
    }
    let mut max_age = None;
    for pair in query.split('&') {
        let Some((name, value)) = pair.split_once('=') else {
            return Err("invalid_query");
        };
        if name != T3_QUOTA_MAX_AGE_PARAM {
            return Err("unknown_query_parameter");
        }
        let seconds = value
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v > 0.0)
            .ok_or("invalid_max_age")?;
        if max_age.replace(seconds).is_some() {
            return Err("duplicate_query_parameter");
        }
    }
    Ok(max_age)
}

/// `/v1/integrations/t3/quota-source`: T3 Code HTTP quota-source v1 payload (`no-store`, no ETag).
pub(super) fn t3_quota_response(
    query: Option<&str>,
    snap: &Snapshot,
    t3_quota: &T3QuotaConfig,
    now: DateTime<Utc>,
) -> Response {
    let max_age = match t3_quota_max_age(query) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let payload = project_quota(snap.status, t3_quota, now, max_age);
    json_response(200, &payload)
}

pub(super) fn sanitized_status(snap: &Snapshot) -> Value {
    sanitize(snap.status)
}

pub(super) fn derived_pacing(snap: &Snapshot, now: DateTime<Utc>) -> Value {
    let mut view = pacing_view(snap.status);
    for key in ["maximize_usage", "pace_models", "cache_warming"] {
        if let Some(value) = snap.status.get(key) {
            view[key] = value.clone();
        }
    }
    view["burn_plan"] = snap.status.get("burn_plan").cloned().unwrap_or_else(|| json!({}));
    view["pre_reset_burn"] =
        crate::dispatch_eval::pre_reset_burn_status(snap.status, snap.providers, now);
    sanitize(&view)
}

pub(super) fn providers_view(snap: &Snapshot) -> Value {
    sanitize(snap.providers)
}

/// `/v1/dashboard/snapshot`: single atomic capture of sanitized `status`, `pacing`,
/// and `providers` from one [`Snapshot`] generation, avoiding torn reads across
/// separate `/v1/status`, `/v1/pacing`, and `/v1/providers` requests.
/// When `?demo=1` is requested or the daemon runs with `--demo`, returns clearly
/// badged synthetic demo telemetry without touching real state.
pub(super) fn dashboard_snapshot_response_for(
    query: Option<&str>,
    snap: &Snapshot,
    now: DateTime<Utc>,
    environment: RuntimeEnvironment,
) -> Response {
    let demo = crate::demo::is_demo_query(query) || crate::demo::is_demo_snapshot(snap.status);
    if demo {
        let status = crate::demo::synthetic_status(now);
        let providers = crate::demo::synthetic_providers();
        let demo_snap = Snapshot {
            status: &status,
            providers: &providers,
        };
        return json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "captured_at": now.to_rfc3339(),
                "environment": environment.as_str(),
                "demo_mode": true,
                "synthetic": true,
                "demo_banner": crate::demo::DEMO_BANNER,
                "status": status,
                "pacing": derived_pacing(&demo_snap, now),
                "providers": providers,
            }),
        );
    }
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "captured_at": now.to_rfc3339(),
            "environment": environment.as_str(),
            "status": sanitized_status(snap),
            "pacing": derived_pacing(snap, now),
            "providers": providers_view(snap),
        }),
    )
}

pub(super) fn health_value(environment: RuntimeEnvironment, demo: bool) -> Value {
    let mut value = json!(fw_contract::payload::HealthResponse {
        schema_version: SCHEMA_VERSION,
        ok: true,
        service: "fw-daemon".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        environment: environment.as_str().into(),
    });
    if demo {
        crate::demo::label(&mut value);
    }
    value
}

/// `/v1/health` as the live server answers it. Without an outage store the key is absent.
pub(super) fn live_health_value(
    environment: RuntimeEnvironment,
    web_host: &WebHostConfig,
) -> Value {
    let mut value = health_value(environment, web_host.demo_mode);
    if let Some(outages) = &web_host.outages {
        value["outage_store_degraded"] = json!(outages.degraded());
    }
    value
}

pub(super) fn health_value_for(snap: &Snapshot, environment: RuntimeEnvironment) -> Value {
    health_value(environment, crate::demo::is_demo_snapshot(snap.status))
}

#[cfg(test)]
mod health_tests {
    use super::*;

    #[test]
    fn live_health_reports_the_outage_store_only_when_there_is_one() {
        let dir = crate::storage::tests::TempDir::new("health-outages");
        let mut host = LoopbackServer::bind(0, None).unwrap().web_host.clone();
        host.outages = None;
        let env = RuntimeEnvironment::Production;
        assert_eq!(live_health_value(env, &host), health_value(env, host.demo_mode));
        let (outages, _) = crate::provider_outage::ProviderOutages::open(dir.path(), 0);
        host.outages = Some(std::sync::Arc::new(outages));
        assert_eq!(live_health_value(env, &host)["outage_store_degraded"], false);
    }
}
