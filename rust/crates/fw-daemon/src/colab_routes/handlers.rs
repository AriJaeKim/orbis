use super::*;

pub(crate) fn status_json_response(status: ColabStatus) -> Response {
    status_response(status, false)
}

pub(crate) fn apply_live_runtime_probes(
    status: &mut ColabStatus,
    probe_runtime: bool,
    mut probe_fn: impl FnMut(GpuTier) -> &'static str,
) -> Option<&'static str> {
    let mut probed_tiers: std::collections::BTreeMap<&'static str, &'static str> =
        std::collections::BTreeMap::new();
    let mut probe_once = |tier: GpuTier| -> &'static str {
        probed_tiers
            .entry(probe::endpoint(tier))
            .or_insert_with(|| probe_fn(tier))
    };
    let mut live_health: Option<(&'static str, GpuTier)> = None;
    if let Some(fleet) = status.fleet.as_mut() {
        for runtime in &mut fleet.runtimes {
            if runtime.endpoint_url.is_none() {
                continue;
            }
            let health = probe_once(runtime.tier);
            let managed = runtime.lease_id.is_some();
            if matches!(health, "healthy" | "authorization required") {
                if !managed || runtime.status == ColabRuntimeState::Running {
                    runtime.endpoint_health = health.into();
                    if !managed && runtime.status != ColabRuntimeState::Starting {
                        runtime.status = ColabRuntimeState::Running;
                    }
                    if live_health.is_none() {
                        live_health = Some((health, runtime.tier));
                    }
                }
            } else if (probe_runtime || health != "unknown")
                && runtime.status == ColabRuntimeState::Running
            {
                runtime.endpoint_health = health.into();
            }
        }
        if matches!(
            status.status,
            ColabRuntimeState::Unknown | ColabRuntimeState::Stopped
        ) && let Some(running) = fleet
            .runtimes
            .iter()
            .find(|r| r.status == ColabRuntimeState::Running)
        {
            status.status = ColabRuntimeState::Running;
            status.gpu_tier = Some(running.tier);
        }
    }
    if live_health.is_none()
        && matches!(
            status.status,
            ColabRuntimeState::Unknown | ColabRuntimeState::Stopped
        )
        && status
            .fleet
            .as_ref()
            .is_none_or(|f| f.runtimes.iter().all(|r| r.lease_id.is_none()))
    {
        let health = probe_once(GpuTier::T4);
        if matches!(health, "healthy" | "authorization required") {
            status.status = ColabRuntimeState::Running;
            status.gpu_tier = Some(GpuTier::T4);
            live_health = Some((health, GpuTier::T4));
        }
    }
    live_health.map(|(h, _)| h)
}

fn build_status_payload(
    status: ColabStatus,
    probe_runtime: bool,
    mut probe_tier: impl FnMut(GpuTier) -> &'static str,
    fallback_health: impl FnOnce(&ColabStatus) -> &'static str,
) -> Value {
    let mut status = status.sanitized();
    let mut probed_tiers: std::collections::BTreeMap<&'static str, &'static str> =
        std::collections::BTreeMap::new();
    let live_health = apply_live_runtime_probes(&mut status, probe_runtime, |tier| {
        *probed_tiers
            .entry(probe::endpoint(tier))
            .or_insert_with(|| probe_tier(tier))
    });
    let endpoint = status.gpu_tier.map(probe::endpoint);
    let mut payload = json!({
        "schema_version": SCHEMA_VERSION,
        "status": status.status,
        "gpu_tier": status.gpu_tier,
        "endpoint_url": endpoint,
        "model": status.model,
        "settled_cu": status.settled_cu,
        "daily_settled_cu": status.daily_settled_cu,
        "cap_cu": status.cap_cu,
        "daily_cu_cap": status.daily_cu_cap,
        "per_runtime_cu_cap": status.per_runtime_cu_cap,
        "lock_held": status.lock_held,
        "idle_timeout_s": status.idle_timeout_s,
        "always_active": status.always_active,
    });
    if let Some(fleet) = status.fleet.clone() {
        payload["fleet"] = json!(fleet);
    }
    if probe_runtime {
        let health = match (status.status, status.gpu_tier) {
            (ColabRuntimeState::Running, Some(tier)) => probed_tiers
                .get(probe::endpoint(tier))
                .copied()
                .unwrap_or_else(|| fallback_health(&status)),
            _ => "unknown",
        };
        payload["endpoint_health"] = json!(health);
    } else if let Some(health) = live_health {
        payload["endpoint_health"] = json!(health);
    }
    if let Some(last_error) = status.last_error
        && let Some(obj) = payload.as_object_mut()
    {
        obj.insert("last_error".to_owned(), Value::String(last_error));
    }
    payload
}

