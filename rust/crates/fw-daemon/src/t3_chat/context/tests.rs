use super::*;
use crate::storage::tests::TempDir;

fn setup() -> (TempDir, Connection, Mutex<ThreadStore>) {
    let dir = TempDir::new("t3-context");
    let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
    db.execute_batch("
        CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, deleted_at, archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,archived_at,deleted_at);
        INSERT INTO orchestration_v2_projection_threads VALUES('mcp:1','p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_runs(thread_id,status,completed_at,run_id);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        INSERT INTO orchestration_v2_projection_messages VALUES
        ('m1','mcp:1','assistant',1,json_object('text','stale reply')),
        ('m2','mcp:1','assistant',2,json_object('text','recent work'));
    ").unwrap();
    let store = Mutex::new(ThreadStore::open(dir.path()).unwrap());
    (dir, db, store)
}

fn response(action: ThreadContextAction) -> ThreadContextResponse {
    ThreadContextResponse {
        schema_version: 1,
        thread_key: "t3:mcp:1".into(),
        action,
        bookmark_sha256: None,
        run_id: None,
    }
}

fn started() -> Value {
    json!({"threadId":"mcp:1","messageId":"m:3","runId":"r:1","delivery":"started","status":"running"})
}

#[test]
fn context_actions_t3_send_fresh_turns_with_and_without_verified_handoff() {
    let (dir, _db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    for action in [
        ThreadContextAction::ClearAndRestore,
        ThreadContextAction::ClearContext,
    ] {
        let mut result = response(action);
        let restore = action == ThreadContextAction::ClearAndRestore;
        let sent = start_with(
            dir.path(),
            &threads,
            &key,
            &mut result,
            Utc::now(),
            |args, check| {
                assert!(check(true));
                assert_eq!(args["threadId"], "mcp:1");
                assert_eq!(args["freshContext"], true);
                assert_eq!(args["mode"], "auto");
                let message = args["message"].as_str().unwrap();
                assert!(!message.contains("stale reply"));
                assert_eq!(message.contains("recent work"), restore);
                let verified = threads
                    .lock()
                    .unwrap()
                    .load_bookmark(&key)
                    .unwrap()
                    .unwrap();
                assert_eq!(message.contains(&verified.prompt_context()), restore);
                Ok(started())
            },
        );
        if let Err(response) = sent {
            panic!(
                "{action:?} failed: {}",
                String::from_utf8_lossy(&response.body)
            );
        }
        assert_eq!(result.run_id.as_deref(), Some("r:1"));
        assert_eq!(result.bookmark_sha256.is_some(), restore);
        let store = threads.lock().unwrap();
        let (profile, saved) = store.load_bookmark_with_profile(&key).unwrap();
        let saved = saved.unwrap();
        assert_eq!(profile.runtime.generation, if restore { 1 } else { 2 });
        assert_eq!(saved.bookmark.generation, profile.runtime.generation);
        assert!(
            !crate::threads::bookmark::bookmark_restore_state(&profile, Some(&saved)).needs_restore
        );
        if restore {
            assert_eq!(profile.runtime.last_restore_sha, result.bookmark_sha256);
        } else {
            assert_eq!(saved.bookmark.summary, ThreadRecord::reset_marker());
        }
    }
}

#[test]
fn context_actions_t3_validate_the_reply_before_publishing_a_bookmark() {
    let (dir, db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    for (payload, code) in [
        (
            json!({"text": "partial", "streaming": true}),
            "no_handoff_source",
        ),
        (json!({"text": {"value":"nested"}}), "no_handoff_source"),
        (
            json!({"text":"working", "finishReason":"tool_calls"}),
            "no_handoff_source",
        ),
        (
            json!({"text":"working", "toolCalls":[{"id":"a"}]}),
            "no_handoff_source",
        ),
        (
            json!({"text":"working", "tool_calls":[{"status":"running"}]}),
            "no_handoff_source",
        ),
        (
            json!({"text": "Training embeddings"}),
            "claude_ml_context_excluded",
        ),
    ] {
        db.execute(
            "UPDATE orchestration_v2_projection_messages SET payload_json=?1 WHERE message_id='m2'",
            [payload.to_string()],
        )
        .unwrap();
        let mut result = response(ThreadContextAction::ClearAndRestore);
        let err = start_with(
            dir.path(),
            &threads,
            &key,
            &mut result,
            Utc::now(),
            |_, _| panic!("ineligible source"),
        )
        .unwrap_err();
        assert_eq!(
            serde_json::from_slice::<Value>(&err.body).unwrap()["error"]["code"],
            code
        );
        assert!(
            threads
                .lock()
                .unwrap()
                .load_bookmark(&key)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn context_actions_t3_refuse_busy_archived_missing_and_races() {
    let (dir, db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let mut result = response(ThreadContextAction::ClearContext);
    let busy = "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','waiting',NULL,'r:2')";
    let race = start_with(
        dir.path(),
        &threads,
        &key,
        &mut result,
        Utc::now(),
        |_, check| {
            db.execute_batch(busy).unwrap();
            assert!(!check(true));
            Err(DeliveryError::NotSendable)
        },
    );
    assert_eq!(race.unwrap_err().status, 409);
    for (sql, status) in [
        ("", 409),
        (
            "DELETE FROM orchestration_v2_projection_runs; UPDATE orchestration_v2_projection_threads SET archived_at=1",
            409,
        ),
        ("DELETE FROM orchestration_v2_projection_threads", 404),
    ] {
        db.execute_batch(sql).unwrap();
        let sent = start_with(
            dir.path(),
            &threads,
            &key,
            &mut result,
            Utc::now(),
            |_, _| panic!("ineligible thread"),
        );
        assert_eq!(sent.unwrap_err().status, status);
    }
    assert!(result.run_id.is_none());
}

#[test]
fn context_actions_t3_never_confirm_rejected_or_ambiguous_restores() {
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    for (field, value) in [
        ("delivery", json!("queued")),
        ("status", json!("failed")),
        ("threadId", json!("other")),
        ("accepted", json!(false)),
        ("freshContext", json!(false)),
    ] {
        let (dir, _db, threads) = setup();
        let mut result = response(ThreadContextAction::ClearAndRestore);
        let sent = start_with(
            dir.path(),
            &threads,
            &key,
            &mut result,
            Utc::now(),
            |_, _| {
                let mut data = started();
                data[field] = value;
                Ok(data)
            },
        );
        let failure = sent.unwrap_err();
        assert_eq!(failure.status, if field == "delivery" { 409 } else { 502 });
        assert!(result.run_id.is_none());
        assert!(
            threads
                .lock()
                .unwrap()
                .thread_profile(&key)
                .unwrap()
                .runtime
                .last_restore_sha
                .is_none()
        );
    }
}

#[test]
fn context_actions_t3_rejected_submission_preserves_prior_files_and_receipts() {
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    let (dir, db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let now = Utc::now();
    let store = threads.lock().unwrap().clone();
    let request: ThreadBookmarkSaveRequest =
        serde_json::from_value(json!({"summary":"original"})).unwrap();
    let notes = TempDir::new("t3-context-notes");
    let mirror = notes.path().join("notes.md");
    let patch =
        serde_json::from_value(json!({"overrides":{"custom_bookmark_md_path":mirror}})).unwrap();
    store.patch_thread_profile(&key, patch, now).unwrap();
    let prior = store.save_bookmark(&key, request.into(), now).unwrap();
    let prior_mirror = std::fs::read(&mirror).unwrap();
    let old = store.thread_profile(&key).unwrap();
    for failure in [
        DeliveryError::NotSendable,
        DeliveryError::RuntimeChanged,
        DeliveryError::Unavailable,
        DeliveryError::Runtime,
        DeliveryError::Interaction,
        DeliveryError::Stopped,
    ] {
        let mut result = response(ThreadContextAction::ClearAndRestore);
        let refused = start_with(dir.path(), &threads, &key, &mut result, now, |_, check| {
            assert_ne!(store.load_bookmark(&key).unwrap().unwrap(), prior);
            if failure == DeliveryError::NotSendable {
                db.execute_batch("UPDATE orchestration_v2_projection_messages SET created_at=3 WHERE message_id='m1'").unwrap();
                assert!(!check(true));
            }
            Err(failure)
        });
        assert!(refused.is_err());
        assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), prior);
        assert_eq!(std::fs::read(&mirror).unwrap(), prior_mirror);
        let profile = store.thread_profile(&key).unwrap();
        assert_eq!(profile.runtime, old.runtime);
        assert_eq!(profile.revision, old.revision);
        assert_eq!(result.bookmark_sha256, None);
    }
    let mut result = response(ThreadContextAction::ClearAndRestore);
    let lost = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
        Err(DeliveryError::Unconfirmed)
    });
    assert_eq!(lost.unwrap_err().status, 502);
    let (profile, latest) = store.load_bookmark_with_profile(&key).unwrap();
    let saved = latest.unwrap();
    assert_ne!(saved, prior);
    assert_eq!(
        profile.runtime.last_bookmark_sha,
        Some(saved.bookmark.content_sha256)
    );
    assert!(profile.runtime.last_restore_sha.is_none());
}

#[test]
fn context_actions_t3_reconcile_only_the_queued_run_after_reopening() {
    for action in [
        ThreadContextAction::ClearAndRestore,
        ThreadContextAction::ClearContext,
    ] {
        let (dir, db, threads) = setup();
        let key = ThreadKey::parse("t3:mcp:1").unwrap();
        let now = Utc::now();
        let mut result = response(action);
        let queued = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
            let mut data = started();
            data["status"] = json!("queued");
            Ok(data)
        });
        assert_eq!(queued.unwrap_err().status, 409);
        let reopened = ThreadStore::open(dir.path()).unwrap();
        let profile = reopened.thread_profile(&key).unwrap();
        assert_eq!(profile.pending_t3_context.unwrap().run_id, "r:1");
        assert!(profile.runtime.last_clear.is_none());
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES('other','completed',1,'r:1')",
        )
        .unwrap();
        assert_eq!(
            reconcile(dir.path(), "mcp:1", &reopened, &key, now)
                .unwrap_err()
                .status,
            409
        );
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','completed',1,'r:1')",
        )
        .unwrap();
        reconcile(dir.path(), "mcp:1", &reopened, &key, now).unwrap();
        let profile = reopened.thread_profile(&key).unwrap();
        assert!(profile.pending_t3_context.is_none());
        assert_eq!(profile.runtime.generation, 1);
        assert_eq!(
            profile.runtime.last_restore_sha.is_some(),
            action == ThreadContextAction::ClearAndRestore
        );
    }
}

