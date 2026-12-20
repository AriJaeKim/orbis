mod evaluation;
mod overrides;
mod windows;

#[test]
fn default_policy_omits_disabled_bookmark_and_restore_flags() {
    let policy = super::ContextPolicy::default();
    let value = serde_json::to_value(&policy).unwrap();
    assert!(value.get("auto_bookmark_enabled").is_none());
    assert!(value.get("auto_restore_enabled").is_none());
    assert_eq!(
        serde_json::from_value::<super::ContextPolicy>(value).unwrap(),
        policy
    );
}
