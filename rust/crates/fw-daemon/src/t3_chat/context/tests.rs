use super::*;
mod startup;
use crate::storage::tests::TempDir;

fn setup() -> (TempDir, Connection, Mutex<ThreadStore>) {
    let dir = TempDir::new("t3-context");
    let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
    db.execute_batch("
        CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, deleted_at, archived_at);
        INSERT INTO projection_projects VALUES('p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,project_id,archived_at,deleted_at);
        INSERT INTO orchestration_v2_projection_threads VALUES('mcp:1','p',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_runs(thread_id,status,completed_at,run_id,payload_json);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json,run_id);
        INSERT INTO orchestration_v2_projection_messages VALUES
        ('m1','mcp:1','assistant',1,json_object('text','stale reply'),NULL),
        ('m2','mcp:1','assistant',2,json_object('text','recent work'),NULL);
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
    let busy = "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','waiting',NULL,'r:2','{}')";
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
        assert_eq!(profile.pending_t3_context.unwrap().run_id.as_deref(), Some("r:1"));
        assert!(profile.runtime.last_clear.is_none());
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES('other','completed',1,'r:1','{}')",
        )
        .unwrap();
        assert_eq!(
            reconcile(dir.path(), "mcp:1", &reopened, &key, now)
                .unwrap_err()
                .status,
            409
        );
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','completed',1,'r:1','{}')",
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
            "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','completed',1,'r:1','{}')",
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

fn checkpoint() -> crate::t3_handoff::Checkpoint {
    serde_json::from_value(json!({
        "source_node":"a.tailnet.example","source_thread_id":"mcp:1","title":"Tests",
        "repo_remote_url":"https://git.example/team/demo","branch":"topic",
        "head_sha":"a".repeat(40),"handoff_summary":"cached reply","auto_failover":false,
        "epoch":1,"active_node":"a.tailnet.example","updated_at_secs":1,
    }))
    .unwrap()
}

fn export(dir: &TempDir) -> Option<crate::t3_handoff::Checkpoint> {
    let mut c = checkpoint();
    transfer::prefer_bookmark(dir.path(), dir.path(), &mut c).map(|()| c)
}

fn attempt(
    dir: &TempDir,
    threads: &Mutex<ThreadStore>,
    now: DateTime<Utc>,
    outcome: Result<&str, DeliveryError>,
) -> u16 {
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let mut result = response(ThreadContextAction::ClearContext);
    start_with(dir.path(), threads, &key, &mut result, now, |_, _| {
        // The uncertainty is durable before T3 can accept the turn.
        let stored = ThreadStore::open(dir.path()).unwrap();
        let pending = stored.thread_profile(&key).unwrap().pending_t3_context;
        assert_eq!(pending.unwrap().lost_after.as_deref(), Some("m2"));
        outcome.map(|delivery| {
            let mut data = started();
            data["delivery"] = json!(delivery);
            data
        })
    })
    .map_or_else(|err| err.status, |()| 200)
}

fn save(threads: &Mutex<ThreadStore>, text: &str, now: DateTime<Utc>) {
    use crate::threads::bookmark::ThreadBookmarkSaveRequest;
    let input: ThreadBookmarkSaveRequest = serde_json::from_value(json!({"summary":text})).unwrap();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let store = threads.lock().unwrap();
    store.save_bookmark(&key, input.into(), now).unwrap();
}

fn lost_setup() -> (TempDir, Connection, Mutex<ThreadStore>) {
    let (dir, db, threads) = setup();
    db.execute_batch(
        "ALTER TABLE orchestration_v2_projection_runs ADD COLUMN ordinal;",
    )
    .unwrap();
    save(&threads, "old notes", Utc::now());
    (dir, db, threads)
}

fn stale() -> DateTime<Utc> {
    Utc::now() - chrono::Duration::hours(1)
}

#[test]
fn context_actions_t3_lost_clean_receipt_withholds_the_prior_bookmark() {
    // The turn started, so its projection settles the reset.
    let (dir, db, threads) = lost_setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let lost = || Err(DeliveryError::Unconfirmed);
    assert_eq!(attempt(&dir, &threads, Utc::now(), lost()), 502);
    assert!(export(&dir).is_none());
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('m3','mcp:1','user',3,json_object('text',?1),'r:9')",
        [CLEAN_PROMPT],
    )
    .unwrap();
    assert!(export(&dir).is_none(), "a prompt without a run is undecided");
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','completed',1,'r:9','{}',2)",
    )
    .unwrap();
    let sent = export(&dir).unwrap();
    assert_eq!(sent.handoff_summary, "Context cleared.");
    let store = threads.lock().unwrap().clone();
    let (profile, saved) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.pending_t3_context.is_none());
    assert_eq!(profile.t3_reset_run.as_deref(), Some("r:9"));
    assert!(saved.unwrap().is_context_reset());

    // No run ever appears. Exports resume without the possibly cleared text.
    let (dir, db, threads) = lost_setup();
    assert_eq!(attempt(&dir, &threads, stale(), lost()), 502);
    let sent = export(&dir).unwrap();
    assert_eq!(sent.handoff_summary, "Context reset unconfirmed.");
    assert!(sent.bookmark_sha256.is_none() && sent.generation.is_none());
    db.execute_batch("INSERT INTO orchestration_v2_projection_messages VALUES('m4','mcp:1','assistant',4,json_object('text','later work'),'r:3')").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "later work");
    let store = threads.lock().unwrap().clone();
    let profile = store.thread_profile(&key).unwrap();
    let old = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(old.bookmark.summary, "old notes");
    assert!(profile.may_have_reset(Some(&old.bookmark.content_sha256)));
    // A newer save describes the current context and ends the uncertainty.
    save(&threads, "new notes", Utc::now());
    assert_eq!(export(&dir).unwrap().handoff_summary, "new notes");
    assert!(store.thread_profile(&key).unwrap().pending_t3_context.is_none());

    // A refusal or failure before starting leaves the context intact.
    let (dir, db, threads) = lost_setup();
    assert_eq!(attempt(&dir, &threads, Utc::now(), Err(DeliveryError::Unavailable)), 503);
    assert_eq!(export(&dir).unwrap().handoff_summary, "old notes");
    assert_eq!(attempt(&dir, &threads, Utc::now(), lost()), 502);
    db.execute(
        "INSERT INTO orchestration_v2_projection_messages VALUES('m3','mcp:1','user',3,json_object('text',?1),'r:9')",
        [CLEAN_PROMPT],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','failed',1,'r:9','{}',2)",
    )
    .unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "old notes");
}

