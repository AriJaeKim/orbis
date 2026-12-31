use super::*;

#[test]
fn automatic_thread_provider_is_not_a_delegate_target() {
    use crate::threads::validation::{validate_provider_name, validate_thread_provider_name};
    assert_eq!(validate_thread_provider_name("Auto").unwrap(), "auto");
    assert!(validate_provider_name("auto").is_err());
}

#[test]
fn validate_project_id_accepts_valid_and_rejects_traversal_empty_oversized() {
    let max_id = "p".repeat(MAX_PROJECT_ID_LEN);
    for ok in [
        "a",
        "0",
        "fleet-watch",
        "alpha.app",
        "proj_01-alpha.v2",
        max_id.as_str(),
    ] {
        assert!(validate_project_id(ok).is_ok(), "expected ok for {ok}");
    }
    let too_long = "p".repeat(MAX_PROJECT_ID_LEN + 1);
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "a..b",
        "a/b",
        "a\\b",
        "space here",
        "colon:stream",
        "null\0byte",
        "CON",
        "nul.txt",
        "Com1",
        "LPT9",
        &too_long,
    ] {
        assert!(
            matches!(validate_project_id(bad), Err(StoreError::InvalidInput(_))),
            "expected reject for {bad:?}"
        );
    }
}

#[test]
fn canonical_project_thread_id_is_deterministic_valid_and_collision_free() {
    let clean = canonical_project_thread_id("fleet-watch").unwrap();
    assert_eq!(clean, "proj_fleet-watch");
    assert_eq!(clean, canonical_project_thread_id("fleet-watch").unwrap());
    assert!(validate_id(&clean).is_ok());

    let dotted = canonical_project_thread_id("foo.bar").unwrap();
    let underscored = canonical_project_thread_id("foo_bar").unwrap();
    assert_ne!(dotted, underscored);
    assert!(validate_id(&dotted).is_ok());
    assert!(validate_id(&underscored).is_ok());

    let long_a = format!("{}a", "x".repeat(MAX_PROJECT_ID_LEN - 1));
    let long_b = format!("{}b", "x".repeat(MAX_PROJECT_ID_LEN - 1));
    let id_a = canonical_project_thread_id(&long_a).unwrap();
    let id_b = canonical_project_thread_id(&long_b).unwrap();
    assert_ne!(id_a, id_b);
    assert!(id_a.len() <= MAX_ID_LEN);
    assert!(id_b.len() <= MAX_ID_LEN);
    assert!(validate_id(&id_a).is_ok());
    assert!(validate_id(&id_b).is_ok());
}

