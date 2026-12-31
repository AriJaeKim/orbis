use super::*;

/// Policy keys that can lock the refill RAM limit, and where each value holds it.
const REFILL_RAM: [(&str, &str); 3] = [
    ("toggles.engine_settings.slot_refill.max_ram_pct", ""),
    ("toggles.engine_settings.slot_refill", "/max_ram_pct"),
    ("toggles.engine_settings", "/slot_refill/max_ram_pct"),
];
const HOST_GUARDS: &str = "/engine_settings/slot_refill/host_guards";

/// Lower host guards to a managed RAM limit, so a guard cannot raise it.
fn cap_guards(guards: &mut serde_json::Value, ceiling: Option<u64>) {
    let Some(ceiling) = ceiling else { return };
    for guard in guards.as_array_mut().into_iter().flatten() {
        if guard["max_ram_pct"].as_u64().is_some_and(|pct| pct > ceiling) {
            guard["max_ram_pct"] = json!(ceiling);
        }
    }
}

/// Write a managed list the way the store does, with every default present.
/// Otherwise a list that omits an optional field never equals the saved one, and blocks all writes.
fn stored_form<T: serde::Serialize + serde::de::DeserializeOwned>(
    value: serde_json::Value,
) -> Result<serde_json::Value, ToggleError> {
    serde_json::from_value::<Option<Vec<T>>>(value)
        .and_then(serde_json::to_value)
        .map_err(|_| ToggleError::StoreUnavailable)
}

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
    let ram_ceiling = REFILL_RAM
        .iter()
        .filter_map(|(key, at)| {
            let setting = policy.settings.get(*key).filter(|setting| setting.locked)?;
            setting.value.pointer(at)?.as_u64()
        })
        .min();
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
        let mut wanted = setting.value.clone();
        if let Some(guards) = HOST_GUARDS
            .strip_prefix(&format!("/{}", path.replace('.', "/")))
            .and_then(|rest| wanted.pointer_mut(rest))
        {
            cap_guards(guards, ram_ceiling);
        }
        wanted = match path {
            "engine_settings.slot_refill.host_guards" => {
                stored_form::<fw_core::host_guards::HostGuard>(wanted)?
            }
            "engine_settings.slot_refill.project_pools" => {
                stored_form::<fw_core::elastic_pools::ProjectPool>(wanted)?
            }
            _ => wanted,
        };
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
            if matches!(key, "burn_mode_models" | "burn_goals") {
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
        if writing && *slot != wanted {
            return Err(ToggleError::ManagedSettingLocked);
        }
        *slot = wanted;
    }
    if let Some(guards) = value.pointer_mut(HOST_GUARDS) {
        cap_guards(guards, ram_ceiling);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn store(name: &str, settings: serde_json::Value) -> ToggleStore {
        let root = crate::storage::tests::temp_root(name);
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        let policy = json!({"schema_version":1, "organization":"Org", "settings":settings});
        std::fs::write(&store.policy_path, policy.to_string()).unwrap();
        store
    }

    fn apply(store: &ToggleStore, patch: serde_json::Value) -> Result<(), ToggleError> {
        store.apply_patch(&serde_json::from_value(patch).unwrap(), 1).map(|_| ())
    }

    fn ram_limits(store: &ToggleStore) -> Vec<Option<u8>> {
        let refill = store.load().unwrap().engine_settings.unwrap().slot_refill;
        refill.guards().iter().map(|guard| guard.max_ram_pct).collect()
    }

    #[test]
    fn managed_ram_lock_caps_host_guards() {
        let lock = json!({"locked":true, "value":70});
        let engine = |guards| json!({"engine_settings":{
            "disk_free_gb":50, "tailscale_enabled":false, "tailscale_hosts":"", "phone_https_bridge":false,
            "parallel_streams":null, "limits":{},
            "slot_refill":{"enabled":true, "min_active_streams":1, "max_ram_pct":70, "host_guards":guards}
        }});
        let guards = json!([{"host":"local","max_ram_pct":90}, {"host":"tower","max_ram_pct":60},
            {"host":"*","max_cpu_pct":95,"max_ram_pct":95}]);

        let user = store("managed-ram-guards", json!({(REFILL_RAM[0].0):lock}));
        apply(&user, engine(guards.clone())).unwrap();
        assert_eq!(ram_limits(&user), [Some(70), Some(60), Some(70)]);
        apply(&user, json!({"auto_clear":true})).unwrap();
        assert_eq!(ram_limits(&user), [Some(70), Some(60), Some(70)]);

        // Managed guards obey the managed RAM limit, and other settings stay writable.
        let managed = store("managed-ram-and-guards", json!({
            (REFILL_RAM[0].0):lock, "toggles.engine_settings.slot_refill.host_guards":{"locked":true, "value":guards}}));
        assert_eq!(ram_limits(&managed), [Some(70), Some(60), Some(70)]);
        apply(&managed, json!({"auto_clear":true})).unwrap();
        assert_eq!(apply(&managed, engine(json!([]))), Err(ToggleError::ManagedSettingLocked));

        let pools = store("managed-pools", json!({
            "toggles.engine_settings.slot_refill.project_pools":{"locked":true, "value":[{"project_id":"orbis"}]}}));
        apply(&pools, json!({"auto_clear":true})).unwrap();
        // A write that leaves the pools out keeps them. A write that replaces them is refused.
        let mut edit = engine(json!([]));
        apply(&pools, edit.clone()).unwrap();
        edit["engine_settings"]["slot_refill"]["project_pools"] = json!([]);
        assert_eq!(apply(&pools, edit), Err(ToggleError::ManagedSettingLocked));

        // A locked parent object limits managed guards the same way.
        let engine_value = engine(guards.clone())["engine_settings"].clone();
        for (name, key, value) in [
            ("managed-ram-refill", REFILL_RAM[1].0, engine_value["slot_refill"].clone()),
            ("managed-ram-engine", REFILL_RAM[2].0, engine_value),
        ] {
            let parent = store(name, json!({(key):{"locked":true, "value":value}}));
            assert_eq!(ram_limits(&parent), [Some(70), Some(60), Some(70)], "{key}");
        }

        // A default is not a lock.
        let open = store("managed-ram-default", json!({(REFILL_RAM[0].0):{"locked":false, "value":70}}));
        apply(&open, engine(guards)).unwrap();
        assert_eq!(ram_limits(&open), [Some(90), Some(60), Some(95)]);
    }
}