#[test]
fn context_actions_t3_dropped_queued_run_expires_without_a_permanent_lock() {
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let (dir, _db, threads) = lost_setup();
    assert_eq!(attempt(&dir, &threads, Utc::now(), Ok("queued")), 409);
    assert!(export(&dir).is_none());
    let store = threads.lock().unwrap().clone();
    let status = |now| reconcile(dir.path(), "mcp:1", &store, &key, now).map_err(|e| e.status);
    let recorded = store.thread_profile(&key).unwrap().pending_t3_context.unwrap().recorded_at;
    assert_eq!(status(recorded + chrono::Duration::seconds(899)), Err(409));
    assert_eq!(status(recorded + chrono::Duration::seconds(900)), Ok(()));
    assert!(store.thread_profile(&key).unwrap().pending_t3_context.is_some());
    let (dir, _db, threads) = lost_setup();
    assert_eq!(attempt(&dir, &threads, stale(), Ok("queued")), 409);
    assert_unconfirmed(&dir, &threads);

    // Dropping a queued retry must not forget the earlier lost reset.
    let (dir, _db, threads) = lost_setup();
    assert_eq!(attempt(&dir, &threads, stale(), Err(DeliveryError::Unconfirmed)), 502);
    assert_eq!(attempt(&dir, &threads, stale(), Ok("queued")), 409);
    assert_eq!(export(&dir).unwrap().handoff_summary, "Context reset unconfirmed.");
    // The next operator action is no longer blocked and settles it.
    assert_eq!(attempt(&dir, &threads, Utc::now(), Ok("started")), 200);
    let store = threads.lock().unwrap().clone();
    let (profile, saved) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.pending_t3_context.is_none() && saved.unwrap().is_context_reset());
}

fn assert_unconfirmed(dir: &TempDir, threads: &Mutex<ThreadStore>) {
    let sent = export(dir).unwrap();
    assert_eq!(sent.handoff_summary, "Context reset unconfirmed.");
    assert!(sent.bookmark_sha256.is_none() && sent.generation.is_none());
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let (profile, saved) = threads.lock().unwrap().load_bookmark_with_profile(&key).unwrap();
    let old = saved.unwrap().bookmark;
    assert_eq!(old.summary, "old notes");
    assert!(profile.may_have_reset(Some(&old.content_sha256)));
}

