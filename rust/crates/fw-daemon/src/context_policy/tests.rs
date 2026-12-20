mod evaluation;
mod overrides;
mod windows;

#[test]
fn versioned_policy_writes_flags_and_migrates_legacy_omissions() {
    let policy = super::ContextPolicy::default();
    let value = serde_json::to_value(&policy).unwrap();
    assert_eq!(value["schema_version"], 2);
    assert_eq!(value["auto_bookmark_enabled"], true);
    assert_eq!(value["auto_restore_enabled"], true);
    let legacy: super::ContextPolicy = serde_json::from_str(
        r#"{
        "auto_compact_enabled":true,"auto_compact_threshold_pct":85,
        "auto_clear_enabled":true,"auto_clear_trigger":"after_task_handoff"
    }"#,
    )
    .unwrap();
    assert!(!legacy.auto_bookmark_enabled && !legacy.auto_restore_enabled);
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
