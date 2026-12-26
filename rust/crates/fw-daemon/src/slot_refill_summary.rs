//! Dashboard view of the last published refill tick.
use super::*;

/// Resolved settings that decide capacity. `tick` stores them with each plan, and
/// `summary` trusts the stored plan only while every one still matches.
pub(super) fn capacity_settings(
    t: &ToggleState,
    policy: &SlotRefillPolicy,
) -> [(&'static str, Value); 8] {
    let max_agents = t.engine_settings.as_ref().and_then(|e| e.limits.max_concurrent_agents);
    [
        ("min_active_streams", json!(policy.target_slots_per_pool)),
        ("burn_mode_floor", json!(policy.burn_mode_floor)),
        ("max_active_streams", json!(policy.max_active_streams)),
        ("max_ram_pct", json!(policy.max_ram_pct)),
        ("max_cpu_pct", json!(policy.effective_max_cpu_pct())),
        ("dynamic_scaling_enabled", json!(policy.dynamic_scaling_enabled)),
        ("max_concurrent_agents", json!(max_agents)),
        ("project_pools", json!(t.engine_settings.as_ref().map(|e| e.slot_refill.pools()).unwrap_or_default())),
    ]
}

/// Members of `group` that may start work now. A held provider runs no streams.
pub(super) fn allowed_providers<'a>(
    snapshot: &SlotSnapshot,
    group: &'a std::collections::BTreeSet<String>,
) -> Vec<&'a String> {
    group
        .iter()
        .filter(|p| snapshot.provider_gates.get(*p) == Some(&ProviderGateDecision::Allow))
        .collect()
}

pub(crate) fn summary(dir: &Path) -> Value {
    let Some((t, policy, _)) = settings(dir) else {
        return json!({"enabled":null,"source":"config_error","dispatch_status":"config_error",
            "min_active_streams":null,"effective_slots":null,"effective_target_slots":null,"resource_headroom_slots":null,
            "max_active_streams":null,"max_ram_pct":null,"max_cpu_pct":null,"ram_pct":null,"cpu_pct":null,
            "active_slots":null,"open_slots":null,"planned_refills":null,"launched":null,
            "burn_mode_floor":null,"burn_active":null,"parallel_providers":null,"serial_providers":null});
    };
    let target = policy.target_slots_per_pool;
    if policy.enabled
        && let Ok(bytes) = read(&dir.join(OUTPUT_FILE), MAX_INPUT_BYTES * 2)
        && let Ok(doc) = serde_json::from_slice::<Value>(&bytes)
        && let Some(at) = doc["observed_at"].as_f64()
        && (0.0..=MAX_INPUT_AGE_S).contains(&(epoch_now() - at))
        && capacity_settings(&t, &policy).iter().all(|(key, value)| doc["summary"][*key] == *value)
    {
        let s = &doc["summary"];
        let eff = s["effective_slots"].as_u64().or_else(|| s["effective_target_slots"].as_u64());
        return json!({
            "enabled": true, "min_active_streams": target, "burn_plan":s["burn_plan"],
            "effective_slots": eff, "effective_target_slots": eff,
            "resource_headroom_slots": s["resource_headroom_slots"].as_u64(),
            "max_active_streams": policy.max_active_streams, "max_ram_pct": policy.max_ram_pct,
            "max_cpu_pct": policy.effective_max_cpu_pct(),
            "ram_pct": s["ram_pct"].as_f64(), "cpu_pct": s["cpu_pct"].as_f64(),
            "dispatch_status":s["dispatch_status"],"launched":s["launched"].as_u64(),
            "burn_mode_floor": policy.burn_mode_floor, "burn_active": s["burn_active"].as_bool(),
            "empty_backlog_paused": s["empty_backlog_paused"].as_bool(),
            "parallel_providers": s["parallel_providers"], "serial_providers": s["serial_providers"],
            "active_slots": s["active_slots"].as_u64(),
            "open_slots": s["open_slots"].as_u64(),
            "planned_refills": s["planned_refills"].as_u64(),
            "source": if s["source"] == "external_input" {"external_input"} else {"daemon_live"}
        });
    }
    json!({"enabled":policy.enabled,"min_active_streams":target,"effective_slots":null,"effective_target_slots":null,
        "resource_headroom_slots":null,"active_slots":null,"open_slots":null,
        "max_active_streams":policy.max_active_streams,"max_ram_pct":policy.max_ram_pct,
        "max_cpu_pct":policy.effective_max_cpu_pct(),"ram_pct":null,"cpu_pct":null,
        "burn_mode_floor":policy.burn_mode_floor,"burn_active":null,"parallel_providers":null,"serial_providers":null,
        "planned_refills":null,"source":if policy.enabled {"daemon_live"}else{"disabled"}})
}