fn projected_reset(lost: bool, now: DateTime<Utc>) -> (TempDir, Connection, Mutex<ThreadStore>) {
    let (dir, db, threads) = lost_setup();
    if lost {
        assert_eq!(attempt(&dir, &threads, now, Err(DeliveryError::Unconfirmed)), 502);
        db.execute(
            "INSERT INTO orchestration_v2_projection_messages VALUES('m3','mcp:1','user',3,json_object('text',?1),'r:1')",
            [CLEAN_PROMPT],
        ).unwrap();
    } else {
        assert_eq!(attempt(&dir, &threads, now, Ok("queued")), 409);
    }
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','queued',NULL,'r:1','{}',2)",
    ).unwrap();
    (dir, db, threads)
}

#[test]
fn terminal_runs_require_absent_start_and_output_on_both_receipt_paths() {
    for lost in [false, true] {
        for status in ["failed", "cancelled", "interrupted", "rolled_back"] {
            for started in [false, true] {
                let (dir, db, threads) = projected_reset(lost, stale());
                db.execute(
                    "UPDATE orchestration_v2_projection_runs SET status=?1, completed_at=4,
                     payload_json=json_object('startedAt',?2)",
                    params![status, started.then_some("2026-12-27T01:02:03Z")],
                ).unwrap();
                if started {
                    assert_unconfirmed(&dir, &threads);
                } else {
                    assert_eq!(export(&dir).unwrap().handoff_summary, "old notes");
                }
            }
        }
        for payload in [r#"{"workStartedAt":1000}"#, "invalid", "null"] {
            let (dir, db, threads) = projected_reset(lost, stale());
            db.execute(
                "UPDATE orchestration_v2_projection_runs SET status='failed',completed_at=4,payload_json=?1",
                [payload],
            ).unwrap();
            assert_unconfirmed(&dir, &threads);
        }
        let (dir, db, threads) = projected_reset(lost, Utc::now());
        db.execute_batch(
            "UPDATE orchestration_v2_projection_runs SET status='failed',completed_at=4;
             INSERT INTO orchestration_v2_projection_messages VALUES
             ('m4','mcp:1','assistant',4,json_object('text','partial','streaming',1),'r:1')",
        ).unwrap();
        assert!(export(&dir).is_none());
        save(&threads, "new notes", Utc::now());
        assert_eq!(export(&dir).unwrap().handoff_summary, "new notes");
    }
}

#[test]
fn expired_queued_rows_allow_safe_transfer_and_reconcile_late_success() {
    for lost in [false, true] {
        let (dir, db, threads) = projected_reset(lost, stale());
        let store = threads.lock().unwrap().clone();
        let key = ThreadKey::parse("t3:mcp:1").unwrap();
        let recorded = store.thread_profile(&key).unwrap().pending_t3_context.unwrap().recorded_at;
        let status = |age| reconcile(dir.path(), "mcp:1", &store, &key, recorded + chrono::Duration::seconds(age))
            .map_err(|e| e.status);
        assert_eq!(status(899), Err(409));
        assert_eq!(status(900), Ok(()));
        assert_unconfirmed(&dir, &threads);
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at=4").unwrap();
        assert_eq!(export(&dir).unwrap().handoff_summary, "Context cleared.");
    }
}

