mod evaluation;
mod overrides;
mod rollback_recovery;
mod windows;

#[test]
fn versioned_policy_writes_flags_and_migrates_legacy_omissions() {
    let policy = super::ContextPolicy::default();
    let value = serde_json::to_value(&policy).unwrap();
    assert_eq!(value["schema_version"], super::POLICY_SCHEMA);
    assert_eq!(value["auto_bookmark_enabled"], true);
    assert_eq!(value["auto_restore_enabled"], true);
    assert_eq!(value["auto_clear_threshold_pct"], 60);
    assert_eq!(value["auto_compact_threshold_pct"], 85);
    for schema in [None, Some(1), Some(2), Some(super::POLICY_SCHEMA)] {
        let omitted = schema.unwrap_or(1) >= 2;
        for bookmark in [None, Some(false), Some(true)] {
            for restore in [None, Some(false), Some(true)] {
                let mut doc = serde_json::json!({
                    "auto_compact_enabled": true, "auto_compact_threshold_pct": 85,
                    "auto_clear_enabled": true, "auto_clear_trigger": "after_task_handoff"
                });
                if let Some(version) = schema {
                    doc["schema_version"] = version.into();
                }
                if let Some(enabled) = bookmark {
                    doc["auto_bookmark_enabled"] = enabled.into();
                }
                if let Some(enabled) = restore {
                    doc["auto_restore_enabled"] = enabled.into();
                }
                let parsed: super::ContextPolicy = serde_json::from_value(doc).unwrap();
                assert_eq!(parsed.schema_version, schema.unwrap_or(1));
                assert_eq!(parsed.auto_bookmark_enabled, bookmark.unwrap_or(omitted));
                assert_eq!(parsed.auto_restore_enabled, restore.unwrap_or(omitted));
                let saved = serde_json::to_value(&parsed).unwrap();
                assert_eq!(saved["auto_bookmark_enabled"], bookmark.unwrap_or(omitted));
                assert_eq!(saved["auto_restore_enabled"], restore.unwrap_or(omitted));
            }
        }
    }
    assert_eq!(
        serde_json::from_value::<super::ContextPolicy>(value).unwrap(),
        policy
    );
}

