use fw_contract::{payload::*, settings::TogglePatch, work::*};
use serde_json::{Value, json};

#[test]
fn credentials_stay_strict_and_session_persistence_is_opt_in() {
    let mut body = json!({"username": "test", "password": "example"});
    let login: LoginRequest = serde_json::from_value(body.clone()).unwrap();
    assert!(!login.stay_logged_in);
    body["unknown"] = json!(true);
    assert!(serde_json::from_value::<LoginRequest>(body).is_err());
}

#[test]
fn loop_edits_preserve_explicit_resets_and_reject_mixed_commands() {
    let clear = json!({"id": "test", "provider": null, "enabled": false});
    let edit: LoopRequest = serde_json::from_value(clear.clone()).unwrap();
    assert_eq!(serde_json::to_value(edit).unwrap(), clear);
    for key in ["run_now", "reset"] {
        let command = json!({"id":"test", key:true});
        let parsed: LoopRequest = serde_json::from_value(command.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), command);
        assert!(serde_json::from_value::<LoopRequest>(json!({"id":"test", key:false})).is_err());
    }
    assert!(serde_json::from_value::<LoopRequest>(json!({"id":"test"})).is_err());
    assert!(serde_json::from_value::<LoopEdit>(json!({"id":"test"})).is_err());
    for change in [json!({"enabled":false}), json!({"provider":null})] {
        let mut body = change;
        body["id"] = json!("test");
        assert!(serde_json::from_value::<LoopRequest>(body).is_ok());
    }
    let mixed = json!({"id": "test", "enabled": true, "reset": true});
    assert!(serde_json::from_value::<LoopRequest>(mixed).is_err());
}

#[test]
fn sparse_toggle_patch_does_not_overwrite_other_settings() {
    let body = json!({"auto_clear": false, "providers": {"codex": null}});
    let patch: TogglePatch = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(serde_json::to_value(patch).unwrap(), body);
}

#[test]
fn maximize_usage_preserves_absent_null_and_observed_preconditions() {
    let current = json!({"enabled":true,"modules":{},"cache_quote":{"model":"tiny"}});
    for expected in [None, Some(Value::Null), Some(current.clone())] {
        let mut body = json!({"maximize_usage": current});
        if let Some(value) = expected {
            body["expected_maximize_usage"] = value;
        }
        let patch: TogglePatch = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(patch).unwrap(), body);
    }
}

#[test]
fn backlog_accepts_creation_aliases_and_disjoint_transitions() {
    let create = json!({"project_id": "org/project", "prompt": "title"});
    let request: BacklogRequest = serde_json::from_value(create).unwrap();
    let canonical: Value = serde_json::to_value(request).unwrap();
    assert_eq!(canonical["title"], "title");
    assert_eq!(canonical["repo"], "org/project");
    let transition = json!({"id": "BL-0015", "action": "approve"});
    assert!(matches!(
        serde_json::from_value(transition),
        Ok(BacklogRequest::Transition { .. })
    ));
}

#[test]
fn daily_cap_distinguishes_omission_reset_and_fractional_limits() {
    for settings in [
        json!({}),
        json!({"daily_cu_cap":null}),
        json!({"daily_cu_cap":12.5}),
    ] {
        let body = json!({"providers":{"codex":settings}});
        let patch: TogglePatch = serde_json::from_value(body.clone()).unwrap();
        assert_eq!(serde_json::to_value(patch).unwrap(), body);
    }
}

#[test]
fn optional_inputs_reject_null_except_for_resettable_fields() {
    fn check<T: serde::de::DeserializeOwned>(body: Value, fields: &[&str]) {
        serde_json::from_value::<T>(body.clone()).unwrap();
        for field in fields {
            let mut invalid = body.clone();
            invalid[field] = Value::Null;
            assert!(
                serde_json::from_value::<T>(invalid).is_err(),
                "accepted null {field}"
            );
        }
    }
    check::<TogglePatch>(
        json!({}),
        &[
            "pq_tls",
            "air_gap_mode",
            "experience_level",
            "custom_core",
            "provider_granularity",
            "quick_connect",
            "auto_routing_rules",
        ],
    );
    check::<CreateScheduleRequest>(
        json!({"name":"daily","prompt":"go",
        "cadence":{"kind":"interval","interval_secs":60}}),
        &[
            "execution_mode",
            "route",
            "actions_mode",
            "use_schedule_provider",
            "client_request_id",
        ],
    );
    check::<DelegateRequest>(
        json!({"parent_thread_id":"test","provider":"codex","prompt":"go"}),
        &[
            "permission_mode",
            "client_request_id",
            "required_capabilities",
        ],
    );
    check::<LoopRequest>(
        json!({"id":"test","provider":null,"cadence":null,"compute":null}),
        &["enabled", "name", "prompt", "category", "actions_mode"],
    );
}

#[test]
fn request_enums_exclude_terminal_schedule_status_and_unknown_permissions() {
    let mut schedule = json!({"name":"daily","prompt":"go","status":"paused",
        "cadence":{"kind":"interval","interval_secs":60}});
    assert!(serde_json::from_value::<CreateScheduleRequest>(schedule.clone()).is_ok());
    schedule["status"] = json!("completed");
    assert!(serde_json::from_value::<CreateScheduleRequest>(schedule).is_err());
    assert!(serde_json::from_value::<ScheduleStatus>(json!("completed")).is_ok());
    let mut delegate = json!({"parent_thread_id":"test","provider":"codex","prompt":"go","permission_mode":"read_only"});
    assert!(serde_json::from_value::<DelegateRequest>(delegate.clone()).is_ok());
    delegate["permission_mode"] = json!("invalid");
    assert!(serde_json::from_value::<DelegateRequest>(delegate).is_err());
}

#[test]
fn engine_settings_require_daemon_fields() {
    let body = json!({"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "slot_refill":{"enabled":false,"min_active_streams":1},"limits":{}});
    let parse = |value| serde_json::from_value::<TogglePatch>(json!({"engine_settings":value}));
    assert!(parse(body.clone()).is_ok());
    for key in body.as_object().unwrap().keys() {
        let mut missing = body.clone();
        missing.as_object_mut().unwrap().remove(key);
        assert!(parse(missing).is_err(), "missing {key}");
    }
}

#[test]
fn guardrail_patch_rejects_unknown_and_null_fields() {
    use serde_json::from_value;
    for value in [
        json!(null),
        json!({"unknown": true}),
        json!({"claude_ml_context_isolation": null}),
    ] {
        assert!(from_value::<TogglePatch>(json!({"safety_guardrails": value})).is_err());
    }
    let body = json!({"safety_guardrails": {"claude_ml_context_isolation": false}});
    let patch = from_value::<TogglePatch>(body.clone()).unwrap();
    assert_eq!(serde_json::to_value(patch).unwrap(), body);
}
