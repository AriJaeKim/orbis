use super::*;
use crate::threads::{NewThread, ThreadStore};

const SECRET: &str = "Use staging only";

fn fixture() -> (Arc<Store>, ThreadStore) {
    let dir = crate::storage::tests::temp_root("prompt-budget");
    let rows = json!([{"id":"demo","name":"Demo","rules":[{"enabled":true,"text":SECRET}]}]);
    std::fs::write(dir.join("projects.json"), rows.to_string()).unwrap();
    let threads = ThreadStore::open(&dir).unwrap();
    (
        Store::new(crate::project_rules::Source(dir, Default::default())),
        threads,
    )
}

fn thread(threads: &ThreadStore, project: Option<&str>) -> ThreadRecord {
    let input = NewThread {
        id: None,
        title: "t".into(),
        provider: "claude".into(),
        model: "m".into(),
        project_id: project.map(str::to_owned),
    };
    threads.create_thread(input, chrono::Utc::now()).unwrap()
}

#[test]
fn measures_the_parts_the_send_path_builds_without_returning_them() {
    let (store, threads) = fixture();
    let thread = thread(&threads, Some("demo"));
    let body = budget(Some(&store), Some(&thread));
    let core = Core::load(Some(&store), Some("demo")).unwrap();
    let stable = &body["sections"]["stable"];
    assert_eq!(stable["status"], "measured");
    assert_eq!(stable["bytes"], core.text().len());
    let block = packet(&store, Some("demo"), core.text(), "").unwrap();
    assert_eq!(body["sections"]["context"]["bytes"], block.len());
    assert_eq!(body["sections"]["volatile"]["bytes"], 0);
    assert_eq!(body["total_bytes"], core.text().len() + block.len());
    let text = body.to_string();
    assert!(
        !text.contains(SECRET) && !text.contains("projects.json"),
        "{text}"
    );
}

#[test]
fn absent_parts_are_not_applicable_and_unknown_parts_void_the_total() {
    let (store, threads) = fixture();
    let none = budget(Some(&store), None);
    let projectless = budget(None, Some(&thread(&threads, None)));
    for body in [none, projectless] {
        assert_eq!(body["sections"]["stable"]["status"], "not_applicable");
        assert!(body["sections"]["stable"]["bytes"].is_null());
        assert!(body["total_bytes"].is_null());
    }
    let parts = [Section::of("abc"), Section::Unknown, Section::NotApplicable];
    let body = report(None, parts);
    assert!(body["total_bytes"].is_null() && body["total_chars"].is_null());
    assert!(body["sections"]["context"]["bytes"].is_null());
}

#[test]
fn profile_and_breakdown_measure_rendered_bands_and_observed_sources() {
    use crate::context_policy::{BudgetProfile, ContextPolicy};
    let (store, threads) = fixture();
    let thread = thread(&threads, Some("demo"));
    threads
        .set_context_policy(ContextPolicy {
            budget_profile: Some(BudgetProfile::Balanced),
            ..Default::default()
        })
        .unwrap();
    let before = budget(Some(&store), Some(&thread));
    assert_eq!(before["budget"]["profile"], "balanced");
    assert_eq!(before["budget"]["bytes"], 16384);
    assert_eq!(before["budget"]["tokens"], 4096);
    assert!(before["last_turn"]["cache_read_share"].is_null());
    let core = Core::load(Some(&store), Some("demo")).unwrap();
    let split = packet_split(&store, Some("demo"), core.text(), "", "").unwrap();
    let expected = estimate_tokens(core.text(), ContentClass::Mixed)
        + estimate_tokens(&split.stable_header, ContentClass::JsonSchema);
    assert_eq!(
        before["stable_prefix_bytes"],
        core.len() + split.stable_header.len()
    );
    assert_eq!(before["volatile_turn_bytes"], 0);
    assert_eq!(before["total_estimated_tokens"], expected);

    record_cli(
        &store.source.0,
        &thread.id,
        "claude",
        &json!({
            "tools_bytes": 23, "skills_bytes": 101, "hooks_bytes": 3,
            "cache_read_input_tokens": 300, "cache_creation_input_tokens": 100,
            "text": SECRET,
        }),
        Some(48),
    );
    let body = budget(Some(&store), Some(&thread));
    assert_eq!(
        body["last_turn"],
        json!({
            "tools_bytes": 23, "skills_bytes": 101, "hooks_bytes": 3, "rag_bytes": 48,
            "cache_read_tokens": 300, "cache_write_tokens": 100,
            "cache_read_share": 0.75, "cache_write_share": 0.25,
        })
    );
    assert!(!body.to_string().contains(SECRET));
    for usage in [
        json!({"cached_input_tokens":5}),
        json!({"cache_read_input_tokens":0,"cache_creation_input_tokens":0}),
    ] {
        record_cli(&store.source.0, &thread.id, "claude", &usage, None);
        let report = budget(Some(&store), Some(&thread));
        assert!(report["last_turn"]["cache_read_share"].is_null());
        assert!(report["last_turn"]["cache_write_share"].is_null());
        assert!(report["last_turn"]["tools_bytes"].is_null());
    }
}

#[test]
fn persisted_packet_budget_applies_to_the_send_path_and_the_report() {
    use crate::context_policy::{BudgetProfile, ContextPolicy};
    let (store, threads) = fixture();
    let thread = thread(&threads, Some("demo"));
    threads
        .set_context_policy(ContextPolicy {
            budget_profile: Some(BudgetProfile::Custom {
                tokens: 1,
                bytes: 4096,
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(
        packet_split(&store, Some("demo"), "rules", "", ""),
        Err("protected_context_too_large")
    );
    let body = budget(Some(&store), Some(&thread));
    assert!(body["total_estimated_tokens"].is_null());
    assert!(body["stable_prefix_bytes"].is_null());
}