#[test]
fn legacy_thread_without_project_id_deserializes_backward_compatibly() {
    let root = temp_root("fw-threads-legacy-no-project-id");
    let store = ThreadStore::open(&root).unwrap();
    let legacy_json = serde_json::json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "thread": {
            "id": "thr_legacy_compat",
            "title": "Pre-project thread",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "created_at": "2026-12-06T10:00:00Z",
            "updated_at": "2026-12-06T10:00:00Z",
            "messages": [{
                "id": "msg_legacy_1",
                "role": "assistant",
                "content": "legacy message",
                "created_at": "2026-12-06T10:00:00Z"
            }]
        }
    });
    fs::write(
        store.threads_dir().join("thr_legacy_compat.json"),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let loaded = store.get_thread("thr_legacy_compat").unwrap();
    assert_eq!(loaded.id, "thr_legacy_compat");
    assert_eq!(loaded.project_id, None);
    assert_eq!(loaded.role, None);
    assert_eq!(loaded.messages.len(), 1);
    assert_eq!(loaded.messages[0].kind, None);
    assert_eq!(loaded.messages[0].metadata, None);

    // Corrupt project_id on disk fails closed.
    let corrupt_json = serde_json::json!({
        "schema_version": STORE_SCHEMA_VERSION,
        "thread": {
            "id": "thr_bad_proj",
            "title": "Bad Project",
            "provider": "claude",
            "model": "claude-opus-4-6",
            "created_at": "2026-12-06T10:00:00Z",
            "updated_at": "2026-12-06T10:00:00Z",
            "messages": [],
            "project_id": "../escape"
        }
    });
    fs::write(
        store.threads_dir().join("thr_bad_proj.json"),
        serde_json::to_vec(&corrupt_json).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        store.get_thread("thr_bad_proj"),
        Err(StoreError::Corrupt(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ensure_project_thread_is_idempotent_and_uses_main_orchestrator() {
    let root = temp_root("fw-threads-ensure-project");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:05:00Z");

    let created = store
        .ensure_project_thread_at("fleet-watch", Some("Fleet Watch Feed"), t1)
        .unwrap();
    assert_eq!(created.id, "proj_fleet-watch");
    assert_eq!(created.title, "Fleet Watch Feed");
    assert_eq!(created.provider, MAIN_ORCHESTRATOR_PROVIDER);
    assert_eq!(created.role.as_deref(), Some(PROJECT_FEED_ROLE));
    assert_eq!(created.project_id.as_deref(), Some("fleet-watch"));
    assert!(created.messages.is_empty());

    // Second call is idempotent and returns the same canonical thread unchanged.
    let again = store
        .ensure_project_thread_at("fleet-watch", Some("Ignored New Title"), t2)
        .unwrap();
    assert_eq!(again, created);

    // Dotted project IDs work and persist across reopen.
    let dotted = store
        .ensure_project_thread_at("alpha.app", None, t2)
        .unwrap();
    assert_eq!(dotted.project_id.as_deref(), Some("alpha.app"));
    assert_eq!(dotted.title, "Project: alpha.app");
    assert_eq!(dotted.role.as_deref(), Some(PROJECT_FEED_ROLE));

    let reopened = ThreadStore::open(&root).unwrap();
    assert_eq!(reopened.list_threads().unwrap().len(), 3);
    assert_eq!(reopened.get_thread(&created.id).unwrap(), created);
    assert_eq!(reopened.get_thread(&dotted.id).unwrap(), dotted);

    // Invalid project_id is rejected.
    assert!(matches!(
        reopened.ensure_project_thread("../bad", None),
        Err(StoreError::InvalidInput(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn append_project_output_atomically_creates_and_appends() {
    let root = temp_root("fw-threads-append-project-output");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:05:00Z");

    let (m1, thread1) = store
        .append_project_output_at(
            "fleet-watch",
            "status",
            "Wave 1 gate passed",
            Some(serde_json::json!({"pr": 1383, "pass": true})),
            t1,
        )
        .unwrap();
    assert_eq!(thread1.id, "proj_fleet-watch");
    assert_eq!(thread1.provider, MAIN_ORCHESTRATOR_PROVIDER);
    assert_eq!(thread1.role.as_deref(), Some(PROJECT_FEED_ROLE));
    assert_eq!(thread1.project_id.as_deref(), Some("fleet-watch"));
    assert_eq!(thread1.messages.len(), 1);
    assert_eq!(m1.role, "assistant");
    assert_eq!(m1.kind.as_deref(), Some("status"));
    assert_eq!(
        m1.metadata,
        Some(serde_json::json!({"pr": 1383, "pass": true}))
    );

    let (m2, thread2) = store
        .append_project_output_at("fleet-watch", "result", "Merged cleanly", None, t2)
        .unwrap();
    assert_eq!(thread2.id, thread1.id);
    assert_eq!(thread2.messages.len(), 2);
    assert_eq!(thread2.updated_at, t2.to_rfc3339());
    assert_eq!(m2.kind.as_deref(), Some("result"));
    assert_eq!(m2.metadata, None);

    // Persists across reopen without creating duplicate threads.
    let reopened = ThreadStore::open(&root).unwrap();
    let loaded = reopened.get_thread("proj_fleet-watch").unwrap();
    assert_eq!(loaded.messages, vec![m1, m2]);
    assert_eq!(reopened.list_by_project("fleet-watch", None).unwrap().len(), 1);

    // Validation rejects bad inputs.
    assert!(matches!(
        reopened.append_project_output("../bad", "status", "x", None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        reopened.append_project_output("fleet-watch", "bad kind!", "x", None),
        Err(StoreError::InvalidInput(_))
    ));
    assert!(matches!(
        reopened.append_project_output("fleet-watch", "status", "", None),
        Err(StoreError::InvalidInput(_))
    ));
    let huge_meta = serde_json::json!({"blob": "x".repeat(MAX_MESSAGE_METADATA_BYTES + 64)});
    assert!(matches!(
        reopened.append_project_output("fleet-watch", "status", "ok", Some(huge_meta)),
        Err(StoreError::InvalidInput(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn list_by_project_isolates_multiple_projects_and_respects_limit() {
    let root = temp_root("fw-threads-list-by-project");
    let store = ThreadStore::open(&root).unwrap();
    let t1 = fixed_time("2026-12-06T10:00:00Z");
    let t2 = fixed_time("2026-12-06T10:05:00Z");
    let t3 = fixed_time("2026-12-06T10:10:00Z");
    let t4 = fixed_time("2026-12-06T10:15:00Z");

    // Unscoped thread (project_id: None)
    store
        .create_thread(
            CreateThreadRequest {
                id: Some("thr_unscoped".into()),
                title: "General".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            t1,
        )
        .unwrap();

    // Project A: canonical feed + manual thread
    store
        .ensure_project_thread_at("proj-a", Some("Proj A Feed"), t2)
        .unwrap();
    store
        .create_thread(
            CreateThreadRequest {
                id: Some("thr_a_extra".into()),
                title: "Proj A Deep Dive".into(),
                provider: "codex".into(),
                model: "gpt-5.3-codex".into(),
                project_id: Some("proj-a".into()),
            },
            t4,
        )
        .unwrap();

    // Project B: canonical feed via append_project_output
    store
        .append_project_output_at("proj-b", "update", "Proj B update", None, t3)
        .unwrap();

    let proj_a = store.list_by_project("proj-a", None).unwrap();
    let proj_a_ids: Vec<&str> = proj_a.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(proj_a_ids, vec!["thr_a_extra", "proj_proj-a"]);

    let proj_a_limited = store.list_by_project("proj-a", Some(1)).unwrap();
    assert_eq!(proj_a_limited.len(), 1);
    assert_eq!(proj_a_limited[0].id, "thr_a_extra");

    let proj_b = store.list_by_project("proj-b", None).unwrap();
    assert_eq!(proj_b.len(), 1);
    assert_eq!(proj_b[0].id, "proj_proj-b");
    assert_eq!(proj_b[0].project_id.as_deref(), Some("proj-b"));

    assert!(store.list_by_project("proj-none", None).unwrap().is_empty());
    assert!(matches!(
        store.list_by_project("../bad", None),
        Err(StoreError::InvalidInput(_))
    ));

    let _ = fs::remove_dir_all(&root);
}
