use super::*;
use crate::runner::SessionService;

pub(crate) fn pace_models(
    toggles: &ToggleState,
    providers: &serde_json::Value,
) -> Vec<serde_json::Value> {
    let mut rows = Vec::new();
    for tier in crate::auto_task_routing::TaskTier::ALL {
        for (provider, model) in tier.models(providers) {
            rows.push(json!({
                "provider":provider.as_str(), "model":model, "tier":tier.id(),
                "burn_mode":toggles.is_model_burn_enabled(provider.as_str(), model),
            }));
        }
    }
    rows
}

pub(super) fn parse_toggle_patch(body: &[u8]) -> Result<TogglePatch, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > MAX_TOGGLES_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let limits = Limits {
        max_bytes: MAX_TOGGLES_BODY_BYTES,
        ..Limits::default()
    };
    let value = parse_strict(body, limits).map_err(|_| error(400, "invalid_json"))?;
    if !value.is_object() {
        return Err(error(400, "invalid_request"));
    }
    if value.get("pq_tls").is_some_and(serde_json::Value::is_null) {
        return Err(error(400, "invalid_request"));
    }
    // Stored values tolerate future fields. Reject typos on the wire before deserializing.
    let refill = [
        "enabled",
        "min_active_streams",
        "max_active_streams",
        "burn_min_streams",
        "max_ram_pct",
        "project_pools",
        "host_guards",
    ];
    let pool = [
        "project_id", "label", "enabled", "min_workers", "max_workers",
        "priority_weight", "stretch_enabled", "preferred_hosts", "refill_mode",
    ];
    let guard = ["host", "max_cpu_pct", "max_ram_pct"];
    let quote = [
        "provider", "model", "cache_ttl_secs", "next_turn_probability", "refresh_output_tokens",
        "input_usd_per_token", "cache_read_usd_per_token", "output_usd_per_token",
    ];
    for (path, fields) in [
        ("/engine_settings/slot_refill", refill.as_slice()),
        ("/maximize_usage/cache_quote", quote.as_slice()),
        ("/expected_maximize_usage/cache_quote", quote.as_slice()),
    ] {
        if let Some(serde_json::Value::Object(obj)) = value.pointer(path)
            && obj.keys().any(|key| !fields.contains(&key.as_str()))
        {
            return Err(error(400, "invalid_request"));
        }
    }
    for (list, allowed) in [("project_pools", pool.as_slice()), ("host_guards", &guard)] {
        if let Some(rows) = value["engine_settings"]["slot_refill"][list].as_array()
            && rows.iter().filter_map(|row| row.as_object()).flat_map(|row| row.keys())
                .any(|key| !allowed.contains(&key.as_str()))
        {
            return Err(error(400, "invalid_request"));
        }
    }
    let preserve_pool_refill_modes: std::collections::BTreeSet<String> = value["engine_settings"]
        ["slot_refill"]["project_pools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_object())
        .filter(|obj| !obj.contains_key("refill_mode"))
        .filter_map(|obj| obj.get("project_id").and_then(serde_json::Value::as_str))
        .map(str::to_owned)
        .collect();
    let mut patch: TogglePatch =
        serde_json::from_value(value).map_err(|_| error(400, "invalid_request"))?;
    patch.preserve_pool_refill_modes = preserve_pool_refill_modes;
    patch.validate().map_err(map_toggle_error)?;
    Ok(patch)
}

pub(crate) fn map_toggle_error(err: ToggleError) -> Response {
    match err {
        ToggleError::ManagedSettingLocked => error(403, "managed_setting_locked"),
        ToggleError::StoreUnavailable => error(503, "store_unavailable"),
        ToggleError::InvalidInput("maximize_usage_changed") => error(409, "maximize_usage_changed"),
        ToggleError::InvalidInput(code) => error(400, code),
        ToggleError::TooManyProviders => error(400, "too_many_providers"),
    }
}

