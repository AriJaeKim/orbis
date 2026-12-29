use super::*;
use serde_json::{Value, json};

fn fixture() -> Arc<Store> {
    let dir = crate::storage::tests::temp_root("frozen-context");
    Store::new(project_rules::Source(dir, Default::default()))
}

fn set_rules(store: &Store, rules: Value) {
    let rows = json!([
        {"id":"demo","name":"Demo","rules":rules},
        {"id":"other","name":"Other","rules":[{"enabled":true,"text":"Other only"}]}
    ]);
    std::fs::write(store.source.0.join("projects.json"), rows.to_string()).unwrap();
}

fn snapshot(store: &Arc<Store>, project: &str) -> Option<Arc<str>> {
    Core::load(Some(store), Some(project)).unwrap().freeze(
        Some("thread"),
        "generation".into(),
        "local",
        Some("model"),
    )
}

fn publish(store: &Store, value: Value) {
    let slot = MemorySlot::ProjectShared {
        project_id: "demo".into(),
    };
    let previous = store.memory.get(&slot).unwrap();
    let content =
        format!("raw notes\n<!-- orbis:frozen-context:v1 -->\n{value}\n{CLOSE}\nprivate notes");
    store
        .memory
        .save(
            &slot,
            &content,
            previous.sha256.as_deref(),
            !previous.exists,
            1,
        )
        .unwrap();
}

#[test]
fn generation_timestamps_scope_snapshots_without_changing_prefix_bytes() {
    let store = fixture();
    set_rules(&store, json!([{"enabled":true,"text":"Use staging"}]));
    let freeze = |timestamp: &str| {
        Core::load(Some(&store), Some("demo"))
            .unwrap()
            .freeze(Some("thread"), timestamp.into(), "local", None)
            .unwrap()
    };
    let first = freeze("2026-12-28T10:00:00Z");
    let next = freeze("2026-12-28T10:01:00Z");
    assert!(!Arc::ptr_eq(&first, &next));
    assert_eq!(first.as_bytes(), next.as_bytes());
}

#[test]
fn revisions_and_revocations_replace_only_current_project() {
    let store = fixture();
    set_rules(&store, json!([{"enabled":true,"text":"Use staging"}]));
    publish(
        &store,
        json!({"project_id":"demo","architecture_summary":"Local daemon","observation_digest":"Index ready"}),
    );
    let first_core = Core::load(Some(&store), Some("demo")).unwrap();
    assert!(first_core.observation_tail().is_some_and(|obs| obs.contains("Index ready")));
    let first = first_core
        .freeze(Some("thread"), "generation".into(), "local", Some("model"))
        .unwrap();
    assert!(
        first.contains("Use staging")
            && first.contains("Local daemon")
            && !first.contains("Index ready"),
        "volatile observation_digest must stay out of frozen Bands 0-1: {first}"
    );
    assert!(!first.contains("notes"));
    assert!(Arc::ptr_eq(&first, &snapshot(&store, "demo").unwrap()));
    let other = snapshot(&store, "other").unwrap();
    assert!(other.contains("Other only"));
    assert!(!other.contains("Use staging") && !other.contains("Index ready"));
    publish(
        &store,
        json!({"project_id":"demo","architecture_summary":"Local daemon","observation_digest":"New digest"}),
    );
    let second_core = Core::load(Some(&store), Some("demo")).unwrap();
    assert!(second_core.observation_tail().is_some_and(|obs| obs.contains("New digest")));
    let second = second_core
        .freeze(Some("thread"), "generation".into(), "local", Some("model"))
        .unwrap();
    assert!(!second.contains("New digest") && !second.contains("Index ready"));
    assert_eq!(
        first.as_bytes(),
        second.as_bytes(),
        "mutating observation_digest must leave frozen prefix 100% byte-identical"
    );
    assert!(Arc::ptr_eq(&first, &second));
    publish(
        &store,
        json!({"project_id":"demo","architecture_summary":"Updated daemon","observation_digest":"New digest"}),
    );
    let third = snapshot(&store, "demo").unwrap();
    assert!(third.contains("Updated daemon") && !third.contains("Local daemon"));
    assert_ne!(first, third);
    set_rules(&store, json!([{"enabled":false,"text":"Use staging"}]));
    let revoked = snapshot(&store, "demo").unwrap();
    assert!(!revoked.contains("Use staging"));
    assert!(first.contains("Use staging"));
    assert!(Arc::ptr_eq(&other, &snapshot(&store, "other").unwrap()));
    publish(
        &store,
        json!({"project_id":"other","observation_digest":"Wrong scope"}),
    );
    assert!(snapshot(&store, "demo").is_none());
    assert!(snapshot(&store, "missing").is_none());
}

