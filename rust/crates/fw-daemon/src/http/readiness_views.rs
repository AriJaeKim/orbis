use super::*;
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
    view["burn_plan"] = snap
        .status
        .get("burn_plan")
        .cloned()
        .unwrap_or_else(|| json!({}));
    view["pre_reset_burn"] =
        crate::dispatch_eval::pre_reset_burn_status(snap.status, snap.providers, now);
    let burn_goals = crate::dispatch_eval::burn_goals::goals_from_status(snap.status);
    view["burn_goals"] = json!(burn_goals);
    view["burn_goal_status"] = json!(crate::dispatch_eval::burn_goals::evaluate_burn_goals(
        &burn_goals,
        snap.status,
        snap.providers,
        now,
    ));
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
        let status = std::sync::Arc::new(crate::demo::synthetic_status(now));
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
                "status": *status,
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
        assert_eq!(
            live_health_value(env, &host),
            health_value(env, host.demo_mode)
        );
        let (outages, _) = crate::provider_outage::ProviderOutages::open(dir.path(), 0);
        host.outages = Some(std::sync::Arc::new(outages));
        assert_eq!(
            live_health_value(env, &host)["outage_store_degraded"],
            false
        );
    }
}
