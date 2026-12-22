use super::{config::load_skill_config, resolve_skill_dir_for_state_dir};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

pub(super) fn empty_status() -> Value {
    json!({"weekly_pct":null,"weekly_left_m":null,"weekly_elapsed_pct":null,"session_pct":null,
        "session_window":null,"session_window_src":null,"session_left_m":null,"session_budget_m":null,
        "session_budget_src":null,"reset":null,"reset_src":null,"reading":null,"level":null,"pace_line":null})
}

/// Read the live `status.json` from `dir` and overlay persisted pacing modes and
/// pre-reset burn windows. Returns `None` if `status.json` is missing, unreadable,
/// or not a JSON object.
pub(crate) fn load_live_status(dir: &Path) -> Option<Value> {
    let status_path = dir.join("status.json");
    let raw = std::fs::read_to_string(&status_path).ok()?;
    let mut status: Value = serde_json::from_str(&raw).ok()?;
    if !status.is_object() {
        return None;
    }
    // Persisted operator pacing holds are read live on every dispatch so a hold set
    // after the last status write is still strictly honored.
    let config = resolve_skill_dir_for_state_dir(dir)
        .map(|skill| load_skill_config(&skill))
        .unwrap_or(Value::Null);
    let toggles = crate::toggles::ToggleStore::new(dir).load();
    overlay_persisted_pacing_modes(&mut status, &config, toggles.as_ref().ok());
    match toggles {
        Ok(toggles) => {
            crate::dispatch_eval::overlay_pre_reset_burn_windows(&mut status, &toggles)
        }
        Err(_) => {
            if let Some(status) = status.as_object_mut() {
                status.insert(
                    "pre_reset_burn_settings_unavailable".into(),
                    Value::Bool(true),
                );
            }
        }
    }
    Some(status)
}

/// Live `(status, providers)` source for scheduled `"auto"` cloud fallback: the daemon's
/// own freshly written `status.json` plus the loaded provider registry.
pub(super) fn schedule_cloud_snapshot(
    dir: &Path,
    providers: Value,
) -> Arc<crate::web_host_routes::ScheduleCloudSnapshot> {
    let dir = dir.to_path_buf();
    Arc::new(move || Some((load_live_status(&dir)?, providers.clone())))
}

/// Resolve each provider from toggles, then legacy config, then the status snapshot.
pub(crate) fn overlay_persisted_pacing_modes(
    status: &mut Value,
    config: &Value,
    toggles: Option<&crate::toggles::ToggleState>,
) {
    let mut persisted: Vec<(String, String)> = Vec::new();
    if let Some(modes) = config
        .get("provider_pacing_modes")
        .and_then(Value::as_object)
    {
        for (k, v) in modes {
            if let Some(m) = v.as_str() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    let legacy_count = persisted.len();
    if let Some(t) = toggles {
        for (k, v) in &t.provider_pacing {
            if let Some(m) = v.mode.as_deref() {
                persisted.push((k.to_ascii_lowercase(), m.trim().to_owned()));
            }
        }
    }
    if persisted.is_empty() {
        return;
    }
    let Some(obj) = status.as_object_mut() else {
        return;
    };
    let entry = obj
        .entry("provider_pacing_modes")
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(serde_json::Map::new());
    }
    let Some(modes) = entry.as_object_mut() else {
        return;
    };
    for (k, m) in persisted.drain(..legacy_count) {
        // Without an explicit toggle, retain the conservative snapshot fallback.
        if !modes.get(&k).and_then(Value::as_str).is_some_and(|v| v.trim().eq_ignore_ascii_case("hold")) {
            modes.insert(k, Value::String(m));
        }
    }
    // Dispatch checks every cloud alias. Drop stale snapshot/config aliases first,
    // then restore every explicit toggle, including independent operator holds.
    for (key, _) in &persisted {
        clear_cloud_aliases(modes, key);
    }
    for (k, m) in persisted {
        modes.insert(k, Value::String(m));
    }
}

pub(crate) fn clear_cloud_aliases(modes: &mut serde_json::Map<String, Value>, key: &str) {
    if matches!(key, "gemini" | "antigravity" | "agy" | "claude" | "anthropic" | "openai" | "codex") {
        let aliases = crate::web_host_routes::provider_name_aliases(key);
        modes.retain(|id, _| !aliases.iter().any(|alias| id.eq_ignore_ascii_case(alias)));
    }
}

#[test]
fn pacing_toggle_supersedes_stale_holds() {
    for mode in fw_contract::settings::ProviderPacingMode::ALL.map(|mode| mode.as_str()) {
        let mut status = json!({"provider_pacing_modes":{"gemini":"hold","antigravity":"hold"}});
        let config = json!({"provider_pacing_modes":{"gemini":"hold","codex":"slow"}});
        let mut state = crate::toggles::ToggleState::default();
        state.provider_pacing.entry("gemini".into()).or_default().mode = Some(mode.into());
        overlay_persisted_pacing_modes(&mut status, &config, Some(&state));
        assert_eq!(status["provider_pacing_modes"], json!({"gemini":mode,"codex":"slow"}));
    }
}
