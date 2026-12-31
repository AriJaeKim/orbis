use super::*;
use serde_json::{Value, json};
use crate::storage::tests::TempDir;

fn set(raw: Value) -> ThreadPatch {
    serde_json::from_value(json!({ "effort": raw })).unwrap()
}

fn input(id: &str) -> NewThread {
    NewThread {
        id: Some(id.into()),
        title: "Test thread".into(),
        provider: "codex".into(),
        model: "m".into(),
        project_id: None,
    }
}

#[test]
fn effort_is_saved_per_thread_and_survives_reopen() {
    let root = TempDir::new("fw-thread-effort");
    let now = fixed_time("2026-12-06T10:00:00Z");
    let store = ThreadStore::open(root.path()).unwrap();
    let created = store.create_chat(input("a"), None, false, Some(" LOW "), now).unwrap();
    assert_eq!(created.effort.as_deref(), Some("low"));
    new_thread(&store, "b");
    assert_eq!(store.patch_thread("b", set(json!("high"))).unwrap().effort.as_deref(), Some("high"));

    let reopened = ThreadStore::open(root.path()).unwrap();
    let saved = |id: &str| reopened.get_thread(id).unwrap().effort;
    assert_eq!(saved("a").as_deref(), Some("low"));
    assert_eq!(saved("b").as_deref(), Some("high"));
    let rows = reopened.list_metadata().unwrap();
    let listed = |id: &str| rows.iter().find(|row| row.id == id).unwrap().effort.clone();
    assert_eq!(listed("a").as_deref(), Some("low"));
    assert_eq!(listed("b").as_deref(), Some("high"));

    // Another preference leaves the level alone.
    let star = ThreadPatch { starred: Some(true), ..Default::default() };
    assert_eq!(reopened.patch_thread("a", star).unwrap().effort.as_deref(), Some("low"));
    // Null and "" both restore the default.
    assert_eq!(reopened.patch_thread("a", set(Value::Null)).unwrap().effort, None);
    assert_eq!(reopened.patch_thread("b", set(json!(""))).unwrap().effort, None);
    let reopened = ThreadStore::open(root.path()).unwrap();
    assert_eq!(reopened.get_thread("a").unwrap().effort, None);
    assert!(reopened.get_thread("a").unwrap().starred);
    assert!(reopened.list_metadata().unwrap().iter().all(|row| row.effort.is_none()));
}

#[test]
fn every_canonical_level_is_accepted_and_others_change_nothing() {
    let root = TempDir::new("fw-thread-effort-levels");
    let now = fixed_time("2026-12-06T10:00:00Z");
    let store = ThreadStore::open(root.path()).unwrap();
    new_thread(&store, "a");
    for level in crate::provider_ingest::CANONICAL_EFFORT_LEVELS {
        assert_eq!(store.patch_thread("a", set(json!(level))).unwrap().effort.as_deref(), Some(level));
    }
    store.patch_thread("a", set(json!("high"))).unwrap();
    for bad in ["auto", "hihg", "low high"] {
        assert!(matches!(
            store.patch_thread("a", set(json!(bad))),
            Err(StoreError::InvalidInput(code)) if code == "invalid_effort"
        ));
        assert!(matches!(
            store.create_chat(input("bad"), None, false, Some(bad), now),
            Err(StoreError::InvalidInput(code)) if code == "invalid_effort"
        ));
    }
    assert_eq!(store.get_thread("a").unwrap().effort.as_deref(), Some("high"));
    assert!(matches!(store.get_thread("bad"), Err(StoreError::NotFound(_))));
}

#[test]
fn a_failed_save_creates_no_thread() {
    let root = TempDir::new("fw-thread-effort-fail");
    let now = fixed_time("2026-12-06T10:00:00Z");
    let mut store = ThreadStore::open(root.path()).unwrap();
    store.fail_preferences_write = true;
    assert!(store.create_chat(input("a"), None, false, Some("low"), now).is_err());
    store.fail_preferences_write = false;
    assert!(matches!(store.get_thread("a"), Err(StoreError::NotFound(_))));
    assert_eq!(store.create_chat(input("a"), None, false, None, now).unwrap().effort, None);
    assert_eq!(store.get_thread("a").unwrap().effort, None);
}

#[test]
fn a_project_controls_the_effort_of_its_feed_and_targeted_lead() {
    let root = TempDir::new("fw-thread-effort-project");
    let store = ThreadStore::open(root.path()).unwrap();
    let feed = store.ensure_project_thread("demo", None).unwrap().id;
    for id in ["target", "orch", "free", "member"] {
        new_thread(&store, id);
        store.patch_thread(id, set(json!("high"))).unwrap();
    }
    std::fs::write(
        root.path().join("projects.json"),
        json!([
            {"id":"p1","orchestrator_thread_id":"target","target":{"provider":"codex"}},
            {"id":"p2","orchestrator_thread_id":"orch","orchestrator":"claude"},
            {"id":"p3","orchestrator_thread_id":"free"}
        ])
        .to_string(),
    )
    .unwrap();
    for id in [feed.as_str(), "target", "orch"] {
        let before = store.get_thread(id).unwrap().effort;
        for level in [json!("low"), Value::Null] {
            assert!(
                matches!(
                    store.patch_thread(id, set(level.clone())),
                    Err(StoreError::InvalidInput(code)) if code == "project controls thread route"
                ),
                "{id} {level}"
            );
        }
        assert_eq!(store.get_thread(id).unwrap().effort, before, "{id}");
        // Other preferences stay editable.
        let star = ThreadPatch { starred: Some(true), ..Default::default() };
        assert!(store.patch_thread(id, star).unwrap().starred);
    }
    for id in ["free", "member"] {
        assert_eq!(store.patch_thread(id, set(json!("low"))).unwrap().effort.as_deref(), Some("low"));
    }
}
