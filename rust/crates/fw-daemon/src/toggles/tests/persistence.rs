use super::*;

#[test]
fn defaults_returned_when_file_missing_without_creating_file() {
    let root = temp_root("fw-toggles-defaults");
    let store = ToggleStore::new(root.join("state"));
    let state = store.load().unwrap();
    assert_eq!(state, ToggleState::default());
    assert_eq!(state.schema_version, 1);
    assert!(state.auto_clear);
    assert!(state.auto_restore);
    assert!(!state.ad_hoc_mode);
    assert!(!state.gate_queue_enabled);
    assert!(state.providers.is_empty());
    assert_eq!(state.updated_at_ms, 0);
    assert!(!store.path().exists());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn saved_false_auto_clear_never_overrides_the_context_policy() {
    let root = temp_root("fw-toggles-context-policy");
    let store = ToggleStore::new(&root);
    let patch = serde_json::from_value(json!({"auto_clear": false, "auto_restore": false})).unwrap();
    store.apply_patch(&patch, 1).unwrap();
    let saved = store.load().unwrap();
    assert!(!saved.auto_clear && !saved.auto_restore, "a saved value is kept");
    let policy = crate::threads::ThreadStore::open(&root).unwrap().context_policy().unwrap();
    assert!(policy.auto_clear_enabled && policy.auto_restore_enabled);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn token_economics_requires_explicit_consent_and_can_be_revoked() {
    let root = temp_root("fw-economics-toggle");
    let store = ToggleStore::new(&root);
    assert!(!store.load().unwrap().token_cache_economics_enabled);
    for enabled in [true, false] {
        let patch = serde_json::from_value(json!({
            "token_cache_economics_enabled": enabled
        }))
        .unwrap();
        store.apply_patch(&patch, 1).unwrap();
        assert_eq!(store.load().unwrap().token_cache_economics_enabled, enabled);
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn warm_agy_sessions_are_opt_in_and_can_be_turned_off() {
    let root = temp_root("fw-warm-agy-toggle");
    let store = ToggleStore::new(&root);
    assert!(!agy_warm_sessions_enabled(&root));
    for enabled in [true, false] {
        let patch = serde_json::from_value(json!({"agy_warm_sessions_enabled": enabled})).unwrap();
        store.apply_patch(&patch, 1).unwrap();
        assert_eq!(agy_warm_sessions_enabled(&root), enabled);
    }
    let _ = fs::remove_dir_all(root);
}

#[test]
fn partial_patch_merges_and_persists_roundtrip() {
    let root = temp_root("fw-toggles-merge");
    let state_dir = root.join("state");
    let store = ToggleStore::new(&state_dir);

    let p1: TogglePatch = serde_json::from_value(json!({
        "auto_clear": true,
        "providers": {
            "claude": { "burn_mode": true, "daily_cu_cap": 12.5 }
        }
    }))
    .unwrap();
    let s1 = store.apply_patch(&p1, 1000).unwrap();
    assert!(s1.auto_clear);
    assert!(s1.auto_restore, "an omitted switch keeps its default");
    assert_eq!(s1.updated_at_ms, 1000);
    assert_eq!(
        s1.providers["claude"],
        ProviderToggleSettings {
            burn_mode: true,
            always_active: false,
            step_down_enabled: false,
            daily_cu_cap: Some(12.5),
        }
    );

    let p2: TogglePatch = serde_json::from_value(json!({
        "gate_queue_enabled": true,
        "providers": {
            "claude": { "always_active": true },
            "codex": { "step_down_enabled": true, "daily_cu_cap": 100.0 }
        }
    }))
    .unwrap();
    let s2 = store.apply_patch(&p2, 2000).unwrap();
    assert!(s2.auto_clear);
    assert!(s2.gate_queue_enabled);
    assert_eq!(s2.updated_at_ms, 2000);
    assert_eq!(
        s2.providers["claude"],
        ProviderToggleSettings {
            burn_mode: true,
            always_active: true,
            step_down_enabled: false,
            daily_cu_cap: Some(12.5),
        }
    );
    assert_eq!(
        s2.providers["codex"],
        ProviderToggleSettings {
            burn_mode: false,
            always_active: false,
            step_down_enabled: true,
            daily_cu_cap: Some(100.0),
        }
    );

    // Explicit null clears daily_cu_cap or removes a provider entry.
    let p3: TogglePatch = serde_json::from_value(json!({
        "providers": {
            "claude": { "daily_cu_cap": null },
            "codex": null
        }
    }))
    .unwrap();
    let s3 = store.apply_patch(&p3, 3000).unwrap();
    assert_eq!(s3.providers["claude"].daily_cu_cap, None);
    assert!(s3.providers["claude"].burn_mode);
    assert!(!s3.providers.contains_key("codex"));

    // Fresh ToggleStore reads persisted state from disk.
    let reloaded = ToggleStore::new(&state_dir).load().unwrap();
    assert_eq!(reloaded, s3);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn rejects_invalid_provider_keys_caps_and_provider_limit() {
    let root = temp_root("fw-toggles-validation");
    let store = ToggleStore::new(&root);

    for bad_key in [
        "",
        "Claude",
        "bad.key",
        "bad/key",
        "bad key",
        &"a".repeat(MAX_PROVIDER_KEY_LEN + 1),
    ] {
        let mut providers = BTreeMap::new();
        providers.insert(bad_key.to_owned(), Some(ProviderTogglePatch::default()));
        let patch = TogglePatch {
            providers: Some(providers),
            ..Default::default()
        };
        assert_eq!(
            store.apply_patch(&patch, 10).unwrap_err(),
            ToggleError::InvalidInput("invalid_provider_key"),
            "{bad_key:?}"
        );
    }

    for bad_cap in [-0.001, -100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut providers = BTreeMap::new();
        providers.insert(
            "claude".to_owned(),
            Some(ProviderTogglePatch {
                daily_cu_cap: Some(Some(bad_cap)),
                ..Default::default()
            }),
        );
        let patch = TogglePatch {
            providers: Some(providers),
            ..Default::default()
        };
        assert_eq!(
            store.apply_patch(&patch, 10).unwrap_err(),
            ToggleError::InvalidInput("invalid_daily_cu_cap"),
            "{bad_cap:?}"
        );
    }
    assert!(!store.path().exists());

    // Fill up to MAX_TOGGLE_PROVIDERS (32); 33rd fails without losing existing 32.
    let mut full = BTreeMap::new();
    for i in 0..MAX_TOGGLE_PROVIDERS {
        full.insert(
            format!("p_{i:02}"),
            Some(ProviderTogglePatch {
                burn_mode: Some(true),
                ..Default::default()
            }),
        );
    }
    store
        .apply_patch(
            &TogglePatch {
                providers: Some(full),
                ..Default::default()
            },
            20,
        )
        .unwrap();

    let mut extra = BTreeMap::new();
    extra.insert(
        "p_extra".to_owned(),
        Some(ProviderTogglePatch {
            burn_mode: Some(true),
            ..Default::default()
        }),
    );
    assert_eq!(
        store
            .apply_patch(
                &TogglePatch {
                    providers: Some(extra),
                    ..Default::default()
                },
                30
            )
            .unwrap_err(),
        ToggleError::TooManyProviders
    );
    let state = store.load().unwrap();
    assert_eq!(state.providers.len(), MAX_TOGGLE_PROVIDERS);
    assert!(!state.providers.contains_key("p_extra"));

    // Updating an existing provider while at 32 succeeds.
    let mut update_existing = BTreeMap::new();
    update_existing.insert(
        "p_00".to_owned(),
        Some(ProviderTogglePatch {
            always_active: Some(true),
            ..Default::default()
        }),
    );
    let updated = store
        .apply_patch(
            &TogglePatch {
                providers: Some(update_existing),
                ..Default::default()
            },
            40,
        )
        .unwrap();
    assert!(updated.providers["p_00"].always_active);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn corrupt_and_redirected_store_fails_closed_without_overwriting() {
    let root = temp_root("fw-toggles-corrupt");
    let store = ToggleStore::new(&root);

    for bad_bytes in [
        b"{corrupt".as_slice(),
        b"{}",
        br#"{"schema_version":2,"auto_clear":false,"auto_restore":false,"ad_hoc_mode":false,"gate_queue_enabled":false,"providers":{},"updated_at_ms":0}"#,
        concat!(
        r#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"#,
        r#""ad_hoc_mode":false,"gate_queue_enabled":false,"#,
        r#""providers":{"BAD":{"burn_mode":false,"always_active":false,"#,
        r#""step_down_enabled":false,"daily_cu_cap":null}},"updated_at_ms":0}"#,
).as_bytes(),
        concat!(
        r#"{"schema_version":1,"auto_clear":false,"auto_restore":false,"#,
        r#""ad_hoc_mode":false,"gate_queue_enabled":false,"#,
        r#""providers":{"claude":{"burn_mode":false,"always_active":false,"#,
        r#""step_down_enabled":false,"daily_cu_cap":-1.0}},"updated_at_ms":0}"#,
).as_bytes(),
    ] {
        fs::write(store.path(), bad_bytes).unwrap();
        assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
        assert_eq!(
            store
                .apply_patch(
                    &TogglePatch {
                        auto_clear: Some(true),
                        ..Default::default()
                    },
                    50
                )
                .unwrap_err(),
            ToggleError::StoreUnavailable
        );
        assert_eq!(fs::read(store.path()).unwrap(), bad_bytes);
    }

    let fixture = RedirectFixture::new("fw-toggles-redirect");
    let redirected = ToggleStore::new(&fixture.link);
    assert_eq!(
        redirected.load().unwrap_err(),
        ToggleError::StoreUnavailable
    );
    assert_eq!(
        redirected
            .apply_patch(
                &TogglePatch {
                    auto_clear: Some(true),
                    ..Default::default()
                },
                60
            )
            .unwrap_err(),
        ToggleError::StoreUnavailable
    );
    assert!(fs::read_dir(&fixture.target).unwrap().next().is_none());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_colab_only_store_migrates_and_partial_unversioned_store_fails_closed() {
    let root = temp_root("fw-toggles-legacy-colab");
    let store = ToggleStore::new(&root);
    fs::create_dir_all(&root).unwrap();

    let without_layout = r#"{"provider_pacing":{"colab":{"always_active":true,"daily_cu_cap":5.0}}}"#;
    fs::write(store.path(), without_layout).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.schema_version, TOGGLES_SCHEMA_VERSION);
    assert!(loaded.provider_pacing["colab"].always_active);
    assert_eq!(loaded.provider_pacing["colab"].daily_cu_cap, Some(5.0));
    assert_eq!(loaded.grid_layout, None);

    let with_layout = r#"{"provider_pacing":{"colab":{"always_active":false,"daily_cu_cap":2.5}},"grid_layout":["colab","claude"]}"#;
    fs::write(store.path(), with_layout).unwrap();
    let loaded = store.load().unwrap();
    assert_eq!(loaded.grid_layout.as_deref(), Some(&["colab".to_owned(), "claude".to_owned()][..]));

    let partial_extra = br#"{"provider_pacing":{"colab":{"always_active":true}},"unexpected":true}"#;
    fs::write(store.path(), partial_extra).unwrap();
    assert_eq!(store.load().unwrap_err(), ToggleError::StoreUnavailable);
    assert_eq!(fs::read(store.path()).unwrap(), partial_extra);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn legacy_colab_daily_cu_cap_boundary_syncs_or_rejects_consistently() {
    let root = temp_root("fw-toggles-legacy-cap");
    let store = ToggleStore::new(&root);
    for bad in [-0.0, 0.0, 0.5, 3000.1] {
        let patch: TogglePatch =
            serde_json::from_value(json!({"providers":{"colab":{"daily_cu_cap":bad}}})).unwrap();
        assert_eq!(
            store.apply_patch(&patch, 100).unwrap_err(),
            ToggleError::InvalidInput("invalid_daily_cu_cap"),
            "{bad}"
        );
    }
    assert!(!store.path().exists());

    let valid: TogglePatch =
        serde_json::from_value(json!({"providers":{"colab":{"daily_cu_cap":10.0}}})).unwrap();
    let saved = store.apply_patch(&valid, 101).unwrap();
    assert_eq!(saved.providers["colab"].daily_cu_cap, Some(10.0));
    assert_eq!(saved.provider_pacing["colab"].daily_cu_cap, Some(10.0));
    let _ = fs::remove_dir_all(root);
}
