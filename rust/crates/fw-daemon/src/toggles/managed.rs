use super::*;

// Managed paths use the serialized toggle schema. Compare the merged state so
// legacy aliases, map removal and whole-object replacement cannot bypass a lock.
pub(super) fn managed_settings(
    state: ToggleState,
    policy: Option<&fw_core::managed_policy::ManagedPolicy>,
    defaults: bool,
    writing: bool,
) -> Result<ToggleState, ToggleError> {
    let Some(policy) = policy.filter(|p| !p.settings.is_empty()) else {
        return Ok(state);
    };
    let mut value = serde_json::to_value(state).map_err(|_| ToggleError::StoreUnavailable)?;
    let mut sharing_lock = None;
    for (key, setting) in &policy.settings {
        let Some(path) = key.strip_prefix("toggles.") else {
            continue;
        };
        if !setting.locked && !defaults {
            continue;
        }
        let local_llms = match path {
            "share_tailscale_local_llms" | "fleet_sharing.local_llms" => Some(&setting.value),
            "fleet_sharing" => setting.value.get("local_llms"),
            _ => None,
        };
        if setting.locked
            && let Some(v) = local_llms
        {
            let share = v.as_bool().ok_or(ToggleError::StoreUnavailable)?;
            if sharing_lock.replace(share).is_some_and(|old| old != share) {
                return Err(ToggleError::StoreUnavailable);
            }
        }
        let mut slot = &mut value;
        let mut path = path;
        if matches!(
            path.split('.').next(),
            Some("persisted_revision" | "schema_version" | "updated_at_ms")
        ) {
            return Err(ToggleError::StoreUnavailable);
        }
        while let Some((key, rest)) = path.split_once('.') {
            slot = slot
                .as_object_mut()
                .ok_or(ToggleError::StoreUnavailable)?
                .entry(key)
                .or_insert_with(|| match key {
                    "engine_settings" => json!(state::EngineSettings::default()),
                    "slot_refill" => json!(fw_core::slot_refill::SlotRefill::default()),
                    "maximize_usage" => json!(MaximizeUsageSettings::default()),
                    _ => json!({}),
                });
            path = rest;
            if key == "burn_mode_models" {
                break;
            } // Model IDs may contain dots.
            if matches!(key, "providers" | "provider_pacing")
                && let Some((name, _)) = rest.split_once('.')
                && !writing
            {
                slot.as_object_mut()
                    .ok_or(ToggleError::StoreUnavailable)?
                    .entry(name)
                    .or_insert_with(|| {
                        if key == "providers" {
                            json!(ProviderToggleSettings::default())
                        } else {
                            json!(ProviderPacingSettings::default())
                        }
                    });
            }
        }
        let slot = slot
            .as_object_mut()
            .ok_or(ToggleError::StoreUnavailable)?
            .entry(path)
            .or_insert(serde_json::Value::Null);
        if writing && *slot != setting.value {
            return Err(ToggleError::ManagedSettingLocked);
        }
        *slot = setting.value.clone();
    }
    let mut state: ToggleState =
        serde_json::from_value(value).map_err(|_| ToggleError::StoreUnavailable)?;
    if let Some(share) = sharing_lock {
        state.share_tailscale_local_llms = share;
        state.fleet_sharing.local_llms = share;
        if !share {
            for peer in state.fleet_sharing.peers.values_mut() {
                if peer.local_llms == Some(true) {
                    if writing {
                        return Err(ToggleError::ManagedSettingLocked);
                    }
                    peer.local_llms = None;
                }
            }
        }
    }
    state
        .validate()
        .map_err(|_| ToggleError::StoreUnavailable)?;
    Ok(state)
}