#[test]
fn legacy_saved_policy_migrates_deterministically_and_loads_cleanly() {
    // 1. Legacy v2 default (85% compact / 95% clear) upgrades cleanly to v3 (60% clear / 85% compact).
    let v2_default: super::ContextPolicy = serde_json::from_str(
        r#"{
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_clear_threshold_pct": 95,
        "compact_rearm_pct": 60,
        "context_window_k_tokens": null
    }"#,
    )
    .unwrap();
    assert!(v2_default.is_legacy_schema());
    assert!(v2_default.validate().is_err());
    let (migrated, changed) = v2_default.migrate_legacy();
    assert!(changed);
    assert_eq!(migrated.schema_version, super::POLICY_SCHEMA);
    assert_eq!(migrated.auto_clear_threshold_pct, Some(60));
    assert_eq!(migrated.auto_compact_threshold_pct, 85);
    assert_eq!(migrated.validate(), Ok(()));
    // Migration is idempotent.
    let (again, changed_again) = migrated.clone().migrate_legacy();
    assert!(!changed_again);
    assert_eq!(again, migrated);

    // 2. Legacy v2 token policy where clear > compact migrates to clear + 40_000 <= compact.
    let v2_tokens: super::ContextPolicy = serde_json::from_str(
        r#"{
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_compact_threshold_tokens": 120000,
        "auto_clear_threshold_tokens": 175000,
        "auto_clear_threshold_pct": 95,
        "context_window_k_tokens": null
    }"#,
    )
    .unwrap();
    let (migrated_tok, changed_tok) = v2_tokens.migrate_legacy();
    assert!(changed_tok);
    assert_eq!(migrated_tok.auto_clear_threshold_tokens, Some(120_000));
    assert_eq!(migrated_tok.auto_compact_threshold_tokens, Some(175_000));
    assert_eq!(migrated_tok.validate(), Ok(()));

    // 3. An unversioned policy preserves omitted opt-outs during threshold migration.
    let dir = crate::storage::tests::TempDir::new("legacy-policy-load");
    let store = crate::threads::ThreadStore::open(dir.path()).unwrap();
    let legacy_disk = serde_json::json!({
        "schema_version": 1,
        "context_policy": {
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 85,
            "auto_clear_enabled": true,
            "auto_clear_trigger": "after_task_handoff",
            "context_window_k_tokens": null,
            "compact_rearm_pct": 60,
            "auto_compact_threshold_tokens": 150000,
            "auto_clear_threshold_tokens": 155000,
            "auto_clear_threshold_pct": 95
        }
    });
    std::fs::write(
        dir.path().join("sessions").join("context-policy.json"),
        serde_json::to_vec(&legacy_disk).unwrap(),
    )
    .unwrap();
    let loaded = store.context_policy().unwrap();
    assert_eq!(loaded.schema_version, super::POLICY_SCHEMA);
    assert!(!loaded.auto_bookmark_enabled && !loaded.auto_restore_enabled);
    assert_eq!(loaded.auto_clear_threshold_tokens, Some(150_000));
    assert_eq!(loaded.auto_compact_threshold_tokens, Some(190_000));
    assert_eq!(loaded.auto_clear_threshold_pct, Some(60));
    assert_eq!(loaded.validate(), Ok(()));

    // 4. Window-aware migration bounds compact below context_window_k_tokens and drops pairs
    // that cannot fit 40K headroom on small windows.
    let tight_v2: super::ContextPolicy = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_compact_threshold_tokens": 160000,
        "auto_clear_threshold_tokens": 190000,
        "auto_clear_threshold_pct": 95,
        "context_window_k_tokens": 200
    }))
    .unwrap();
    let (migrated_tight, changed_tight) = tight_v2.migrate_legacy();
    assert!(changed_tight);
    assert!(migrated_tight.auto_compact_threshold_tokens.unwrap() < 200_000);
    assert!(
        migrated_tight.auto_clear_threshold_tokens.unwrap()
            + super::MIN_CLEAR_COMPACT_HEADROOM_TOKENS
            <= migrated_tight.auto_compact_threshold_tokens.unwrap()
    );
    assert_eq!(migrated_tight.validate_persisted(), Ok(()));

    let tiny_v2: super::ContextPolicy = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_compact_threshold_tokens": 30000,
        "auto_clear_threshold_tokens": 35000,
        "auto_clear_threshold_pct": 95,
        "context_window_k_tokens": 40
    }))
    .unwrap();
    let (migrated_tiny, changed_tiny) = tiny_v2.migrate_legacy();
    assert!(changed_tiny);
    assert_eq!(migrated_tiny.auto_compact_threshold_tokens, None);
    assert_eq!(migrated_tiny.auto_clear_threshold_tokens, None);
    assert_eq!(migrated_tiny.validate_persisted(), Ok(()));
}

#[test]
fn window_presets_disable_token_compact_on_small_windows_and_token_clear_precedes_pct() {
    let presets = super::window_presets();
    let quick = presets
        .iter()
        .find(|p| p.task == Some(super::ContextTaskKind::Quick))
        .unwrap();
    assert_eq!(quick.auto_compact_threshold_tokens, None);
    assert_eq!(quick.auto_clear_threshold_tokens, Some(19_200));
    for ov in &presets {
        if let (Some(cl), Some(co)) = (
            ov.auto_clear_threshold_tokens,
            ov.auto_compact_threshold_tokens,
        ) {
            assert!(cl + super::MIN_CLEAR_COMPACT_HEADROOM_TOKENS <= co);
        }
    }

    // Explicit auto_clear_threshold_tokens takes precedence over auto_clear_threshold_pct.
    let p = super::ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        auto_clear_trigger: super::AutoClearTrigger::ManualOnly,
        auto_clear_threshold_tokens: Some(150_000),
        auto_compact_threshold_tokens: Some(190_000),
        auto_clear_threshold_pct: Some(60), // 120K on 200K window must NOT fire before 150K
        ..Default::default()
    };
    let mut hyst = super::CompactionHysteresis::armed();
    assert_eq!(
        super::evaluate_context_action_for_tokens(&p, 140_000, 200_000, 0, false, &mut hyst),
        super::ContextAction::None
    );
    assert_eq!(
        super::evaluate_context_action_for_tokens(&p, 150_000, 200_000, 0, false, &mut hyst),
        super::ContextAction::ClearWithHandoff
    );
}