#[test]
fn pruned_reset_uses_its_message_then_the_persisted_clear_time() {
    let (dir, db, _threads) = projected_reset(true, stale());
    db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='completed',completed_at=4").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "Context cleared.");
    db.execute_batch("DELETE FROM orchestration_v2_projection_runs").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "Context cleared.");
    db.execute_batch("INSERT INTO orchestration_v2_projection_messages VALUES
        ('m4','mcp:1','assistant',4,json_object('text','new work'),'r:2')").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "new work");
    db.execute_batch("DELETE FROM orchestration_v2_projection_messages WHERE message_id='m3';
        UPDATE orchestration_v2_projection_messages SET created_at='2001-01-01T00:00:00Z'").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "Context cleared.");
    db.execute_batch("UPDATE orchestration_v2_projection_messages SET created_at='2099-01-01T00:00:00Z'
        WHERE message_id='m4'").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "new work");
    db.execute_batch("UPDATE orchestration_v2_projection_messages SET created_at=
        CASE WHEN message_id='m4' THEN 4070908800000 ELSE 978307200000 END").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "new work");
}

fn interrupted_reset() -> (TempDir, Connection, Mutex<ThreadStore>) {
    let (dir, db, threads) = projected_reset(false, stale());
    db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='interrupted',
        completed_at=4,payload_json=json_object('startedAt','2026-12-27T01:00:00Z')").unwrap();
    db.execute("INSERT INTO orchestration_v2_projection_messages VALUES
        ('m3','mcp:1','user',3,json_object('text',?1),'r:1')", [CLEAN_PROMPT]).unwrap();
    (dir, db, threads)
}

#[test]
fn cancelled_retry_cannot_revive_notes_after_an_interrupted_reset() {
    for lost in [false, true] {
        for prune_first_prompt in [false, true] {
            let (dir, db, threads) = interrupted_reset();
            let key = ThreadKey::parse("t3:mcp:1").unwrap();
            let mut result = response(ThreadContextAction::ClearContext);
            let retry_at = stale() + chrono::Duration::minutes(16);
            let retry = start_with(dir.path(), &threads, &key, &mut result, retry_at, |_, _| {
                if lost {
                    return Err(DeliveryError::Unconfirmed);
                }
                let mut data = started();
                data["delivery"] = json!("queued");
                data["runId"] = json!("r:2");
                Ok(data)
            });
            assert_eq!(retry.unwrap_err().status, if lost { 502 } else { 409 });
            db.execute("INSERT INTO orchestration_v2_projection_messages VALUES
                ('m4','mcp:1','user',5,json_object('text',?1),'r:2')", [CLEAN_PROMPT]).unwrap();
            db.execute_batch("INSERT INTO orchestration_v2_projection_runs VALUES
                ('mcp:1','cancelled',6,'r:2','{}',3)").unwrap();
            if prune_first_prompt {
                db.execute_batch("DELETE FROM orchestration_v2_projection_messages WHERE run_id='r:1'").unwrap();
            }
            assert_unconfirmed(&dir, &threads);
            // The next checkpoint has only the durable receipt-free record.
            let profile = threads.lock().unwrap().thread_profile(&key).unwrap();
            let pending = profile.pending_t3_context.unwrap();
            assert!(pending.run_id.is_none());
            assert_eq!(pending.lost_after.as_deref(), Some("m2"));
            assert_unconfirmed(&dir, &threads);
        }
    }
}

#[test]
fn interrupted_queued_reset_exports_later_completed_work() {
    let (dir, db, threads) = interrupted_reset();
    assert_unconfirmed(&dir, &threads);
    db.execute_batch("INSERT INTO orchestration_v2_projection_messages VALUES
        ('m4','mcp:1','assistant',5,json_object('text','later work'),'r:2')").unwrap();
    let sent = export(&dir).unwrap();
    assert_eq!(sent.handoff_summary, "later work");
    assert!(sent.bookmark_sha256.is_none() && sent.generation.is_none());
}

#[test]
fn delayed_reconciliation_keeps_replies_after_a_pruned_reset() {
    let submitted = "2026-12-27T00:55:00Z".parse::<DateTime<Utc>>().unwrap();
    let reset = "2026-12-27T01:00:00Z".parse::<DateTime<Utc>>().unwrap();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    for lost in [false, true] {
        let (dir, db, threads) = projected_reset(lost, submitted);
        if !lost {
            db.execute("INSERT INTO orchestration_v2_projection_messages VALUES
                ('m3','mcp:1','user',3,json_object('text',?1),'r:1')", [CLEAN_PROMPT]).unwrap();
        }
        db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='completed',
            completed_at='2026-12-27T01:01:00Z',payload_json=json_object('startedAt','2026-12-27T01:00:00Z');
            UPDATE orchestration_v2_projection_messages SET created_at='2026-12-27T01:00:00Z' WHERE run_id='r:1';
            INSERT INTO orchestration_v2_projection_messages VALUES
            ('m4','mcp:1','assistant','2026-12-27T01:05:00Z',json_object('text','new work'),'r:2')").unwrap();
        let store = threads.lock().unwrap();
        assert!(reconcile(dir.path(), "mcp:1", &store, &key, reset + chrono::Duration::minutes(10)).is_ok());
        let marker = store.load_bookmark(&key).unwrap().unwrap().bookmark;
        assert_eq!(marker.saved_at.parse::<DateTime<Utc>>().unwrap(), reset);
        db.execute_batch("DELETE FROM orchestration_v2_projection_runs WHERE run_id='r:1';
            DELETE FROM orchestration_v2_projection_messages WHERE run_id='r:1'").unwrap();
        assert_eq!(export(&dir).unwrap().handoff_summary, "new work");
    }
}

#[test]
fn reset_without_projection_timestamps_uses_submission_time() {
    let submitted = stale();
    let (dir, db, threads) = projected_reset(false, submitted);
    db.execute_batch("UPDATE orchestration_v2_projection_runs SET status='completed'").unwrap();
    assert_eq!(export(&dir).unwrap().handoff_summary, "Context cleared.");
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let marker = threads.lock().unwrap().load_bookmark(&key).unwrap().unwrap().bookmark;
    assert_eq!(marker.saved_at.parse::<DateTime<Utc>>().unwrap(), submitted);
}
