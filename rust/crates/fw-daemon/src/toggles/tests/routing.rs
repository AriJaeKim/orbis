use super::*;

#[test]
fn auto_routing_rules_patch_round_trips_and_rejects_invalid_updates() {
    let root = temp_root("toggles-auto-routing");
    let store = ToggleStore::new(&root);
    let (status, mut providers) = snap_values();
    providers["codex"] = json!({"models":["gpt-6-luna", "next-standard", "gpt-6.2-sol", "shared-id"]});
    providers["claude"] = json!({"models":["Shared-ID", "claude-sonnet-5-5", "Vendor/Model@v2"]});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();
    let route = |method, path, value: Option<serde_json::Value>| {
        let payload = value
            .map(|value| serde_json::to_vec(&value).unwrap())
            .unwrap_or_default();
        let headers = if payload.is_empty() {
            hdr.clone()
        } else {
            format!("{hdr}Content-Length: {}\r\n", payload.len())
        };
        route_with_toggles(
            &req_bytes(method, path, &headers, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        )
    };

    let legacy = json!({
        "schema_version": 1, "auto_clear": true, "auto_restore": false,
        "ad_hoc_mode": false, "gate_queue_enabled": false,
        "providers": {}, "updated_at_ms": 1234,
    });
    fs::write(store.path(), serde_json::to_vec(&legacy).unwrap()).unwrap();
    let initial = parsed_body(&route("GET", TOGGLES_PATH, None));
    let choices = initial["auto_routing_models"]["standard"].as_array().unwrap();
    assert!(choices.iter().all(|id| !id.as_str().unwrap().eq_ignore_ascii_case("shared-id")));
    assert!(choices.contains(&json!("Vendor/Model@v2")));
    let key = "prefer_local_colab_mesh_delegates";
    assert_eq!(initial["toggles"][key], false);
    for (method, enabled) in [("POST", true), ("PATCH", false)] {
        let saved = route(method, TOGGLES_PATH, Some(json!({(key): enabled})));
        assert_eq!(saved.status, 200);
        assert_eq!(parsed_body(&saved)["toggles"][key], enabled);
        assert_eq!(
            ToggleStore::new(&root)
                .load()
                .unwrap()
                .prefer_local_colab_mesh_delegates,
            enabled
        );
    }
    let mut rules = initial["toggles"]["auto_routing_rules"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rules.len(), 3);
    assert!(
        initial["auto_routing_models"]["light"]
            .as_array()
            .unwrap()
            .contains(&json!("gpt-6-luna"))
    );
    rules[1]["effort"] = json!("low");
    rules.push(json!({
        "id": "ui-polish", "label": "UI polish", "tier": "light",
        "model": "gpt-6-luna", "effort": "low", "match_keywords": ["palette"], "enabled": true,
    }));
    let saved = route(
        "PATCH",
        "/v1/toggles",
        Some(json!({"auto_routing_rules": rules})),
    );
    assert_eq!(saved.status, 200);
    assert_eq!(parsed_body(&saved)["toggles"]["auto_clear"], true);
    let reloaded = ToggleStore::new(&root).load().unwrap();
    assert_eq!(
        serde_json::to_value(reloaded.auto_routing_rules).unwrap(),
        json!(rules)
    );

    let mut wrong_model = rules.clone();
    wrong_model[3]["model"] = json!("claude-opus-5-5");
    let mut missing_model = rules.clone();
    missing_model[1]["model"] = json!("absent-standard");
    let mut ambiguous = rules.clone();
    ambiguous[1]["model"] = json!("shared-id");
    let mut wrong_effort = rules.clone();
    wrong_effort[3]["effort"] = json!("high");
    let mut duplicate_id = rules.clone();
    duplicate_id.push(rules[3].clone());
    for bad in [
        json!(wrong_model),
        json!(missing_model),
        json!(ambiguous),
        json!(wrong_effort),
        json!(duplicate_id),
        json!([]),
        json!(null),
    ] {
        let invalid = route(
            "PATCH",
            TOGGLES_PATH,
            Some(json!({"auto_routing_rules": bad})),
        );
        assert_eq!(invalid.status, 400);
        let body = parsed_body(&route("GET", TOGGLES_PATH, None));
        assert_eq!(body["toggles"]["auto_routing_rules"], json!(rules));
    }
    rules.pop();
    assert_eq!(initial["auto_routing_models"]["standard"].as_array().unwrap()
        .iter().filter(|id| *id == "next-standard").count(), 1);
    assert!(initial["pace_models"].as_array().unwrap().iter().any(|row|
        row["model"] == "next-standard" && row["tier"] == "standard" && row["provider"] == "codex"));
    rules[1]["model"] = json!("next-standard");
    assert_eq!(
        route(
            "PATCH",
            TOGGLES_PATH,
            Some(json!({"auto_routing_rules": rules}))
        )
        .status,
        200
    );
    let saved = store.load().unwrap().auto_routing_rules;
    assert_eq!(saved.len(), 3);
    assert_eq!(saved[1].model, "next-standard");
    rules[1]["model"] = json!("vendor/model@V2");
    assert_eq!(route("PATCH", TOGGLES_PATH, Some(json!({"auto_routing_rules": rules}))).status, 200);
    let saved = store.load().unwrap().auto_routing_rules;
    assert_eq!(saved[1].pin(&providers), Some((crate::dispatch_eval::ProviderKind::Claude, "Vendor/Model@v2")));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn default_schedule_provider_and_model_legacy_load_set_clear_and_routes() {
    let root = temp_root("toggles-schedule-defaults");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // 1. Legacy toggles.json without default_schedule_* fields deserializes cleanly.
    let legacy = json!({
        "schema_version": 1,
        "auto_clear": false,
        "auto_restore": false,
        "ad_hoc_mode": false,
        "gate_queue_enabled": false,
        "providers": {},
        "updated_at_ms": 1234
    });
    fs::write(store.path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.default_schedule_provider, None);
    assert_eq!(loaded.default_schedule_model, None);

    for path in [TOGGLES_PATH, "/v1/toggles"] {
        let get_resp = route_with_toggles(
            &req_bytes("GET", path, &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(get_resp.status, 200);
        let body = parsed_body(&get_resp);
        assert!(body["toggles"].get("default_schedule_provider").is_none());
        assert!(body["toggles"].get("default_schedule_model").is_none());
    }

    // 2. PATCH /v1/toggles sets default_schedule_provider and default_schedule_model.
    let set_payload =
        br#"{"default_schedule_provider":"claude","default_schedule_model":"claude-opus-5-5"}"#;
    let set_hdr = format!("{hdr}Content-Length: {}\r\n", set_payload.len());
    let set_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &set_hdr, set_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(set_resp.status, 200);
    let set_body = parsed_body(&set_resp);
    assert_eq!(set_body["toggles"]["default_schedule_provider"], "claude");
    assert_eq!(
        set_body["toggles"]["default_schedule_model"],
        "claude-opus-5-5"
    );

    // Exposed via GET /v1/toggles, and persisted on disk.
    for path in [TOGGLES_PATH, "/v1/toggles"] {
        let get_resp = route_with_toggles(
            &req_bytes("GET", path, &hdr, b""),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(get_resp.status, 200);
        let body = parsed_body(&get_resp);
        assert_eq!(body["toggles"]["default_schedule_provider"], "claude");
        assert_eq!(body["toggles"]["default_schedule_model"], "claude-opus-5-5");
    }
    let reloaded = ToggleStore::new(&root).load().unwrap();
    assert_eq!(
        reloaded.default_schedule_provider.as_deref(),
        Some("claude")
    );
    assert_eq!(
        reloaded.default_schedule_model.as_deref(),
        Some("claude-opus-5-5")
    );

    // 3. Unrelated PATCH preserves default_schedule_* fields.
    let keep_payload = br#"{"auto_clear":true}"#;
    let keep_hdr = format!("{hdr}Content-Length: {}\r\n", keep_payload.len());
    let keep_resp = route_with_toggles(
        &req_bytes("PATCH", "/v1/toggles", &keep_hdr, keep_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(keep_resp.status, 200);
    let kept = store.load().unwrap();
    assert!(kept.auto_clear);
    assert_eq!(kept.default_schedule_provider.as_deref(), Some("claude"));
    assert_eq!(
        kept.default_schedule_model.as_deref(),
        Some("claude-opus-5-5")
    );

    // 4. Empty string clears default_schedule_provider and default_schedule_model to None.
    let clear_payload = br#"{"default_schedule_provider":"","default_schedule_model":""}"#;
    let clear_hdr = format!("{hdr}Content-Length: {}\r\n", clear_payload.len());
    let clear_resp = route_with_toggles(
        &req_bytes("PATCH", "/v1/toggles", &clear_hdr, clear_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(clear_resp.status, 200);
    let clear_body = parsed_body(&clear_resp);
    assert!(
        clear_body["toggles"]
            .get("default_schedule_provider")
            .is_none()
    );
    assert!(
        clear_body["toggles"]
            .get("default_schedule_model")
            .is_none()
    );
    let cleared = store.load().unwrap();
    assert_eq!(cleared.default_schedule_provider, None);
    assert_eq!(cleared.default_schedule_model, None);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn default_schedule_settings_reject_oversized_and_invalid_strings() {
    let root = temp_root("toggles-schedule-validation");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    let long_provider = "p".repeat(MAX_SCHEDULE_PROVIDER_LEN + 1);
    for bad_provider in [
        long_provider.as_str(),
        "claude\n",
        "claude\t",
        "claude\0",
        "claud\u{00e9}",
        "foo/bar",
        "foo\\bar",
        "a..b",
        "foo bar",
        "   ",
    ] {
        let payload =
            serde_json::to_vec(&json!({ "default_schedule_provider": bad_provider })).unwrap();
        let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", "/v1/toggles", &req_hdr, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(
            resp.status, 400,
            "expected 400 for bad default_schedule_provider {bad_provider:?}"
        );
    }

    let long_model = "m".repeat(MAX_SCHEDULE_MODEL_LEN + 1);
    for bad_model in [
        long_model.as_str(),
        "gpt\r\n",
        "gpt\t6",
        "gpt\0",
        "gpt-6-\u{00fc}",
        "org/model",
        "org\\model",
        "../model",
        "model name",
        "   ",
    ] {
        let payload = serde_json::to_vec(&json!({ "default_schedule_model": bad_model })).unwrap();
        let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", "/v1/toggles", &req_hdr, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(
            resp.status, 400,
            "expected 400 for bad default_schedule_model {bad_model:?}"
        );
    }

    // Exact max lengths and typical model IDs (with colons/dots/underscores) succeed.
    let max_provider = "p".repeat(MAX_SCHEDULE_PROVIDER_LEN);
    let max_model = "m".repeat(MAX_SCHEDULE_MODEL_LEN);
    let ok_patch = TogglePatch {
        default_schedule_provider: Some(max_provider.clone()),
        default_schedule_model: Some(max_model.clone()),
        ..Default::default()
    };
    let saved = store.apply_patch(&ok_patch, 100).unwrap();
    assert_eq!(saved.default_schedule_provider, Some(max_provider));
    assert_eq!(saved.default_schedule_model, Some(max_model));

    let typical_patch = TogglePatch {
        default_schedule_provider: Some("qwen4".into()),
        default_schedule_model: Some("qwen4-35b-abliterated-ud-iq4_xs:latest".into()),
        ..Default::default()
    };
    let saved2 = store.apply_patch(&typical_patch, 200).unwrap();
    assert_eq!(saved2.default_schedule_provider.as_deref(), Some("qwen4"));
    assert_eq!(
        saved2.default_schedule_model.as_deref(),
        Some("qwen4-35b-abliterated-ud-iq4_xs:latest")
    );

    let _ = fs::remove_dir_all(root);
}