#[test]
fn set_context_policy_succeeds_despite_unrelated_provider_hooks_issue() {
    let dir = crate::storage::tests::TempDir::new("unrelated-hooks");
    let state = dir.path().join("daemon");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(
        dir.path().join("hooks-config.json"),
        serde_json::json!({
            "enabled": true,
            "modules": { "handoff_snapshot": { "enabled": true } }
        })
        .to_string(),
    )
    .unwrap();
    let store = crate::threads::ThreadStore::open(&state).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let valid = super::ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    assert_eq!(
        store
            .set_context_policy_checked(valid.clone(), Some(&home), true)
            .unwrap(),
        valid
    );
}

#[test]
fn migration_handles_legacy_80_95_and_one_sided_clear_tokens() {
    // Legacy 80% compact / 95% clear migrates cleanly with >= 25 percentage points headroom.
    let legacy_80_95: super::ContextPolicy = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 80,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_clear_threshold_pct": 95,
        "compact_rearm_pct": 60,
        "context_window_k_tokens": null
    }))
    .unwrap();
    let (migrated, changed) = legacy_80_95.migrate_legacy();
    assert!(changed);
    assert_eq!(migrated.auto_compact_threshold_pct, 95);
    assert_eq!(migrated.auto_clear_threshold_pct, Some(70));
    assert_eq!(migrated.validate_persisted(), Ok(()));

    // Legacy one-sided clear-only 190K with explicit 200K window bounds below implied compact - 40K.
    let legacy_clear_only: super::ContextPolicy = serde_json::from_value(serde_json::json!({
        "schema_version": 2,
        "auto_compact_enabled": true,
        "auto_compact_threshold_pct": 85,
        "auto_clear_enabled": true,
        "auto_clear_trigger": "after_task_handoff",
        "auto_clear_threshold_tokens": 190000,
        "auto_clear_threshold_pct": 60,
        "context_window_k_tokens": 200
    }))
    .unwrap();
    let (migrated_cl, changed_cl) = legacy_clear_only.migrate_legacy();
    assert!(changed_cl);
    assert_eq!(migrated_cl.auto_clear_threshold_tokens, Some(130_000));
    assert_eq!(migrated_cl.validate_persisted(), Ok(()));
    let (again, changed_again) = migrated_cl.clone().migrate_legacy();
    assert!(!changed_again);
    assert_eq!(again, migrated_cl);
}

#[test]
fn policy_writes_check_the_given_home_and_tests_never_read_the_real_one() {
    assert_eq!(super::resolve_policy_write_host_home(), (None, true));

    let dir = crate::storage::tests::TempDir::new("isolated-home");
    let state = dir.path().join("daemon");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::create_dir_all(home.join(".claude")).unwrap();
    let set_native = |limit: &str| {
        let env = serde_json::json!({"env": {"CLAUDE_CODE_AUTO_COMPACT_WINDOW": limit}});
        std::fs::write(home.join(".claude/settings.json"), env.to_string()).unwrap();
    };
    let store = crate::threads::ThreadStore::open(&state).unwrap();
    let policy = super::ContextPolicy::default();
    // Claude's own 155K compaction would run before the default 120K clear has 40K of headroom.
    set_native("155000");
    let err = store
        .set_context_policy_checked(policy.clone(), Some(&home), true)
        .unwrap_err()
        .to_string();
    assert!(err.contains("default claude clear (120000)"), "{err}");
    set_native("175000");
    assert!(
        store
            .set_context_policy_checked(policy.clone(), Some(&home), true)
            .is_ok()
    );
    assert!(store.set_context_policy(policy).is_ok());
}

#[test]
fn pre_v2_wire_format_preserves_skipped_false_on_upgrade() {
    // Serialized by the pre-v2 ContextPolicy with clear enabled and both
    // skip_serializing_if = "std::ops::Not::not" switches turned off.
    let old = r#"{"auto_compact_enabled":false,"auto_compact_threshold_pct":85,"auto_clear_enabled":true,"auto_clear_trigger":"after_task_handoff","context_window_k_tokens":null}"#;
    let policy: super::ContextPolicy = serde_json::from_str(old).unwrap();
    let (upgraded, _) = policy.migrate_legacy();
    let saved = serde_json::to_value(upgraded).unwrap();
    assert_eq!(saved["auto_bookmark_enabled"], false);
    assert_eq!(saved["auto_restore_enabled"], false);
}
