use super::*;
use crate::storage::tests::TempDir;
use serde_json::json;

fn native(id: &str, archived: bool) -> ThreadMetadata {
    ThreadMetadata {
        id: id.into(),
        title: id.into(),
        project_id: Some("work".into()),
        archived,
        updated_at: String::new(),
    }
}

fn counts(links: Value, row: Value) -> ProjectCounts {
    let temp = TempDir::new("mixed-project-counts");
    std::fs::write(
        temp.path().join("t3-thread-links.json"),
        serde_json::to_vec(&links).unwrap(),
    )
    .unwrap();
    let threads = [
        native("one", false),
        native("two", false),
        native("three", false),
        native("old", true),
    ];
    compute_with_metadata(
        temp.path(),
        &[row],
        Some(&threads),
        &HashSet::new(),
        Ok(vec![]),
    )
    .remove("work")
    .unwrap()
}

#[test]
fn detached_lead_adds_one_to_the_full_native_snapshot() {
    let result = counts(
        json!({"lead": {"project_id": "work", "original_title": "Saved"}}),
        json!({"id": "work", "orchestrator_thread_id": "t3:lead"}),
    );
    assert_eq!(result.daemon_threads, 3);
    assert_eq!(result.threads, 4);
    assert_eq!(result.t3_thread_ids, ["t3:lead"]);
}

#[test]
fn manual_links_and_independent_ownership_form_one_union_per_project() {
    let result = counts(
        json!({
            "lead": {"project_id": "work"},
            "extra": {"project_id": "work"},
            "hidden": {"project_id": "work", "archived": true},
            "gone": {"project_id": "work", "deleted": true},
            "other": {"project_id": "elsewhere"}
        }),
        json!({"id": "work", "mainThreadId": "t3:lead", "threads": [
            {"id": "a", "thread_id": "t3:lead"},
            {"id": "b", "thread_id": " t3:lead "},
            {"id": "c", "thread_id": "one"},
            {"id": "one"},
            {"id": "old"},
            {"id": "two", "thread_id": "manual-only"},
            {"id": "manual-only"},
            {"id": "archived", "archived": true},
            {"id": "deleted", "deleted": true}
        ]}),
    );
    assert_eq!(result.daemon_threads, 3);
    assert_eq!(result.threads, 6);
    assert_eq!(result.t3_thread_ids, ["t3:extra", "t3:lead"]);
    assert_eq!(result.inactive_thread_ids, ["archived", "deleted", "old"]);
}

#[test]
fn archived_lead_is_hidden_but_releasing_an_active_lead_keeps_manual_membership() {
    let mut row = json!({"id": "work", "orchestrator_thread_id": "t3:lead",
        "threads": [{"id": "manual", "thread_id": "t3:lead"}]});
    let archived = counts(
        json!({"lead": {"project_id": "work", "archived": true}}),
        row.clone(),
    );
    assert_eq!(archived.threads, 3);
    assert_eq!(archived.inactive_thread_ids, ["t3:lead"]);
    row["orchestrator_thread_id"] = Value::Null;
    let released = counts(json!({"lead": {"original_title": "Saved"}}), row);
    assert_eq!(released.threads, 4);
    assert_eq!(released.t3_thread_ids, ["t3:lead"]);
}

#[test]
fn manual_only_t3_links_respect_local_archives_without_a_bridge_page() {
    let temp = TempDir::new("manual-t3-counts");
    let svc = SessionService::new(
        ThreadStore::open(temp.path()).unwrap(),
        std::sync::Arc::new(crate::runner::StubAgentRunner::new()),
    );
    std::fs::write(
        temp.path().join("t3-thread-links.json"),
        br#"{"past":{"archived":true},"gone":{"deleted":true},"kept":{"pinned":true}}"#,
    )
    .unwrap();
    let rows = [json!({"id":"work", "threads":[
        {"id":"m1","thread_id":"t3:past"},
        {"id":"m2","thread_id":"t3:gone"},
        {"id":"m3","thread_id":"t3:kept"},
        {"id":"m4","thread_id":"t3:remote"}
    ]})];
    let result = compute(temp.path(), &rows, Some(&svc));
    assert_eq!(result["work"].threads, 2);
    assert_eq!(result["work"].t3_thread_ids, ["t3:kept", "t3:remote"]);
    assert_eq!(result["work"].inactive_thread_ids, ["t3:gone", "t3:past"]);
}
