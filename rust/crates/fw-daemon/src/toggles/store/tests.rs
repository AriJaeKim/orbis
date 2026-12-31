use super::*;
use crate::storage::tests::temp_root;
use serde_json::Value;

const STREAM_LIMIT: u64 = 5;
const CORE_URL: &str = "http://127.0.0.1:7842";
const PRIORITY: u16 = 40;

fn apply(store: &ToggleStore, value: Value) -> Result<ToggleState, ToggleError> {
    let patch = serde_json::from_value(value)
        .map_err(|_| ToggleError::InvalidInput("invalid_request"))?;
    store.apply_patch(&patch, Utc::now().timestamp_millis())
}

#[test]
fn pacing_stream_limit_preserves_legacy_values_until_explicit_edit() {
    let store = ToggleStore::new(temp_root("legacy-pacing-limit"));
    let patch = |n| json!({"provider_pacing":{"codex":{"max_streams":n}}});
    let max = MAX_PARALLEL_STREAMS;
    let mut saved = serde_json::to_value(apply(&store, patch(max)).unwrap()).unwrap();
    saved["provider_pacing"]["codex"]["max_streams"] = json!(max + 1);
    std::fs::write(store.path(), saved.to_string()).unwrap();
    assert_eq!(store.load().unwrap().provider_pacing["codex"].max_streams, Some(max + 1));
    assert!(apply(&store, patch(max + 1)).is_err());
    let state = apply(&store, json!({"provider_pacing":{"codex":{"hard_cap_pct":85}}})).unwrap();
    assert_eq!(state.provider_pacing["codex"].max_streams, Some(max + 1));
    assert_eq!(apply(&store, patch(max)).unwrap().provider_pacing["codex"].max_streams, Some(max));
}

#[test]
fn provider_stream_limit_bounds_writes_but_preserves_legacy_values() {
    let store = ToggleStore::new(temp_root("legacy-stream-limit"));
    let patch = |n| json!({"provider_granularity":{"codex":{"stream_limit":n}}});
    let mut saved = serde_json::to_value(apply(&store, patch(64)).unwrap()).unwrap();
    saved["provider_granularity"]["codex"]["stream_limit"] = json!(65);
    std::fs::write(store.path(), saved.to_string()).unwrap();
    assert!(apply(&store, patch(65)).is_err());
    let state = apply(&store, json!({"auto_clear":true})).unwrap();
    assert_eq!(state.provider_granularity["codex"].stream_limit.flatten().unwrap().get(), 65);
    apply(&store, patch(64)).unwrap();
}

#[test]
fn managed_toggle_locks_apply_on_read_and_after_alias_merge() {
    let root = temp_root("managed-toggle");
    let mut store = ToggleStore::new(&root);
    store.policy_path = root.join("policy.json");
    apply(&store, json!({"burn_mode":{"claude":true}})).unwrap();
    std::fs::write(
        &store.policy_path,
        r#"{"schema_version":1,"organization":"Org",
        "settings":{"toggles.providers.claude.burn_mode":{"locked":true,"value":false},
        "toggles.providers.codex.burn_mode":{"locked":true,"value":true}}}"#,
    )
    .unwrap();
    assert!(!store.load().unwrap().is_model_burn_enabled("claude", ""));
    assert!(store.load().unwrap().is_model_burn_enabled("codex", ""));
    let before = std::fs::read(store.path()).unwrap();
    assert_eq!(
        apply(&store, json!({"burn_mode":{"claude":true}})),
        Err(ToggleError::ManagedSettingLocked)
    );
    assert_eq!(std::fs::read(store.path()).unwrap(), before);
    assert!(apply(&store, json!({"auto_clear":true})).is_ok());
}

#[test]
fn managed_sharing_aliases_control_both_fields_and_block_peer_bypass() {
    for (key, alias) in [
        ("share_tailscale_local_llms", json!({"fleet_sharing":{"local_llms":true}})),
        ("fleet_sharing.local_llms", json!({"share_tailscale_local_llms":true})),
    ] {
        let root = temp_root("managed-sharing");
        let mut store = ToggleStore::new(&root);
        store.policy_path = root.join("policy.json");
        let peer = json!({"fleet_sharing":{"peers":{"peer":{"local_llms":true}}}});
        apply(&store, peer.clone()).unwrap();
        let policy = json!({"schema_version":1,"organization":"Org","settings":{
            (format!("toggles.{key}")):{"locked":true,"value":false}
        }});
        std::fs::write(&store.policy_path, policy.to_string()).unwrap();
        let state = store.load().unwrap();
        assert!(!state.share_tailscale_local_llms && !state.fleet_sharing.local_llms);
        assert!(!state.fleet_sharing.effective_local_llms_for_peer("peer"));
        assert_eq!(apply(&store, alias), Err(ToggleError::ManagedSettingLocked));
        assert_eq!(apply(&store, peer), Err(ToggleError::ManagedSettingLocked));
        assert!(apply(&store, json!({"auto_clear":true})).is_ok());
    }
}

