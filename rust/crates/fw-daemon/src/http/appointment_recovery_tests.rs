use super::*;
use crate::{
    runner::StubAgentRunner,
    storage::tests::TempDir,
    threads::{NewThread, StoreError, ThreadStore},
};
use std::sync::Arc;

fn service(dir: &Path) -> SessionService {
    SessionService::new(
        ThreadStore::open(dir).unwrap(),
        Arc::new(StubAgentRunner::new()),
    )
}

fn native() -> NewThread {
    NewThread {
        id: Some("chat".into()),
        title: "Chat".into(),
        provider: "codex".into(),
        model: "auto".into(),
        project_id: None,
    }
}

fn rows(tid: &str, revision: u64) -> Vec<Value> {
    vec![json!({
        "id":"project","name":"Project","revision":revision,
        "orchestrator_thread_id":tid,"mainThreadId":tid,
        "threads":[{"id":"manual","thread_id":"chat"},{"id":"keep"}]
    })]
}

fn seed(dir: &Path) -> Vec<Value> {
    let rows = rows("t3:one", 1);
    save(&dir.join("projects.json"), &rows).unwrap();
    save(
        &dir.join(LINKS),
        &json!({
            "one":{"original_title":"One","project_id":"project","pinned":true},
            "two":{"original_title":"Two","archived":true,"title":"Local"},
            "other":{"original_title":"Other","project_id":"extra"}
        }),
    )
    .unwrap();
    rows
}

fn unchanged(dir: &Path) {
    let records = links(dir).unwrap();
    assert_eq!(records["one"]["project_id"], "project");
    assert_eq!(records["one"]["pinned"], true);
    assert_eq!(records["two"]["archived"], true);
    assert!(records["two"].get("project_id").is_none());
    assert_eq!(records["other"]["project_id"], "extra");
    assert!(!dir.join(APPOINTMENT).exists());
}

#[test]
fn rejected_appointment_switch_or_clear_leaves_both_owners_intact() {
    let temp = TempDir::new("t3-appointment-abort");
    let dir = temp.path();
    let svc = service(dir);
    svc.thread_store()
        .lock()
        .unwrap()
        .create_thread(native(), Utc::now())
        .unwrap();
    let existing = seed(dir);
    for target in [json!("t3:two"), json!("chat"), Value::Null] {
        let _lock = projects::lock_writer(dir).unwrap();
        let change = appoint(dir, None, &svc, &existing, 0, &target).unwrap();
        let mut next = existing.clone();
        next[0]["mainThreadId"] = target.clone();
        next[0]["orchestrator_thread_id"] = target;
        next[0]["revision"] = json!(2);
        let bytes = serde_json::to_vec(&next).unwrap();
        let result = commit_project(dir, &bytes, change, || {
            Err(std::io::Error::other("injected"))
        });
        assert_eq!(result.unwrap_err().status, 500);
        assert_eq!(
            projects::read_projects(&dir.join("projects.json")).unwrap(),
            existing
        );
        unchanged(dir);
    }
    let mut duplicate = existing;
    duplicate.push(json!({"id":"another","name":"Another","mainThreadId":"t3:two"}));
    assert!(appoint(dir, None, &svc, &duplicate, 0, &json!("t3:two")).is_err());
    unchanged(dir);
}

