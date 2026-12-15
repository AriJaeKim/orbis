use super::*;

pub(super) fn respond_dispatch_evaluate(
    head: &Head<'_>,
    snap: &Snapshot,
    now: DateTime<Utc>,
    host_memory: Option<MemorySnapshot>,
) -> Response {
    if head.method != "POST" {
        return error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::DispatchEvaluate)),
        );
    }
    let input: DispatchEvalRequest =
        match parse_json_body_with_limit(head.body, MAX_DISPATCH_EVAL_BODY_BYTES) {
            Ok(v) => v,
            Err(r) => return r,
        };
    let Ok(policy) = fw_core::managed_policy::read_system_managed_policy() else {
        return error(503, crate::managed::UNAVAILABLE);
    };
    let decision = crate::dispatch_eval::evaluate_for_tier(
        &input,
        snap.status,
        snap.providers,
        host_memory,
        now,
        Default::default(),
        |kind| crate::managed::allows(policy.as_ref(), kind.as_str()),
    );
    let body = json!({
        "schema_version": SCHEMA_VERSION,
        "allowed": decision.allowed,
        "provider": decision.provider,
        "model": decision.model,
        "effort": decision.effort,
        "effective_risk": decision.effective_risk,
        "escalated_risk": decision.escalated_risk,
        "reason": decision.reason,
        "considered_providers": decision.considered_providers,
        "fallback": decision.fallback,
    });
    json_response(200, &body)
}