fn status_response(status: ColabStatus, probe_runtime: bool) -> Response {
    let payload = build_status_payload(
        status,
        probe_runtime,
        |tier| {
            if probe_runtime {
                probe::runtime_health(tier)
            } else {
                probe::cached_runtime_health(tier)
            }
        },
        |status| probe::health(status, &crate::provider_ingest::LoopbackIngestTransport),
    );
    json_response(200, &payload)
}

/// Fixed explanation for `cu_budget_unknown`: the start guard refuses fail-closed.
const COLAB_CU_BUDGET_UNKNOWN_MESSAGE: &str = "Colab CU budget unknown. Check budget.json. First start requires a positive balance in colab_balance.json and a matching runner cap.";
/// Fixed explanation when the daemon has no Colab controller attached.
pub(crate) const COLAB_NO_CONTROLLER_MESSAGE: &str =
    "fw-daemon has no Colab controller attached; restart fw-daemon with its HTTP API enabled";

/// Error body with a daemon-authored `message`. Messages never echo request bytes.
pub(crate) fn colab_error_message(status: u16, code: &str, message: &str) -> Response {
    json_response(
        status,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": { "code": code, "message": message }
        }),
    )
}

/// 503 for a daemon without a Colab controller (shared by every Colab route).
pub(crate) fn colab_no_controller() -> Response {
    colab_error_message(
        503,
        "colab_controller_unavailable",
        COLAB_NO_CONTROLLER_MESSAGE,
    )
}

/// Error body with the sanitized controller-authored detail, or the bare code when empty.
fn colab_error_detail(status: u16, code: &str, detail: &str) -> Response {
    match sanitize_colab_error_detail(detail) {
        Some(message) => colab_error_message(status, code, &message),
        None => error(status, code),
    }
}

pub(crate) fn map_colab_error(err: ColabError) -> Response {
    match err {
        ColabError::Unavailable(detail) => {
            colab_error_detail(503, "colab_controller_unavailable", &detail)
        }
        ColabError::CuCapReached { settled_cu, cap_cu } => json_response(
            409,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "error": {
                    "code": "cu_cap_reached",
                    "settled_cu": settled_cu,
                    "cap_cu": cap_cu,
                    "message": format!(
                        "Colab CU cap reached ({settled_cu:.2}/{cap_cu:.2} CU); raise the Colab CU/day limit or wait for the daily reset"
                    ),
                }
            }),
        ),
        ColabError::CuBalanceExhausted => {
            colab_error_message(409, "cu_balance_exhausted", "Colab CU balance exhausted")
        }
        ColabError::CuBudgetUnknown => {
            colab_error_message(503, "cu_budget_unknown", COLAB_CU_BUDGET_UNKNOWN_MESSAGE)
        }
        ColabError::InvalidRequest(detail) => colab_error_detail(400, "invalid_request", &detail),
        ColabError::Conflict(detail) => colab_error_detail(409, "colab_state_conflict", &detail),
        ColabError::Internal(detail) => colab_error_detail(500, "colab_internal_error", &detail),
    }
}

pub(crate) fn parse_strict_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    if body.len() > MAX_COLAB_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: MAX_COLAB_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))
}

pub(crate) fn reject_query(head: &Head<'_>) -> Result<(), Response> {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    Ok(())
}

