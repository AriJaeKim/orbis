use super::{config::load_skill_config, resolve_skill_dir_for_state_dir};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

pub(super) fn empty_status() -> Value {
    json!({"weekly_pct":null,"weekly_left_m":null,"weekly_elapsed_pct":null,"session_pct":null,
        "session_window":null,"session_window_src":null,"session_left_m":null,"session_budget_m":null,
        "session_budget_src":null,"reset":null,"reset_src":null,"reading":null,"level":null,"pace_line":null})
}

/// Live `(status, providers)` source for scheduled `"auto"` cloud fallback: the daemon's
/// own freshly written `status.json` plus the loaded provider registry.
pub(super) fn schedule_cloud_snapshot(
    dir: &Path,
    providers: Value,
) -> Arc<crate::web_host_routes::ScheduleCloudSnapshot> {
    let status_path = dir.join("status.json");
    let dir = dir.to_path_buf();
    Arc::new(move || {
        let raw = std::fs::read_to_string(&status_path).ok()?;
        let mut status: Value = serde_json::from_str(&raw).ok()?;
        // Persisted operator pacing holds are read live on every dispatch so a hold set
        // after the last status write is still strictly honored.
        let config = resolve_skill_dir_for_state_dir(&dir)
            .map(|skill| load_skill_config(&skill))
            .unwrap_or(Value::Null);
        let toggles = crate::toggles::ToggleStore::new(&dir).load();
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
        Some((status, providers.clone()))
    })
}

/// Merge persisted pacing modes (`config.json` `provider_pacing_modes` and `toggles.json`
/// `provider_pacing[*].mode`) into `status.provider_pacing_modes`. A persisted `hold` always
/// wins over whatever the status snapshot says.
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
    for (k, m) in persisted {
        let already_hold = modes
            .get(&k)
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("hold"));
        if !already_hold {
            modes.insert(k, Value::String(m));
        }
    }
}
