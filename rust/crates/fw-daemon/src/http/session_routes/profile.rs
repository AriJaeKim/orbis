#![forbid(unsafe_code)]

use super::*;
use crate::threads::{ThreadKey, profile::effective_policy};

pub(super) fn evaluate(svc: &SessionService, raw: &str, head: &Head<'_>) -> Response {
    let Some(key) = decode_query_component(raw)
        .ok()
        .and_then(|id| ThreadKey::parse(&id).ok())
    else {
        return error(400, "invalid_id");
    };
    let observation: fw_contract::thread_lifecycle::ThreadLifecycleObservation =
        match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
        Ok(body) => body,
        Err(response) => return response,
    };
    let store = svc.thread_store();
    let Ok(store) = store.lock() else {
        return crate::http_guards::internal_error_response();
    };
    let global = match store.context_policy() {
        Ok(p) => p,
        Err(e) => return map_service_error(e.into()),
    };
    let profile = match store.thread_profile(&key) {
        Ok(p) => p,
        Err(e) => return map_service_error(e.into()),
    };
    let policy = effective_policy(&global, Some(&profile)).effective_policy;
    if policy.validate_persisted().is_err() {
        return error(409, "invalid_effective_policy");
    }
    // Evaluate what the prompt path would. An unknown task or effort is left to the verifier.
    let named = |name: &str| serde_json::Value::from(name);
    let resolved = crate::harness_api::resolve_model_policy(
        &policy,
        (&observation.provider, &observation.model),
        Some(observation.context_window),
        serde_json::from_value(named(&observation.task_profile)).ok(),
        observation.effort.as_deref().and_then(|e| serde_json::from_value(named(e)).ok()),
        &store.registry,
    );
    let mut resolved = match resolved {
        Ok((resolved, _)) => resolved,
        Err(response) => return response,
    };
    // A small selected window switches compaction off in favor of clearing. The verifier
    // needs the saved switch, because a blocked clear still compacts.
    resolved.auto_compact_enabled = policy.auto_compact_enabled;
    match crate::context_policy::verifier::evaluate(&observation, &resolved, &profile.runtime) {
        Ok(result) => json_response(200, &json!(result)),
        Err(code) => error(400, code),
    }
}

pub(super) fn respond(
    svc: &SessionService,
    raw: &str,
    head: &Head<'_>,
    health: bool,
    now: DateTime<Utc>,
) -> Response {
    let Some(key) = decode_query_component(raw)
        .ok()
        .and_then(|id| ThreadKey::parse(&id).ok())
    else {
        return error(400, "invalid_id");
    };
    let patch = if head.method == "PATCH" {
        match parse_json_body_with_limit(head.body, MAX_THREAD_PATCH_BODY_BYTES) {
            Ok(patch) => Some(patch),
            Err(response) => return response,
        }
    } else {
        None
    };
    let store = svc.thread_store();
    let Ok(store) = store.lock() else {
        return crate::http_guards::internal_error_response();
    };
    let global = match store.context_policy() {
        Ok(policy) => policy,
        Err(err) => return map_service_error(err.into()),
    };
    let result = match patch {
        Some(patch) => store.patch_thread_profile(&key, patch, now),
        None => store.thread_profile(&key),
    };
    drop(store);
    let profile = match result {
        Ok(profile) => profile,
        Err(err) => return map_service_error(err.into()),
    };
    let resolved = effective_policy(&global, Some(&profile));
    if resolved.effective_policy.validate_persisted().is_err() {
        return error(409, "invalid_effective_policy");
    }
    let mut body = json!({
        "schema_version": profile.schema_version,
        "thread_key": profile.thread_key,
        "revision": profile.revision,
        "effective_policy": resolved.effective_policy,
        "runtime": profile.runtime,
    });
    if health {
        let mut warnings = Vec::new();
        if profile.worktree_missing() {
            warnings.push("worktree_missing");
        }
        if profile.runtime.last_clear_blocked_reason.is_some() {
            warnings.push("clear_blocked");
        }
        body["warnings"] = json!(warnings);
    } else {
        body["updated_at"] = json!(profile.updated_at);
        body["overrides"] = json!(profile.overrides);
        body["bindings"] = json!(profile.bindings);
        body["overridden_fields"] = json!(resolved.overridden_fields);
    }
    json_response(200, &body)
}

#[cfg(test)]
mod tests;