#[test]
fn interrupted_appointment_is_replayed_only_after_registry_replacement() {
    for committed in [false, true] {
        let temp = TempDir::new("t3-appointment-crash");
        let dir = temp.path();
        let svc = service(dir);
        let existing = seed(dir);
        let candidate = rows("t3:two", 2);
        let bytes = serde_json::to_vec(&candidate).unwrap();
        {
            let _lock = projects::lock_writer(dir).unwrap();
            let mut change = appoint(dir, None, &svc, &existing, 0, &json!("t3:two"))
                .unwrap()
                .unwrap();
            change.history = Some((
                "two".into(),
                json!({"id":"two","messages":[{"content":"new"}]}),
            ));
            stage(dir, Some(&bytes), change).unwrap();
            if committed {
                save(&dir.join("projects.json"), &candidate).unwrap();
            }
        }
        // First read after restart takes the writer lock only if recovery is needed.
        let records = links(dir).unwrap();
        if !committed {
            unchanged(dir);
            assert!(!snapshot(dir, "two").exists());
            continue;
        }
        assert!(records["one"].get("project_id").is_none());
        assert_eq!(records["two"]["archived"], false);
        assert_eq!(records["two"]["title"], "Local");
        assert_eq!(records["two"]["project_id"], "project");
        assert_eq!(
            saved_history(dir, "two").unwrap()["messages"][0]["content"],
            "new"
        );
        assert_eq!(links(dir).unwrap(), records);
        assert!(!dir.join(APPOINTMENT).exists());
    }
}

#[test]
fn committed_appointment_survives_a_post_replace_error_and_release_keeps_history() {
    let temp = TempDir::new("t3-appointment-sync");
    let dir = temp.path();
    let svc = service(dir);
    let existing = seed(dir);
    let candidate = rows("t3:two", 2);
    let bytes = serde_json::to_vec(&candidate).unwrap();
    let _lock = projects::lock_writer(dir).unwrap();
    let change = appoint(dir, None, &svc, &existing, 0, &json!("t3:two")).unwrap();
    let result = commit_project(dir, &bytes, change, || {
        save(&dir.join("projects.json"), &candidate).unwrap();
        Err(std::io::Error::other("late directory sync error"))
    });
    assert!(result.is_err());
    assert_eq!(project_thread_ids(dir, "project").unwrap(), ["t3:two"]);
    assert!(!dir.join(APPOINTMENT).exists());
    save(&snapshot(dir, "two"), &json!({"id":"two","messages":[]})).unwrap();
    forget_project(dir, "project").unwrap();
    assert!(project_thread_ids(dir, "project").unwrap().is_empty());
    assert_eq!(project_thread_ids(dir, "extra").unwrap(), ["t3:other"]);
    assert_eq!(links(dir).unwrap()["two"]["title"], "Local");
    assert!(snapshot(dir, "two").exists());
}

#[test]
fn unfinished_unlink_blocks_reuse_and_retry_after_restart_is_idempotent() {
    let temp = TempDir::new("native-unlink-crash");
    let dir = temp.path();
    let svc = service(dir);
    let existing = rows("chat", 7);
    save(&dir.join("projects.json"), &existing).unwrap();
    let store = ThreadStore::open(dir).unwrap();
    store
        .create_thread_with_user_message(native(), "previous", false, Utc::now())
        .unwrap();
    let result = delete_with(&svc, "chat", |_, _| {
        Err(std::io::Error::other("write failed"))
    });
    assert!(result.is_err());
    assert_eq!(
        projects::read_projects(&dir.join("projects.json")).unwrap(),
        existing
    );
    let store = ThreadStore::open(dir).unwrap();
    assert!(matches!(
        store.get_thread("chat"),
        Err(StoreError::NotFound(_))
    ));
    assert!(matches!(
        store.create_thread(native(), Utc::now()),
        Err(StoreError::AlreadyExists(_))
    ));
    let svc = service(dir);
    delete_native(&svc, "chat").unwrap();
    let rows = projects::read_projects(&dir.join("projects.json")).unwrap();
    assert_eq!(rows[0]["revision"], 8);
    assert_eq!(rows[0]["threads"], json!([{"id":"keep"}]));
    assert!(rows[0]["mainThreadId"].is_null());
    assert!(rows[0]["orchestrator_thread_id"].is_null());
    assert_eq!(delete_native(&svc, "chat").unwrap_err().status, 404);
    assert_eq!(
        projects::read_projects(&dir.join("projects.json")).unwrap(),
        rows
    );
    let fresh = store.create_thread(native(), Utc::now()).unwrap();
    assert!(fresh.messages.is_empty());
    assert!(fresh.project_id.is_none());
}

