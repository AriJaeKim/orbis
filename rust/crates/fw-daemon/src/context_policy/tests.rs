mod evaluation;
mod overrides;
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
    let legacy: super::ContextPolicy = serde_json::from_str(
        r#"{
        "auto_compact_enabled":true,"auto_compact_threshold_pct":85,
        "auto_clear_enabled":true,"auto_clear_trigger":"after_task_handoff"
    }"#,
    )
    .unwrap();
    assert!(!legacy.auto_bookmark_enabled && !legacy.auto_restore_enabled);
    assert!(legacy.is_legacy_schema());
    let mut current = value.clone();
    current
        .as_object_mut()
        .unwrap()
        .remove("auto_bookmark_enabled");
    current
        .as_object_mut()
        .unwrap()
        .remove("auto_restore_enabled");
    assert_eq!(
        serde_json::from_value::<super::ContextPolicy>(current).unwrap(),
        policy
    );
    let saved = serde_json::to_value(&legacy).unwrap();
    assert_eq!(saved["auto_bookmark_enabled"], false);
    assert_eq!(saved["auto_restore_enabled"], false);
    assert_eq!(
        serde_json::from_value::<super::ContextPolicy>(saved).unwrap(),
        legacy
    );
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

    // 3. ThreadStore loads a legacy saved v2 policy file cleanly without failing startup.
    let dir = crate::storage::tests::TempDir::new("legacy-policy-load");
    let store = crate::threads::ThreadStore::open(dir.path()).unwrap();
    let legacy_disk = serde_json::json!({
        "schema_version": 1,
        "context_policy": {
            "schema_version": 2,
            "auto_compact_enabled": true,
            "auto_compact_threshold_pct": 85,
            "auto_clear_enabled": true,
            "auto_clear_trigger": "after_task_handoff",
            "auto_bookmark_enabled": true,
            "auto_restore_enabled": true,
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
    assert_eq!(loaded.auto_clear_threshold_tokens, Some(150_000));
    assert_eq!(loaded.auto_compact_threshold_tokens, Some(190_000));
    assert_eq!(loaded.auto_clear_threshold_pct, Some(60));
    assert_eq!(loaded.validate(), Ok(()));
}