/// Handle `GET` / `HEAD` `/v1/colab/status`.
///
/// When no [`ColabController`] is attached, returns `200` with
/// [`ColabStatus::unknown()`] (`status: "unknown"`, `settled_cu: null`,
/// `cap_cu: null`) so unknown state is never coerced to `0`.
pub(crate) fn respond_colab_status(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let probe_runtime = head.path == COLAB_PROBE_PATH && head.method == "GET";
    let Some(controller) = controller else {
        return status_response(ColabStatus::unknown(), probe_runtime);
    };
    match controller.status() {
        Ok(status) => status_response(status, probe_runtime),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/start`.
///
/// Validates optional `{ "tier": "t4" | "l4" | "a100" | "g4" | "h100", "project": "..." }`,
/// checks CU cap fail-closed via `controller.status()`, and triggers startup.
pub(crate) fn respond_colab_start(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    let req: ColabStartRequest = if head.body.iter().all(u8::is_ascii_whitespace) {
        ColabStartRequest::default()
    } else {
        match parse_strict_json(head.body) {
            Ok(parsed) => parsed,
            Err(resp) => return resp,
        }
    };
    if let Some(project) = req.project.as_deref()
        && !validate_project_name(project)
    {
        return error(400, "invalid_project");
    }
    let Some(controller) = controller else {
        return colab_no_controller();
    };
    let current = match controller.status() {
        Ok(status) => status,
        Err(err) => return map_colab_error(err),
    };
    if let Err(err) = controller.check_start_budget(&current) {
        return map_colab_error(err);
    }
    match controller.start(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `POST /v1/colab/stop`.
///
/// A failed stop latches the teardown lock. A verify-only probe leaves locks unchanged.
pub(crate) fn respond_colab_stop(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(405, "method_not_allowed", Some("POST"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Target {
        runtime_id: String,
        lease_id: String,
    }
    // Never let an invalid verification request fall through to an untargeted stop.
    if parse_strict_json::<Value>(head.body).ok() == Some(json!({"verify_only": true})) {
        let Some(controller) = controller else {
            return colab_no_controller();
        };
        return match controller.verify_idle() {
            Ok(()) => json_response(
                200,
                &json!({
                    "teardown_verified": true, "sessions": 0, "active_assignments": 0, "cu_per_hour": 0
                }),
            ),
            Err(err) => map_colab_error(err),
        };
    }
    let target = if head.body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        match parse_strict_json::<Target>(head.body) {
            Ok(t) => Some(t),
            Err(_) => return error(400, "unexpected_body"),
        }
    };
    let Some(controller) = controller else {
        return colab_no_controller();
    };
    let result = match target {
        Some(t) => controller.stop_runtime(&t.runtime_id, &t.lease_id),
        None => controller.stop(),
    };
    match result {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

/// Handle `PATCH /v1/colab/settings`.
///
/// Updates `{ "always_active": bool, "daily_cu_cap": f64 }` fail-closed.
pub(crate) fn respond_colab_settings(
    head: &Head<'_>,
    controller: Option<&Arc<dyn ColabController>>,
) -> Response {
    if head.method != "PATCH" {
        return error_with_allow(405, "method_not_allowed", Some("PATCH"));
    }
    if let Err(resp) = reject_query(head) {
        return resp;
    }
    if head.body.is_empty() {
        return error(400, "empty_body");
    }
    let req: ColabSettingsRequest = match parse_strict_json(head.body) {
        Ok(parsed) => parsed,
        Err(resp) => return resp,
    };
    if let Err(code) = validate_settings_request(&req) {
        return error(400, code);
    }
    let Some(controller) = controller else {
        return colab_no_controller();
    };
    match controller.update_settings(&req) {
        Ok(status) => status_json_response(status),
        Err(err) => map_colab_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_probe_promotes_unknown_t4_runtime_and_status_to_running_healthy() {
        let mut status = ColabStatus {
            status: ColabRuntimeState::Unknown,
            gpu_tier: Some(GpuTier::T4),
            fleet: Some(RuntimeFleet {
                max_concurrent_runtimes: 1,
                runtimes: vec![RuntimeInfo {
                    runtime_id: "t4-qwen4-abliterated".into(),
                    tier: GpuTier::T4,
                    status: ColabRuntimeState::Unknown,
                    endpoint_url: Some(probe::endpoint(GpuTier::T4).into()),
                    endpoint_health: "unknown".into(),
                    pinned: true,
                    lease_id: None,
                    job: None,
                    busy: None,
                    idle_timeout_s: None,
                    settled_cu: 1.5,
                    committed_cu: None,
                    cu_per_hour: None,
                    teardown_verified: false,
                }],
                cu_per_hour: None,
                committed_cu: None,
                active_workers: None,
            }),
            ..ColabStatus::unknown()
        };

        let unreachable = apply_live_runtime_probes(&mut status, false, |_| "unreachable");
        assert_eq!(unreachable, None);
        assert_eq!(status.status, ColabRuntimeState::Unknown);
        assert_eq!(
            status.fleet.as_ref().unwrap().runtimes[0].status,
            ColabRuntimeState::Unknown
        );

        let healthy = apply_live_runtime_probes(&mut status, false, |_| "healthy");
        assert_eq!(healthy, Some("healthy"));
        assert_eq!(status.status, ColabRuntimeState::Running);
        assert_eq!(status.gpu_tier, Some(GpuTier::T4));
        let rt = &status.fleet.as_ref().unwrap().runtimes[0];
        assert_eq!(rt.status, ColabRuntimeState::Running);
        assert_eq!(rt.endpoint_health, "healthy");
        // A healthy HTTP probe cannot establish the account's hourly rate.
        let url = probe::endpoint(GpuTier::T4);
        assert!(!status.fleet.as_ref().unwrap().can_dispatch(&status, url));
        let fleet = status.fleet.as_mut().unwrap();
        fleet.runtimes[0].cu_per_hour = Some(1.32);
        fleet.cu_per_hour = Some(1.32);
        assert!(
            status
                .fleet
                .as_ref()
                .unwrap()
                .can_dispatch(&status, probe::endpoint(GpuTier::T4))
        );

        let auth = apply_live_runtime_probes(&mut status, false, |_| "authorization required");
        assert_eq!(auth, Some("authorization required"));
        assert_eq!(
            status.fleet.as_ref().unwrap().runtimes[0].endpoint_health,
            "authorization required"
        );
        assert!(
            !status
                .fleet
                .as_ref()
                .unwrap()
                .can_dispatch(&status, probe::endpoint(GpuTier::T4))
        );
    }

    #[test]
    fn live_probe_keeps_funded_managed_runtime_dispatchable_and_blocks_stale_or_unauth() {
        let url = probe::endpoint(GpuTier::T4).to_owned();
        let make_managed = |state, health: &str| ColabStatus {
            status: state,
            gpu_tier: Some(GpuTier::T4),
            daily_settled_cu: Some(2.0),
            daily_cu_cap: Some(20.0),
            fleet: Some(RuntimeFleet {
                max_concurrent_runtimes: 2,
                runtimes: vec![RuntimeInfo {
                    runtime_id: "t4-qwen4-abliterated".into(),
                    tier: GpuTier::T4,
                    status: state,
                    endpoint_url: Some(url.clone()),
                    endpoint_health: health.into(),
                    pinned: true,
                    lease_id: Some("standing".into()),
                    job: Some("build".into()),
                    busy: Some(false),
                    idle_timeout_s: Some(60),
                    settled_cu: 2.0,
                    committed_cu: Some(6.0),
                    cu_per_hour: Some(1.32),
                    teardown_verified: false,
                }],
                cu_per_hour: Some(1.32),
                committed_cu: Some(6.0),
                active_workers: Some(0),
            }),
            ..ColabStatus::unknown()
        };

        // Running managed runtime probed healthy remains dispatchable.
        let mut funded = make_managed(ColabRuntimeState::Running, "ready");
        assert_eq!(
            apply_live_runtime_probes(&mut funded, true, |_| "healthy"),
            Some("healthy")
        );
        assert!(funded.fleet.as_ref().unwrap().can_dispatch(&funded, &url));

        // Running managed runtime probed "authorization required" fails closed.
        assert_eq!(
            apply_live_runtime_probes(&mut funded, true, |_| "authorization required"),
            Some("authorization required")
        );
        assert!(!funded.fleet.as_ref().unwrap().can_dispatch(&funded, &url));

        // Stale managed runtime (Unknown) is not promoted to Running/healthy and fails closed.
        let mut stale = make_managed(ColabRuntimeState::Unknown, "unknown");
        assert_eq!(
            apply_live_runtime_probes(&mut stale, true, |_| "healthy"),
            None
        );
        assert_eq!(stale.status, ColabRuntimeState::Unknown);
        assert_eq!(
            stale.fleet.as_ref().unwrap().runtimes[0].status,
            ColabRuntimeState::Unknown
        );
        assert!(!stale.fleet.as_ref().unwrap().can_dispatch(&stale, &url));
    }

    #[test]
    fn colab_tier_probes_are_deduplicated_across_fleet_and_top_level_health() {
        let url = probe::endpoint(GpuTier::T4).to_owned();
        let make_rt = |id: &str| RuntimeInfo {
            runtime_id: id.into(),
            tier: GpuTier::T4,
            status: ColabRuntimeState::Running,
            endpoint_url: Some(url.clone()),
            endpoint_health: "unknown".into(),
            pinned: false,
            lease_id: Some(format!("lease-{id}")),
            job: None,
            busy: Some(false),
            idle_timeout_s: Some(60),
            settled_cu: 1.0,
            committed_cu: Some(2.0),
            cu_per_hour: Some(1.32),
            teardown_verified: false,
        };
        let status = ColabStatus {
            status: ColabRuntimeState::Running,
            gpu_tier: Some(GpuTier::T4),
            fleet: Some(RuntimeFleet {
                max_concurrent_runtimes: 2,
                runtimes: vec![make_rt("rt-1"), make_rt("rt-2")],
                cu_per_hour: Some(1.32),
                committed_cu: Some(2.0),
                active_workers: Some(0),
            }),
            ..ColabStatus::unknown()
        };

        let mut tier_probe_calls = 0usize;
        let mut fallback_calls = 0usize;
        let payload = build_status_payload(
            status,
            true,
            |_tier| {
                tier_probe_calls += 1;
                "healthy"
            },
            |_status| {
                fallback_calls += 1;
                "unreachable"
            },
        );
        assert_eq!(tier_probe_calls, 1, "duplicate tier probes must be deduplicated");
        assert_eq!(
            fallback_calls, 0,
            "top-level probe must reuse fleet-probed running tier result"
        );
        assert_eq!(payload["endpoint_health"], "healthy");
    }
}
