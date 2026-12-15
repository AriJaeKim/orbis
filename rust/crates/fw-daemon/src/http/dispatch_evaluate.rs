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
    let decision = evaluate_at(&input, snap.status, snap.providers, host_memory, now);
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
