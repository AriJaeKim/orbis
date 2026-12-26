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
        CREATE TABLE orchestration_v2_projection_runs(thread_id,status,completed_at);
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
    let busy = "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','waiting',NULL)";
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
    let (dir, _db, threads) = setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    for (field, value) in [
        ("delivery", json!("queued")),
        ("status", json!("failed")),
        ("threadId", json!("other")),
        ("accepted", json!(false)),
        ("freshContext", json!(false)),
    ] {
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