#[test]
fn scopes_partition_snapshots_without_leaking_metadata() {
    let store = fixture();
    set_rules(&store, json!([{"enabled":true,"text":"Run checks"}]));
    let first = snapshot(&store, "demo").unwrap();
    for (thread, generation, provider, model) in [
        ("new", "generation", "local", "model"),
        ("thread", "next", "local", "model"),
        ("thread", "generation", "remote", "model"),
        ("thread", "generation", "local", "new"),
    ] {
        let next = Core::load(Some(&store), Some("demo"))
            .unwrap()
            .freeze(Some(thread), generation.into(), provider, Some(model))
            .unwrap();
        assert_eq!(first.as_bytes(), next.as_bytes());
        assert!(!Arc::ptr_eq(&first, &next));
    }
}

#[test]
fn rejects_ambiguous_unversioned_and_arbitrary_memory() {
    let json = r#"{"project_id":"demo","observation_digest":"published"}"#;
    let open = "<!-- orbis:frozen-context:v1 -->";
    let block = format!("{open}\n{json}\n{CLOSE}");
    for text in [
        json.to_string(),
        format!("## Observational Memory\n{json}"),
        format!("{open}\n{json}"),
        format!("{block}\n{block}"),
        block.replace("v1", "v2"),
        block.replace("observation_digest", "raw_conversation"),
    ] {
        assert!(published(&text, "demo").is_none());
    }
}

#[test]
fn mandatory_bytes_win_and_optional_sections_are_atomic() {
    let store = fixture();
    let rule = json!({"enabled":true,"text":"\u{754c}".repeat(512)});
    set_rules(&store, json!(vec![rule.clone(); 6]));
    assert!(matches!(
        Core::load(Some(&store), Some("demo")),
        Err("frozen_rules_too_large")
    ));
    set_rules(&store, json!(vec![rule; 5]));
    publish(
        &store,
        json!({"project_id":"demo","architecture_summary":"a".repeat(MAX_ARCH_SUMMARY_BYTES),
        "observation_digest":"small digest"}),
    );
    let core = Core::load(Some(&store), Some("demo")).unwrap();
    assert!(
        core.observation_tail()
            .is_some_and(|obs| obs.contains("small digest"))
    );
    let text = core
        .freeze(Some("thread"), "generation".into(), "local", Some("model"))
        .unwrap();
    assert!(text.len() <= MAX_FROZEN_CONTEXT_BYTES);
    assert_eq!(text.matches('\u{754c}').count(), 5 * 512);
    assert!(!text.contains("Architecture") && !text.contains("small digest"));
    publish(
        &store,
        json!({"project_id":"demo","observation_digest":"b".repeat(MAX_OBSERVATION_DIGEST_BYTES+1)}),
    );
    let oversized = Core::load(Some(&store), Some("demo")).unwrap();
    assert!(oversized.observation_tail().is_none());
    assert!(
        !oversized
            .freeze(Some("thread"), "generation".into(), "local", Some("model"))
            .unwrap()
            .contains("Observational Memory")
    );
}

#[test]
fn cli_retains_whole_prefix_before_evicted_history() {
    let store = fixture();
    set_rules(
        &store,
        json!(vec![json!({"enabled":true,"text":"a".repeat(500)}); 10]),
    );
    let text = snapshot(&store, "demo").unwrap();
    let mut history = vec![ChatMessage::system(text.as_ref())];
    history.extend((0..30).map(|i| ChatMessage::user(format!("turn-{i}:{}", "x".repeat(1000)))));
    let rendered = crate::web_host_routes::format_cli_prompt_with_history("question", &history);
    assert!(rendered.starts_with(text.as_ref()) && rendered.ends_with("question"));
    assert!(!rendered.contains("turn-0:") && rendered.contains("turn-29:"));
    assert_eq!(rendered.matches("Project Rules (").count(), 1);
}
