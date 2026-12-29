use super::*;
use crate::auto_task_routing::{TaskTier::*, default_rules};
use crate::storage::tests::temp_root;

#[test]
fn saved_pre_catalog_pins_load_and_allow_patch() {
    let store = ToggleStore::new(temp_root("legacy-routing-pins"));
    let flagship = [
        "claude-sonnet-5-5", "claude-sonnet-5-6", "gpt-6-sol", "gpt-6.1-sol",
        "gpt-6.1-terra", "gemini-4-carbon",
    ];
    let mut cases = 0;
    for (tier, ids) in [
        (Trivial, &["gemini-4-carbon"][..]),
        (Light, &["gemini-4-carbon"]),
        (Standard, &["claude-opus-5-5", "gpt-6-astra", "gpt-6.2-astra",
                     "gemini-4-hydrogen", "gpt-5.6-luna"]),
        (Complex, &flagship),
        (Deep, &flagship),
        (Critical, &flagship[..4]),
    ] {
        for &id in ids {
            let mut rules = default_rules();
            let mut pin = rules[0].clone();
            pin.id = "legacy".into();
            pin.tier = tier;
            pin.effort = tier.default_effort();
            pin.model = id.into();
            rules.push(pin.clone());
            let mut saved = serde_json::to_value(ToggleState::default()).unwrap();
            saved["auto_routing_rules"] = json!(rules);
            std::fs::write(store.path(), saved.to_string()).unwrap();
            let state = store.load().unwrap_or_else(|e| panic!("{tier:?}/{id}: {e}"));
            assert!(state.auto_routing_rules.contains(&pin));
            store.apply_patch(&TogglePatch {
                auto_routing_rules: Some(default_rules()), ..Default::default()
            }, Utc::now().timestamp_millis()).unwrap();
            cases += 1;
        }
    }
    assert_eq!(cases, 23);
}
