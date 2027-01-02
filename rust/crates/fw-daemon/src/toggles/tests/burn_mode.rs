use super::*;

#[test]
fn burn_mode_models_override_and_provider_fallback() {
    let root = temp_root("toggles-burn-mode-models");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // 1. Legacy toggles.json without burn_mode_models loads with an empty map.
    let legacy = json!({
        "schema_version": 1,
        "auto_clear": false,
        "auto_restore": false,
        "ad_hoc_mode": false,
        "gate_queue_enabled": false,
        "providers": {
            "antigravity": {
                "burn_mode": false,
                "always_active": false,
                "step_down_enabled": false,
                "daily_cu_cap": null
            }
        },
        "updated_at_ms": 100
    });
    fs::write(store.path(), serde_json::to_vec_pretty(&legacy).unwrap()).unwrap();
    let loaded = store.load().unwrap();
    assert!(loaded.burn_mode_models.is_empty());
    assert!(!loaded.is_model_burn_enabled("antigravity", "gemini-4-neon"));
    assert!(!loaded.is_model_burn_enabled("antigravity", "claude-opus-5-5"));

    // 2. PATCH /v1/toggles sets per-model overrides on shared provider Antigravity.
    let payload = br#"{"burn_mode_models":{"gemini-4-neon":true,"gemini-4-hydrogen":true,"claude-opus-5-5":false}}"#;
    let h = format!("{hdr}Content-Length: {}\r\n", payload.len());
    let resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &h, payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(resp.status, 200);
    let body = parsed_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["toggles"]["burn_mode_models"]["gemini-4-neon"], true);
    assert_eq!(
        body["toggles"]["burn_mode_models"]["gemini-4-hydrogen"],
        true
    );
    assert_eq!(
        body["toggles"]["burn_mode_models"]["claude-opus-5-5"],
        false
    );

    let state = ToggleStore::new(&root).load().unwrap();
    assert!(state.is_model_burn_enabled("antigravity", "gemini-4-neon"));
    assert!(state.is_model_burn_enabled("antigravity", "gemini-4-hydrogen"));
    assert!(!state.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
    // Unset model falls back to provider-level burn_mode (false).
    assert!(!state.is_model_burn_enabled("antigravity", "unconfigured-model"));

    // 3. Enabling provider-level burn_mode makes unset models burn, while explicit
    //    per-model false still overrides provider-level true.
    let enable_provider =
        br#"{"providers":{"antigravity":{"burn_mode":true},"claude":{"burn_mode":true}}}"#;
    let ep_h = format!("{hdr}Content-Length: {}\r\n", enable_provider.len());
    let ep_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &ep_h, enable_provider),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(ep_resp.status, 200);
    let state2 = store.load().unwrap();
    assert!(state2.is_model_burn_enabled("antigravity", "gemini-4-neon"));
    assert!(state2.is_model_burn_enabled("antigravity", "gemini-4-hydrogen"));
    assert!(!state2.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
    assert!(state2.is_model_burn_enabled("antigravity", "unconfigured-model"));
    assert!(state2.is_model_burn_enabled("antigravity", ""));
    // Provider alias ("anthropic" -> "claude") also falls back cleanly.
    assert!(state2.is_model_burn_enabled("anthropic", "unset-claude-model"));
    assert!(!state2.is_model_burn_enabled("unknown-provider", "unset-model"));

    // 4. Clearing a per-model override with null restores fallback to provider-level burn_mode.
    let clear_override = br#"{"burn_mode_models":{"claude-opus-5-5":null}}"#;
    let co_h = format!("{hdr}Content-Length: {}\r\n", clear_override.len());
    let co_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &co_h, clear_override),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(co_resp.status, 200);
    let state3 = store.load().unwrap();
    assert!(!state3.burn_mode_models.contains_key("claude-opus-5-5"));
    assert!(state3.is_model_burn_enabled("antigravity", "claude-opus-5-5"));
    assert!(state3.is_model_burn_enabled("antigravity", "gemini-4-neon"));

    let _ = fs::remove_dir_all(root);
}