#[test]
fn dangling_native_reference_is_repairable_without_masking_random_missing_ids() {
    let temp = TempDir::new("legacy-unlink-crash");
    let dir = temp.path();
    let svc = service(dir);
    save(&dir.join("projects.json"), &rows("chat", 1)).unwrap();
    assert_eq!(delete_native(&svc, "missing").unwrap_err().status, 404);
    delete_native(&svc, "chat").unwrap();
    assert_eq!(
        projects::read_projects(&dir.join("projects.json")).unwrap()[0]["revision"],
        2
    );
}

#[test]
fn first_appointment_rejection_publishes_neither_link_nor_history() {
    let temp = TempDir::new("reject-first-appointment");
    let dir = temp.path();
    let _writer = projects::lock_writer(dir).unwrap();
    let before = json!([{"id":"project","name":"Project","revision":1}]);
    save(&dir.join("projects.json"), &before).unwrap();
    let change = Change {
        remove_history: None,
        image_data: None,
        records: Links::from([(
            "one".into(),
            json!({"original_title":"One","project_id":"project"}),
        )]),
        history: Some((
            "one".into(),
            json!({"id":"one","messages":[{"content":"new"}]}),
        )),
    };
    let bytes = serde_json::to_vec(&rows("t3:one", 2)).unwrap();
    let err = commit_project(dir, &bytes, Some(change), || {
        Err(std::io::Error::other("injected"))
    })
    .unwrap_err();
    assert_eq!(err.status, 500);
    assert_eq!(
        projects::read_projects(&dir.join("projects.json")).unwrap(),
        *before.as_array().unwrap()
    );
    assert!(!dir.join(APPOINTMENT).exists());
    assert!(!dir.join(LINKS).exists());
    assert!(!snapshot(dir, "one").exists());
}

#[test]
fn backfill_retains_the_legacy_appointment_and_saved_snapshot() {
    let temp = TempDir::new("legacy-appointment");
    let dir = temp.path();
    let svc = service(dir);
    let mut existing = seed(dir);
    existing[0]
        .as_object_mut()
        .unwrap()
        .remove("orchestrator_thread_id");
    save(&dir.join("projects.json"), &existing).unwrap();
    let saved = json!({"id":"one","messages":[{"content":"old"}]});
    save(&snapshot(dir, "one"), &saved).unwrap();
    for _ in 0..2 {
        let get = parse_head(b"GET /v1/projects HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
        let result = projects::respond(
            Resource::Projects,
            &get,
            Some(&DesignDocStore::new(dir)),
            Some(&svc),
            None,
            None,
            Utc::now(),
            None,
        );
        assert_eq!(result.status, 200);
        let rows = projects::read_projects(&dir.join("projects.json")).unwrap();
        assert_eq!(rows[0]["orchestrator_thread_id"], "t3:one");
        assert_eq!(rows[0]["mainThreadId"], "t3:one");
        assert_eq!(saved_history(dir, "one").unwrap(), saved);
        unchanged(dir);
    }
}

#[test]
fn manual_unlink_prefers_trimmed_thread_id_over_link_id() {
    let temp = TempDir::new("manual-unlink");
    let dir = temp.path();
    let mut existing = seed(dir);
    existing[0]["threads"] = json!([
        {"id":"chat","thread_id":"keep"}, {"id":"manual","thread_id":" chat "},
        {"id":" chat ","thread_id":" "}, {"id":"keep2"}
    ]);
    save(&dir.join("projects.json"), &existing).unwrap();
    let bytes = prepare_unlink(dir, "chat").unwrap().unwrap();
    let result: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        result[0]["threads"],
        json!([{"id":"chat","thread_id":"keep"}, {"id":"keep2"}])
    );
    assert_eq!(result[0]["revision"], 2);
}

