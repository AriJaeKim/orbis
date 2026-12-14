use super::*;
use crate::storage::tests::{RedirectFixture, temp_root};
use std::fs;

fn make_req(project_id: &str, prompt: &str) -> CreateFeatureRequest {
    CreateFeatureRequest {
        id: None,
        project_id: project_id.into(),
        prompt: prompt.into(),
        status: None,
        priority: None,
        source: Some("ad_hoc".into()),
        target_thread_id: None,
        depends_on: Vec::new(),
    }
}

#[test]
fn crud_filtering_counts_and_persistence_roundtrip() {
    let dir = temp_root("fw-fr-store");
    let store = FeatureRequestStore::new(&dir);

    // Missing file reads as empty without creating feature-requests.json.
    let initial = store.list(None, None).unwrap();
    assert!(initial.items.is_empty());
    assert_eq!(initial.counts, FeatureRequestCounts::default());
    assert!(!store.path().exists());

    let r1 = store
        .create(make_req("proj-alpha", "Add dark mode toggle"), 1000)
        .unwrap();
    assert!(r1.id.starts_with("fr_"));
    assert_eq!(r1.status, FeatureRequestStatus::Queued);
    assert_eq!(r1.priority, FeatureRequestPriority::Normal);
    assert_eq!(r1.created_at_ms, 1000);
    assert_eq!(r1.updated_at_ms, 1000);

    let mut req2 = make_req("proj-alpha", "Export CSV metrics");
    req2.priority = Some(FeatureRequestPriority::High);
    let r2 = store.create(req2, 2000).unwrap();

    let r3 = store
        .create(make_req("proj-beta", "Fix footer alignment"), 3000)
        .unwrap();

    // Update r2 -> Triaged + target_thread_id.
    let r2_updated = store
        .update(
            &r2.id,
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Triaged),
                priority: Some(FeatureRequestPriority::Low),
                prompt: Some("Export CSV and JSON metrics".into()),
                target_thread_id: Some(Some("thr_123".into())),
                depends_on: None,
            },
            4000,
        )
        .unwrap();
    assert_eq!(r2_updated.status, FeatureRequestStatus::Triaged);
    assert_eq!(r2_updated.priority, FeatureRequestPriority::Low);
    assert_eq!(r2_updated.prompt, "Export CSV and JSON metrics");
    assert_eq!(r2_updated.target_thread_id.as_deref(), Some("thr_123"));
    assert_eq!(r2_updated.created_at_ms, 2000);
    assert_eq!(r2_updated.updated_at_ms, 4000);

    // Clear target_thread_id back to None.
    let r2_cleared = store
        .update(
            &r2.id,
            FeatureRequestPatch {
                target_thread_id: Some(None),
                ..FeatureRequestPatch::default()
            },
            5000,
        )
        .unwrap();
    assert_eq!(r2_cleared.target_thread_id, None);
    assert_eq!(r2_cleared.updated_at_ms, 5000);

    // Re-open fresh store instance from disk to verify atomic persistence roundtrip.
    let reopened = FeatureRequestStore::new(&dir);
    let alpha_all = reopened.list(Some("proj-alpha"), None).unwrap();
    assert_eq!(alpha_all.items.len(), 2);
    assert_eq!(
        alpha_all.counts,
        FeatureRequestCounts {
            total: 2,
            backlog: 0,
            queued: 1,
            triaged: 1,
            dispatched: 0,
            done: 0,
        }
    );

    let alpha_triaged = reopened
        .list(Some("proj-alpha"), Some(FeatureRequestStatus::Triaged))
        .unwrap();
    assert_eq!(alpha_triaged.items.len(), 1);
    assert_eq!(alpha_triaged.items[0].id, r2.id);
    assert_eq!(alpha_triaged.counts.total, 2);
    assert_eq!(alpha_triaged.counts.queued, 1);
    assert_eq!(alpha_triaged.counts.triaged, 1);

    let beta = reopened.list(Some("proj-beta"), None).unwrap();
    assert_eq!(beta.items.len(), 1);
    assert_eq!(beta.items[0].id, r3.id);

    // Delete r1.
    let removed = reopened.delete(&r1.id).unwrap();
    assert_eq!(removed.id, r1.id);
    assert!(matches!(
        reopened.delete(&r1.id),
        Err(FeatureRequestError::NotFound(_))
    ));
    assert!(matches!(
        reopened.update(
            &r1.id,
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Done),
                ..FeatureRequestPatch::default()
            },
            6000
        ),
        Err(FeatureRequestError::NotFound(_))
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_bounds_control_chars_duplicate_ids_and_capacity() {
    let dir = temp_root("fw-fr-bounds");
    let store = FeatureRequestStore::new(&dir);

    // Empty and oversized project_id.
    assert!(matches!(
        store.create(make_req("   ", "valid prompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));
    let long_proj = "p".repeat(MAX_PROJECT_ID_LEN + 1);
    assert!(matches!(
        store.create(make_req(&long_proj, "valid prompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Control characters in project_id, prompt, source, target_thread_id.
    assert!(matches!(
        store.create(make_req("proj\n1", "valid prompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));
    assert!(matches!(
        store.create(make_req("proj\x001", "valid prompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));
    assert!(matches!(
        store.create(make_req("proj-1", "bad\x00prompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));
    assert!(matches!(
        store.create(make_req("proj-1", "bad\x1b[31mprompt"), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));
    // Multi-line prompts with \n and \t are allowed.
    assert!(
        store
            .create(make_req("proj-1", "line 1\n\tline 2"), 1)
            .is_ok()
    );

    let mut bad_source = make_req("proj-1", "ok");
    bad_source.source = Some("bad\tsource".into());
    assert!(matches!(
        store.create(bad_source, 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    let mut bad_thread = make_req("proj-1", "ok");
    bad_thread.target_thread_id = Some("thr\x7f1".into());
    assert!(matches!(
        store.create(bad_thread, 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Oversized prompt (> 8 KiB).
    let long_prompt = "a".repeat(MAX_PROMPT_BYTES + 1);
    assert!(matches!(
        store.create(make_req("proj-1", &long_prompt), 1),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Exact max bounds succeed.
    let exact_proj = "p".repeat(MAX_PROJECT_ID_LEN);
    let exact_prompt = "a".repeat(MAX_PROMPT_BYTES);
    let mut custom = make_req(&exact_proj, &exact_prompt);
    custom.id = Some("fr_custom_1".into());
    assert!(store.create(custom.clone(), 2).is_ok());

    // Duplicate ID -> AlreadyExists.
    assert!(matches!(
        store.create(custom, 3),
        Err(FeatureRequestError::AlreadyExists(_))
    ));

    // Invalid IDs (reserved name, leading dash, slash).
    for bad_id in ["CON", "-bad", "a/b", ""] {
        let mut req = make_req("proj-1", "ok");
        req.id = Some(bad_id.into());
        assert!(matches!(
            store.create(req, 4),
            Err(FeatureRequestError::InvalidInput(_))
        ));
    }

    // Empty patch -> InvalidInput.
    assert!(matches!(
        store.update("fr_custom_1", FeatureRequestPatch::default(), 5),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Fill remaining capacity up to MAX_FEATURE_REQUESTS (already has 2 items).
    for i in 2..MAX_FEATURE_REQUESTS {
        let mut req = make_req("proj-cap", "cap item");
        req.id = Some(format!("cap_{i}"));
        store.create(req, i as i64).unwrap();
    }
    assert_eq!(
        store.list(None, None).unwrap().counts.total,
        MAX_FEATURE_REQUESTS
    );
    assert!(matches!(
        store.create(make_req("proj-cap", "overflow"), 999),
        Err(FeatureRequestError::CapacityExceeded)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_store_fails_closed_without_overwriting_and_rejects_redirects() {
    let dir = temp_root("fw-fr-corrupt");
    let store = FeatureRequestStore::new(&dir);
    let corrupt_bytes = b"{not valid json!!!";
    fs::write(store.path(), corrupt_bytes).unwrap();

    assert!(matches!(
        store.list(None, None),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert!(matches!(
        store.create(make_req("proj", "prompt"), 1),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert!(matches!(
        store.update(
            "fr_1",
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Done),
                ..FeatureRequestPatch::default()
            },
            2
        ),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert!(matches!(
        store.delete("fr_1"),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    // Corrupt file must never be overwritten.
    assert_eq!(fs::read(store.path()).unwrap(), corrupt_bytes);

    // Wrong schema_version also fails closed without overwriting.
    let wrong_schema = br#"{"schema_version":99,"items":[]}"#;
    fs::write(store.path(), wrong_schema).unwrap();
    assert!(matches!(
        store.list(None, None),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert_eq!(fs::read(store.path()).unwrap(), wrong_schema);

    // Redirected state directory fails closed.
    let fix = RedirectFixture::new("fw-fr-redirect");
    let redirected_store = FeatureRequestStore::new(&fix.link);
    assert!(matches!(
        redirected_store.list(None, None),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert!(matches!(
        redirected_store.create(make_req("proj", "prompt"), 1),
        Err(FeatureRequestError::StoreUnavailable(_))
    ));
    assert!(fs::read_dir(&fix.target).unwrap().next().is_none());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn depends_on_dag_enforces_acyclicity_and_ready_frontier_filtering() {
    let dir = temp_root("fw-fr-dag");
    let store = FeatureRequestStore::new(&dir);

    let a = store.create(make_req("proj-dag", "Step A"), 1000).unwrap();
    let mut req_b = make_req("proj-dag", "Step B depends on A");
    req_b.depends_on = vec![a.id.clone()];
    let b = store.create(req_b, 2000).unwrap();

    // Unknown dependency rejected.
    let mut bad_unknown = make_req("proj-dag", "Unknown dep");
    bad_unknown.depends_on = vec!["fr_nonexistent".into()];
    assert!(matches!(
        store.create(bad_unknown, 2500),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Self-dependency rejected on update.
    assert!(matches!(
        store.update(
            &a.id,
            FeatureRequestPatch {
                depends_on: Some(vec![a.id.clone()]),
                ..FeatureRequestPatch::default()
            },
            2600,
        ),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Cycle A -> B -> A rejected on update.
    assert!(matches!(
        store.update(
            &a.id,
            FeatureRequestPatch {
                depends_on: Some(vec![b.id.clone()]),
                ..FeatureRequestPatch::default()
            },
            2700,
        ),
        Err(FeatureRequestError::InvalidInput(_))
    ));

    // Ready frontier before A is Done contains only A (not B).
    let ready_before = store.list_ready(Some("proj-dag"), None).unwrap();
    assert_eq!(ready_before.items.len(), 1);
    assert_eq!(ready_before.items[0].id, a.id);

    // Once A is Done, ready frontier contains only B (not A).
    store
        .update(
            &a.id,
            FeatureRequestPatch {
                status: Some(FeatureRequestStatus::Done),
                ..FeatureRequestPatch::default()
            },
            3000,
        )
        .unwrap();
    let ready_after = store.list_ready(Some("proj-dag"), None).unwrap();
    assert_eq!(ready_after.items.len(), 1);
    assert_eq!(ready_after.items[0].id, b.id);

    let _ = fs::remove_dir_all(&dir);
}

mod backlog;
mod dispatch;