#[test]
fn context_actions_t3_queued_receipts_preserve_newer_manual_bookmarks() {
    use crate::threads::bookmark::{ThreadBookmarkSaveRequest, bookmark_restore_state};
    for action in [
        ThreadContextAction::ClearAndRestore,
        ThreadContextAction::ClearContext,
    ] {
        let (dir, db, threads) = setup();
        let key = ThreadKey::parse("t3:mcp:1").unwrap();
        let now = Utc::now();
        let store = threads.lock().unwrap().clone();
        let save = |text| {
            let input: ThreadBookmarkSaveRequest =
                serde_json::from_value(json!({"summary":text})).unwrap();
            store.save_bookmark(&key, input.into(), now).unwrap()
        };
        save("original");
        let mut result = response(action);
        let queued = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
            let mut data = started();
            data["delivery"] = json!("queued");
            Ok(data)
        });
        assert_eq!(queued.unwrap_err().status, 409);
        let newer = save("manual notes");
        let before = store.thread_profile(&key).unwrap();
        let reopened = ThreadStore::open(dir.path()).unwrap();
        assert_eq!(
            reconcile(dir.path(), "mcp:1", &reopened, &key, now)
                .unwrap_err()
                .status,
            409
        );
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','completed',1,'r:1')",
        )
        .unwrap();
        reconcile(dir.path(), "mcp:1", &reopened, &key, now).unwrap();
        let (profile, current) = reopened.load_bookmark_with_profile(&key).unwrap();
        assert!(profile.pending_t3_context.is_none());
        assert_eq!(profile.runtime, before.runtime);
        assert!(bookmark_restore_state(&profile, current.as_ref()).needs_restore);
        assert_eq!(current.unwrap(), newer);
        // A subsequent action gets past reconciliation and reaches transport.
        let attempt = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
            Err(DeliveryError::Unavailable)
        });
        assert_eq!(attempt.unwrap_err().status, 503);
        assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), newer);
    }
}