#[test]
fn burn_mode_models_rejects_invalid_model_ids_and_cap_exceeded() {
    let root = temp_root("toggles-burn-mode-models-bounds");
    let store = ToggleStore::new(&root);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let now = at_now();
    let hdr = auth_hdr();

    // 1. Invalid model IDs fail closed with 400 invalid_model_id without creating toggles.json.
    let long_model = "m".repeat(MAX_MODEL_ID_LEN + 1);
    for bad_model in [
        "",
        "bad model",
        "org/model",
        "org\\model",
        "../escape",
        "a..b",
        ".leading",
        "trailing.",
        ":leading",
        "trailing:",
        "ctrl\nchar",
        "gpt-6-\u{00fc}",
        "model;rm",
        long_model.as_str(),
    ] {
        let payload = serde_json::to_vec(&json!({
            "burn_mode_models": {
                bad_model: true
            }
        }))
        .unwrap();
        let req_hdr = format!("{hdr}Content-Length: {}\r\n", payload.len());
        let resp = route_with_toggles(
            &req_bytes("PATCH", TOGGLES_PATH, &req_hdr, &payload),
            &snap,
            Some(&store),
            Some(&tok),
            now,
        );
        assert_eq!(resp.status, 400, "expected 400 for bad model {bad_model:?}");
        assert_eq!(
            parsed_body(&resp)["error"]["code"],
            "invalid_model_id",
            "{bad_model:?}"
        );
    }
    assert!(!store.path().exists());

    // 2. Single patch exceeding MAX_BURN_MODE_MODELS fails closed with 400.
    let mut too_many = serde_json::Map::new();
    for idx in 0..=MAX_BURN_MODE_MODELS {
        too_many.insert(format!("model-{idx:03}"), json!(true));
    }
    let too_many_payload = serde_json::to_vec(&json!({
        "burn_mode_models": too_many
    }))
    .unwrap();
    let too_many_hdr = format!("{hdr}Content-Length: {}\r\n", too_many_payload.len());
    let too_many_resp = route_with_toggles(
        &req_bytes("PATCH", TOGGLES_PATH, &too_many_hdr, &too_many_payload),
        &snap,
        Some(&store),
        Some(&tok),
        now,
    );
    assert_eq!(too_many_resp.status, 400);
    assert_eq!(
        parsed_body(&too_many_resp)["error"]["code"],
        "too_many_burn_mode_models"
    );
    assert!(!store.path().exists());

    // 3. Filling up to MAX_BURN_MODE_MODELS succeeds; adding one more fails closed
    //    without mutating persisted state, while updating an existing key succeeds.
    let mut full = BTreeMap::new();
    for idx in 0..MAX_BURN_MODE_MODELS {
        full.insert(format!("model-{idx:03}"), Some(true));
    }
    store
        .apply_patch(
            &TogglePatch {
                burn_mode_models: Some(full),
                ..Default::default()
            },
            100,
        )
        .unwrap();

    let mut extra = BTreeMap::new();
    extra.insert("model-overflow".to_owned(), Some(true));
    assert_eq!(
        store
            .apply_patch(
                &TogglePatch {
                    burn_mode_models: Some(extra),
                    ..Default::default()
                },
                110
            )
            .unwrap_err(),
        ToggleError::InvalidInput("too_many_burn_mode_models")
    );
    let at_cap = store.load().unwrap();
    assert_eq!(at_cap.burn_mode_models.len(), MAX_BURN_MODE_MODELS);
    assert!(!at_cap.burn_mode_models.contains_key("model-overflow"));

    let mut update_existing = BTreeMap::new();
    update_existing.insert("model-000".to_owned(), Some(false));
    let updated = store
        .apply_patch(
            &TogglePatch {
                burn_mode_models: Some(update_existing),
                ..Default::default()
            },
            120,
        )
        .unwrap();
    assert!(!updated.burn_mode_models["model-000"]);

    // 4. Corrupt on-disk toggles.json with invalid model ID fails closed with StoreUnavailable (503).
    let corrupt = concat!(
        r#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"#,
        r#""ad_hoc_mode":false,"gate_queue_enabled":false,"#,
        r#""providers":{},"burn_mode_models":{"bad/model":true},"updated_at_ms":0}"#,
    )
    .as_bytes();
    fs::write(store.path(), corrupt).unwrap();
    assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
    assert_eq!(fs::read(store.path()).unwrap(), corrupt);

    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_model_burn_choice_covers_its_successor_until_overridden() {
    let burn = |models: serde_json::Value| {
        let store = ToggleStore::new(crate::storage::tests::temp_root("burn-successor"));
        let patch = serde_json::from_value(serde_json::json!({
            "burn_mode": {"claude": true}, "burn_mode_models": models
        }))
        .unwrap();
        store.apply_patch(&patch, 1).unwrap();
        store
            .load()
            .unwrap()
            .is_model_burn_enabled("claude", "claude-sonnet-5-6")
    };
    assert!(burn(serde_json::json!({})));
    assert!(!burn(serde_json::json!({"claude-sonnet-5-5": false})));
    assert!(!burn(serde_json::json!({"CLAUDE-SONNET-5-5": false})));
    // Two legacy models map to Sonnet 5.6. "Off" wins.
    assert!(!burn(serde_json::json!({"claude-fable-5-2": true, "claude-sonnet-5-5": false})));
    assert!(burn(serde_json::json!({"claude-sonnet-5-5": false, "claude-sonnet-5-6": true})));
}