#[test]
fn rejected_t3_unlink_preserves_appointment_and_snapshot() {
    let temp = TempDir::new("t3-delete-rejection");
    let dir = temp.path();
    let svc = service(dir);
    let mut existing = seed(dir);
    existing.push(json!({"id":"extra","name":"Extra","goal":"x".repeat(projects::LIMIT)}));
    save(&dir.join("projects.json"), &existing).unwrap();
    let saved = json!({"id":"one","messages":[{"content":"old"}]});
    save(&snapshot(dir, "one"), &saved).unwrap();
    let head =
        parse_head(b"DELETE /v1/threads/t3%3Aone HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();
    assert_eq!(external(&svc, None, &head, "one").status, 413);
    unchanged(dir);
    assert_eq!(saved_history(dir, "one").unwrap(), saved);
    assert_eq!(
        projects::read_projects(&dir.join("projects.json")).unwrap(),
        existing
    );
    existing.pop();
    save(&dir.join("projects.json"), &existing).unwrap();
    assert_eq!(external(&svc, None, &head, "one").status, 200);
    assert_eq!(links(dir).unwrap()["one"]["deleted"], true);
    assert!(!snapshot(dir, "one").exists());
    assert!(
        projects::read_projects(&dir.join("projects.json")).unwrap()[0]["mainThreadId"].is_null()
    );
}

#[test]
fn interrupted_t3_deletion_removes_only_committed_history() {
    for (linked, committed) in [(true, false), (true, true), (false, true)] {
        let temp = TempDir::new("t3-delete-replay");
        let dir = temp.path();
        if linked {
            seed(dir);
        }
        let saved = json!({"id":"one","messages":[{"content":"stored"}]});
        save(&snapshot(dir, "one"), &saved).unwrap();
        let other = json!({"id":"other","messages":[]});
        save(&snapshot(dir, "other"), &other).unwrap();
        {
            let _lock = projects::lock_writer(dir).unwrap();
            let bytes = prepare_unlink(dir, "t3:one").unwrap();
            assert_eq!(bytes.is_some(), linked);
            let mut records = links(dir).unwrap();
            records.insert("one".into(), json!({"deleted":true}));
            let change = Change { records, image_data: None, history: None, remove_history: Some("one".into()) };
            let pending = stage(dir, bytes.as_deref(), change).unwrap();
            if committed {
                if let Some(bytes) = bytes {
                    storage::atomic(&dir.join("projects.json"), &bytes, None).unwrap();
                }
                // Simulate power loss after unlink and tombstone but before removing data.
                save(&dir.join(LINKS), &pending.change.records).unwrap();
            }
        }
        for _ in 0..2 {
            let records = links(dir).unwrap();
            assert_eq!(records["one"]["deleted"] == true, committed);
            assert_eq!(snapshot(dir, "one").exists(), !committed);
            if !committed {
                assert_eq!(saved_history(dir, "one").unwrap(), saved);
            }
            assert_eq!(saved_history(dir, "other").unwrap(), other);
            assert_eq!(dir.join("projects.json").exists(), linked);
            assert!(!dir.join(APPOINTMENT).exists());
        }
    }
}

#[test]
fn removal_without_a_matching_tombstone_is_rejected_before_any_write() {
    let temp = TempDir::new("t3-delete-wrong-owner");
    let dir = temp.path();
    seed(dir);
    let saved = json!({"id":"one","messages":[{"content":"stored"}]});
    save(&snapshot(dir, "one"), &saved).unwrap();
    let change = Change {
        records: Links::from([("two".into(), json!({"deleted":true}))]),
        history: None,
        remove_history: Some("one".into()),
        image_data: None,
    };
    assert_eq!(change.apply(dir).unwrap_err().status, 500);
    unchanged(dir);
    assert_eq!(saved_history(dir, "one").unwrap(), saved);
}