/// Handle `GET` / `HEAD` / `POST` / `PATCH` `/v1/toggles` after auth preflight.
pub(crate) fn respond_toggles(
    head: &Head<'_>,
    store: Option<&ToggleStore>,
    sessions: Option<&SessionService>,
    now: DateTime<Utc>,
    skill_dir: Option<&Path>,
    providers: &serde_json::Value,
) -> Response {
    if !matches!(head.method, "GET" | "HEAD" | "POST" | "PATCH") {
        return error_with_allow(405, "method_not_allowed", Some("GET, HEAD, POST, PATCH"));
    }
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(store) = store else {
        return error(503, "endpoint_unavailable");
    };
    // Read before any write, and serialize changes with PUT /v1/context-policy.
    // Standalone toggle stores have no session runtime to project.
    let threads = sessions.map(SessionService::thread_store);
    let Ok(guard) = threads.as_ref().map(|store| store.lock()).transpose() else {
        return error(503, "context_policy_unavailable");
    };
    // An unreadable policy only blocks changes to its own two flags.
    let (previous, unavailable) = match guard.as_deref().map(|s| s.context_policy()).transpose() {
        Ok(policy) => (policy, false),
        Err(_) => (None, true),
    };
    let flags = previous.as_ref().map(|p| (p.auto_clear_enabled, p.auto_restore_enabled));
    let project = |mut state: ToggleState| {
        if let Some((clear, restore)) = flags {
            state.auto_clear = clear;
            state.auto_restore = restore;
        }
        state
    };
    // Report unknown flags as null, never as the stale copy in toggles.json.
    let shown = |state: &ToggleState| {
        let mut value = json!(state);
        if unavailable {
            value["auto_clear"] = serde_json::Value::Null;
            value["auto_restore"] = serde_json::Value::Null;
        }
        value
    };
    if matches!(head.method, "GET" | "HEAD") {
        let snapshot = store.load().map(project);
        drop(guard);
        return match snapshot {
            Ok(toggles) => json_response(
                200,
                &json!({
                    "schema_version": SCHEMA_VERSION,
                    "tls_group": head.tls_group,
                    "toggles": shown(&toggles),
                    "pace_models": pace_models(&toggles, providers),
                    "provider_pacing": toggles.provider_pacing,
                    "burn_goals": toggles.burn_goals,
                    "auto_routing_models": model_choices(providers),
                }),
            ),
            Err(err) => map_toggle_error(err),
        };
    }
    let mut patch = match parse_toggle_patch(head.body) {
        Ok(patch) => patch,
        Err(resp) => return resp,
    };
    if patch.auto_routing_rules.iter().flatten().any(|rule| {
        rule.is_pinned() && rule.pinned_provider(providers).is_none_or(|p|
            !crate::web_host_routes::SCHEDULE_TOOL_CAPABLE_PROVIDERS.contains(&p))
    }) {
        return error(400, "invalid_auto_routing_model_for_tier");
    }
    let changes_mode = patch.provider_pacing.as_ref().is_some_and(|entries| {
        entries.values().any(|entry| entry.as_ref().is_none_or(|p| p.mode.is_some()))
    });
    let chosen = (patch.auto_clear.is_some(), patch.auto_restore.is_some());
    let changes_context = chosen.0 || chosen.1;
    if changes_context && unavailable {
        return error(503, "context_policy_unavailable");
    }

    // Never import the sibling flag from stale toggles.json.
    if changes_context && let Some((clear, restore)) = flags {
        patch.auto_clear.get_or_insert(clear);
        patch.auto_restore.get_or_insert(restore);
    }
    // The store calls the mirror only after validation and managed-policy checks.
    let mirror = |state: &ToggleState| {
        match (guard.as_deref(), sessions, previous) {
            (Some(store), Some(service), Some(old)) if changes_context => {
                ContextWrite::apply(store, service, old, state, chosen).map(Some)
            }
            _ => Ok(None),
        }
    };
    let result = if let Some(dir) = skill_dir.filter(|_| changes_mode) {
        crate::http::save_pacing_patch(dir, store, &patch, now.timestamp_millis(), None, mirror)
            .map(|(state, _)| state)
    } else {
        store.apply_patch_with_mirror(&patch, now.timestamp_millis(), mirror).map_err(map_toggle_error)
    };
    drop(guard);
    let result = if changes_context { result } else { result.map(project) };
    match result {
        Ok(toggles) => json_response(
            200,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "ok": true,
                "tls_group": head.tls_group,
                "toggles": shown(&toggles),
                "provider_pacing": toggles.provider_pacing,
                "burn_goals": toggles.burn_goals,
                "auto_routing_models": model_choices(providers),
            }),
        ),
        Err(resp) => resp,
    }
}
