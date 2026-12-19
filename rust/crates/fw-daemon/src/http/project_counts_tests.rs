use super::*;
use crate::storage::tests::TempDir;
use serde_json::json;

fn native(id: &str, archived: bool) -> ThreadMetadata {
    ThreadMetadata {
        id: id.into(),
        title: id.into(),
        project_id: Some("work".into()),
        archived,
        ..ThreadMetadata::default()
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
        &[row],
        Some(&threads),
        read_t3_inventory(temp.path(), true).as_ref(),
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

#[test]
fn all_projects_and_manual_links_use_one_inventory_until_the_next_request() {
    let temp = TempDir::new("project-counts-snapshot");
    let store = Mutex::new(ThreadStore::open(temp.path()).unwrap());
    let path = temp.path().join("t3-thread-links.json");
    let mut links = json!({"old": {"archived": true}, "bad/id": {"project_id": "p0"}});
    let rows: Vec<_> = (0..128)
        .map(|i| {
            let project = format!("p{i}");
            links[format!("legacy{i}")] = json!({"project_id": project});
            links[format!("lead{i}")] = json!({"project_id": project});
            json!({
                "id": project, "mainThreadId": format!("t3:lead{i}"),
                "threads": [{"id": "t3:old"}, {"thread_id": format!("t3:legacy{i}")}]
            })
        })
        .collect();
    std::fs::write(&path, serde_json::to_vec(&links).unwrap()).unwrap();
    let counts = compute_with_lock_and_reader(temp.path(), Some(&store), &rows, || {
        // Any matcher reopening the file will lose its lead and the archive flag.
        std::fs::write(&path, b"{}").unwrap();
        Ok(vec![])
    });
    assert_eq!(counts.len(), rows.len());
    for i in 0..rows.len() {
        let result = &counts[&format!("p{i}")];
        assert_eq!(result.threads, 2);
        assert_eq!(
            result.t3_thread_ids,
            [format!("t3:lead{i}"), format!("t3:legacy{i}")]
        );
        assert_eq!(result.inactive_thread_ids, ["t3:old"]);
    }
    let refreshed = compute_with_lock_and_reader(temp.path(), Some(&store), &rows, || Ok(vec![]));
    assert_eq!(refreshed["p0"].t3_thread_ids, ["t3:legacy0", "t3:old"]);
    assert_eq!(refreshed["p0"].inactive_thread_ids, ["t3:lead0"]);
}

#[test]
fn unreadable_inventory_does_not_disprove_a_manually_linked_lead() {
    let temp = TempDir::new("project-counts-unreadable");
    let svc = SessionService::without_runner(ThreadStore::open(temp.path()).unwrap());
    let rows = [json!({
        "id": "work", "orchestrator_thread_id": "t3:lead",
        "threads": [{"thread_id": "t3:lead"}, {"id": "t3:manual"}, {"id": "old", "deleted": true}]
    })];
    let missing = compute(temp.path(), &rows, Some(&svc));
    assert_eq!(missing["work"].t3_thread_ids, ["t3:manual"]);
    assert_eq!(missing["work"].inactive_thread_ids, ["old", "t3:lead"]);

    std::fs::write(temp.path().join("t3-thread-links.json"), b"{").unwrap();
    let corrupt = compute(temp.path(), &rows, Some(&svc));
    assert_eq!(corrupt["work"].t3_thread_ids, ["t3:lead", "t3:manual"]);
    assert_eq!(corrupt["work"].inactive_thread_ids, ["old"]);
}