#[test]
fn managed_nested_settings_seed_valid_defaults_without_a_toggle_file() {
    let root = temp_root("managed-fresh");
    let mut store = ToggleStore::new(&root);
    store.policy_path = root.join("policy.json");
    std::fs::write(
        &store.policy_path,
        r#"{"schema_version":1,"organization":"Org","settings":{
        "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":70},
        "toggles.maximize_usage.modules.kickoff":{"locked":true,"value":true}}}"#,
    ).unwrap();
    let state = store.load().unwrap();
    let refill = state.engine_settings.unwrap().slot_refill;
    assert_eq!(refill.max_ram_pct, Some(70));
    assert!(!refill.enabled);
    assert!(state.maximize_usage.unwrap().modules.kickoff);
    assert!(!store.path().exists());
    apply(&store, json!({"auto_clear":true})).unwrap();
    assert_eq!(store.load().unwrap().engine_settings.unwrap().slot_refill, refill);
}

#[test]
fn air_gap_mode_honors_managed_policy() {
    let root = temp_root("managed-air-gap");
    let mut store = ToggleStore::new(&root);
    store.policy_path = root.join("policy.json");
    std::fs::write(
        &store.policy_path,
        r#"{"schema_version":1,"organization":"Org",
            "settings":{"toggles.air_gap_mode":{"locked":true,"value":true}}}"#,
    )
    .unwrap();
    assert!(store.load().unwrap().air_gap_mode);
    assert_eq!(
        apply(&store, json!({"air_gap_mode":false})),
        Err(ToggleError::ManagedSettingLocked)
    );
    assert!(!store.path().exists());
}

#[test]
fn managed_slot_refill_limits_survive_engine_replacement() {
    let root = temp_root("managed-refill");
    let mut store = ToggleStore::new(&root);
    store.policy_path = root.join("policy.json");
    let mut patch = json!({"engine_settings":{
        "tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "slot_refill":{"enabled":true,"min_active_streams":2},"limits":{}
    }});
    apply(&store, patch.clone()).unwrap();
    std::fs::write(
        &store.policy_path,
        r#"{"schema_version":1,"organization":"Org","settings":{
        "toggles.engine_settings.slot_refill.max_active_streams":{"locked":true,"value":3},
        "toggles.engine_settings.slot_refill.max_ram_pct":{"locked":true,"value":70}}}"#,
    )
    .unwrap();
    let engine = store.load().unwrap().engine_settings.unwrap();
    assert_eq!(engine.slot_refill.max_ram_pct, Some(70));
    assert_eq!(engine.slot_refill.max_active_streams.unwrap().get(), 3);
    assert_eq!(
        apply(&store, patch.clone()),
        Err(ToggleError::ManagedSettingLocked)
    );
    patch["engine_settings"] = json!(engine);
    patch["engine_settings"]["slot_refill"]["max_ram_pct"] = json!(71);
    assert_eq!(apply(&store, patch), Err(ToggleError::ManagedSettingLocked));
}

fn pro_rule() -> Value {
    json!({
        "id": "heavy-verify", "name": "Heavy verification", "enabled": true,
        "task_match": "verify|regression|gate|smoke", "primary": "claude-opus-5-5",
        "fallbacks": ["gpt-6-sol"], "offload": null, "priority": PRIORITY,
    })
}

#[test]
fn preferences_survive_restart_and_sparse_updates() {
    let root = temp_root("toggle-preferences");
    let store = ToggleStore::new(&root);
    let mut prefs = json!({
        "experience_level": "engineer",
        "provider_granularity": {
            "claude": {
                "endpoint": "https://api.example.com/v1", "model": "claude-opus-5-5",
                "effort": "xhigh", "auth_mode": "api_key_env",
                "env_var_name": "ANTHROPIC_API_KEY", "stream_limit": STREAM_LIMIT
            },
            "ollama": {"endpoint": "http://localhost:11434", "auth_mode": "none"}
        },
        "quick_connect": {"gemini": false, "claude": true},
        "custom_core": {"mode": "custom", "endpoint": CORE_URL}
    });
    apply(&store, prefs.clone()).unwrap();
    let reload = || serde_json::to_value(ToggleStore::new(&root).load().unwrap()).unwrap();
    let saved = reload();
    for (key, value) in prefs.as_object().unwrap() {
        assert_eq!(&saved[key], value, "{key}");
    }
    apply(&store, json!({
        "quick_connect": {"gemini": true},
        "provider_granularity": {"claude": {"effort": "low", "stream_limit": null}, "ollama": null}
    })).unwrap();
    prefs["quick_connect"]["gemini"] = json!(true);
    let providers = &mut prefs["provider_granularity"];
    providers.as_object_mut().unwrap().remove("ollama");
    providers["claude"]["effort"] = json!("low");
    providers["claude"]["stream_limit"] = Value::Null;
    let updated = reload();
    for (key, value) in prefs.as_object().unwrap() {
        assert_eq!(&updated[key], value, "{key}");
    }
}