#[test]
fn context_actions_t3_clean_receipt_cannot_overwrite_a_save_during_dispatch() {
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    let (dir, _db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let now = Utc::now();
    let store = threads.lock().unwrap().clone();
    let mut result = response(ThreadContextAction::ClearContext);
    let err = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
        let input: ThreadBookmarkSaveRequest =
            serde_json::from_value(json!({"summary":"saved during dispatch"})).unwrap();
        store.save_bookmark(&key, input.into(), now).unwrap();
        Ok(started())
    })
    .unwrap_err();
    assert_eq!(err.status, 502);
    let (profile, current) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.runtime.last_clear.is_none());
    assert_eq!(current.unwrap().bookmark.summary, "saved during dispatch");
}

#[test]
fn context_actions_t3_large_utf8_reply_empty_context_and_estop() {
    let (dir, db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let now = Utc::now();
    let text = "界".repeat(MAX_MESSAGE_CONTENT_BYTES / 3 + 64);
    db.execute("UPDATE orchestration_v2_projection_messages SET payload_json=json_object('text', ?1) WHERE message_id='m2'", [&text]).unwrap();
    let excerpt = source(dir.path(), "mcp:1", true).unwrap().1;
    assert!(text.starts_with(&excerpt));
    assert_eq!(excerpt.len(), MAX_MESSAGE_CONTENT_BYTES / 3 * 3);
    let mut result = response(ThreadContextAction::ClearAndRestore);
    start_with(dir.path(), &threads, &key, &mut result, now, |args, _| {
        assert!(args["message"].as_str().unwrap().contains("界"));
        Ok(started())
    })
    .unwrap();
    db.execute_batch("DELETE FROM orchestration_v2_projection_messages")
        .unwrap();
    let mut clean = response(ThreadContextAction::ClearContext);
    for (status, code) in [(409, "context_already_empty"), (503, "estop_active")] {
        if status == 503 {
            crate::estop::engage(dir.path(), None, now).unwrap();
        }
        let failure = start_with(dir.path(), &threads, &key, &mut clean, now, |_, _| {
            panic!("ineligible thread")
        })
        .unwrap_err();
        assert_eq!(failure.status, status);
        assert_eq!(
            serde_json::from_slice::<Value>(&failure.body).unwrap()["error"]["code"],
            code
        );
    }
}