#[test]
fn pro_save_keeps_live_rules_and_rejects_lossy_updates() {
    let root = temp_root("toggle-pro-rules");
    let store = ToggleStore::new(&root);
    let mut native = default_rules();
    native.first_mut().unwrap().enabled = false;
    apply(&store, json!({"auto_routing_rules": native})).unwrap();
    let row = pro_rule();
    apply(&store, json!({"auto_routing_rules": [row]})).unwrap();
    let reload = || ToggleStore::new(&root).load().unwrap().auto_routing_rules;
    let rules = reload();
    assert_eq!(&rules[..native.len()], native.as_slice());
    assert_eq!(serde_json::to_value(rules.last().unwrap()).unwrap(), row);
    let mut bad = row.clone();
    bad["name"] = json!("   ");
    let mut collision = row.clone();
    collision["id"] = json!("standard");
    for invalid in [json!([bad]), json!([row, row]), json!([collision])] {
        assert!(apply(&store, json!({"auto_routing_rules": invalid})).is_err());
        assert_eq!(reload(), rules);
    }
    apply(&store, json!({"auto_routing_rules": native})).unwrap();
    assert_eq!(reload(), native);
}

#[test]
fn invalid_preferences_leave_store_unchanged() {
    let store = ToggleStore::new(temp_root("toggle-preference-rejection"));
    apply(&store, json!({"experience_level": "vibe"})).unwrap();
    let before = std::fs::read(store.path()).unwrap();
    let reject = |mut value: Value| {
        value["auto_clear"] = json!(true);
        assert!(
            matches!(
                apply(&store, value.clone()),
                Err(ToggleError::InvalidInput(_) | ToggleError::TooManyProviders)
            ),
            "{value}"
        );
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
    };
    reject(json!({"experience_level": "admin"}));
    reject(json!({"experience_level": null}));
    reject(json!({"quick_connect": {"gemini": "yes"}}));
    reject(json!({"quick_connect": {"../x": true}}));
    reject(json!({"provider_granularity": {"bad key": {}}}));
    let too_many: BTreeMap<_, _> = (0..=MAX_TOGGLE_PROVIDERS)
        .map(|i| (format!("provider{i}"), true))
        .collect();
    reject(json!({"quick_connect": too_many}));
    for invalid in [
        json!({"auth_mode": "password"}),
        json!({"effort": "unbounded"}),
        json!({"env_var_name": "sk-fake-key"}),
        json!({"env_var_name": "TOKEN=value"}),
        json!({"api_key": "raw"}),
        json!({"stream_limit": u64::MIN}),
        json!({"model": "invalid\nmodel"}),
        json!({"endpoint": "https://user:pass@example.org"}),
        json!({"endpoint": "http://example.org"}),
        json!({"endpoint": "https://example.org?key=bad"}),
    ] {
        reject(json!({"provider_granularity": {"claude": invalid}}));
    }
    for endpoint in [
        "",
        "https://example.org",
        "http://localhost.evil.org",
        "http://localhost@evil.org",
        "http://127.0.0.1:0",
        "http://[::1]/../admin",
        "file:///usr/bin/fw",
        "unix:///tmp/../svc",
        r"\\server\share\fw",
        "relative/path",
        "C:/../fw",
    ] {
        reject(json!({"custom_core": {"mode": "custom", "endpoint": endpoint}}));
    }
    reject(json!({"custom_core": {"mode":"custom", "endpoint": CORE_URL, "verified": true}}));
}

#[test]
fn custom_core_accepts_local_connection_preferences() {
    let store = ToggleStore::new(temp_root("toggle-local-core"));
    for endpoint in [
        "wss://[::1]:7842",
        "https://localhost",
        "unix:///tmp/fw.sock",
        "/usr/local/bin/fw-core",
        r"C:\fw\core.exe",
    ] {
        let core = json!({"mode": "custom", "endpoint": endpoint});
        apply(&store, json!({"custom_core": core})).unwrap();
        assert_eq!(
            serde_json::to_value(store.load().unwrap().custom_core).unwrap(),
            core
        );
    }
    apply(&store, json!({"custom_core": {"mode": "bundled"}})).unwrap();
    assert_eq!(store.load().unwrap().custom_core.unwrap().endpoint, "");
}
