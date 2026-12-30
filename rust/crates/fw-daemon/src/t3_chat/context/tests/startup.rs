use super::*;

fn queued_restore(now: DateTime<Utc>) -> (TempDir, Connection, Mutex<ThreadStore>) {
    let (dir, db, threads) = lost_setup();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let mut result = response(ThreadContextAction::ClearAndRestore);
    let queued = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
        let mut data = started();
        data["status"] = json!("queued");
        Ok(data)
    });
    assert_eq!(queued.unwrap_err().status, 409);
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1','queued',NULL,'r:1','{}',2)",
    )
    .unwrap();
    (dir, db, threads)
}

#[test]
fn terminal_restore_with_start_or_output_withholds_prior_bookmark() {
    for status in ["failed", "cancelled", "interrupted", "rolled_back"] {
        for output in [false, true] {
            let (dir, db, threads) = queued_restore(stale());
            db.execute(
                "UPDATE orchestration_v2_projection_runs SET status=?1,completed_at=4,
                 payload_json=CASE WHEN ?2 THEN '{}' ELSE json_object('startedAt',3) END",
                params![status, output],
            )
            .unwrap();
            if output {
                db.execute_batch(
                    "INSERT INTO orchestration_v2_projection_messages VALUES
                     ('m3','mcp:1','assistant',3,json_object('text','partial'),'r:1')",
                )
                .unwrap();
            }
            assert_unconfirmed(&dir, &threads);
        }
    }
}

#[test]
fn expired_restore_publishes_deferred_handoff_on_late_completion() {
    let now = Utc::now() - chrono::Duration::minutes(15);
    let (dir, db, threads) = queued_restore(now);
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let store = ThreadStore::open(dir.path()).unwrap();
    let pending = store
        .thread_profile(&key)
        .unwrap()
        .pending_t3_context
        .unwrap();
    assert!(pending.deferred_summary.is_some());
    assert_unconfirmed(&dir, &threads);
    assert_eq!(
        store.thread_profile(&key).unwrap().pending_t3_context,
        Some(pending.clone())
    );
    db.execute_batch(
        "UPDATE orchestration_v2_projection_runs SET status='completed',completed_at=4",
    )
    .unwrap();
    let sent = export(&dir).unwrap();
    assert_eq!(sent.handoff_summary, "> recent work");
    assert_eq!(sent.bookmark_sha256, pending.bookmark_sha256);
    let profile = store.thread_profile(&key).unwrap();
    assert!(profile.pending_t3_context.is_none());
    assert_eq!(profile.runtime.last_restore_sha, sent.bookmark_sha256);
}

#[test]
fn stuck_turn_watchdog_treats_pending_restore_prior_bookmark_as_missing() {
    use crate::t3_chat::stuck_turn_watchdog::{BookmarkStatus, WatchdogConfig, classify_bookmark};
    let (_dir, _db, threads) = queued_restore(Utc::now());
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let (mut profile, saved) = threads
        .lock()
        .unwrap()
        .load_bookmark_with_profile(&key)
        .unwrap();
    let saved = saved.unwrap();
    let now = Utc::now().timestamp_millis();
    let classify = |p: &crate::threads::profile::ThreadProfile| {
        classify_bookmark(&saved, p, 0, now, WatchdogConfig::default())
    };
    assert_eq!(classify(&profile), BookmarkStatus::Missing);
    profile.pending_t3_context = None;
    assert!(matches!(classify(&profile), BookmarkStatus::Fresh { .. }));
}

#[test]
fn pre_start_receipts_preserve_the_prior_bookmark_until_confirmed() {
    for action in [
        ThreadContextAction::ClearAndRestore,
        ThreadContextAction::ClearContext,
    ] {
        for status in ["preparing", "starting"] {
            for terminal in ["failed", "cancelled", "completed"] {
                let (dir, db, threads) = lost_setup();
                let key = ThreadKey::parse("t3:mcp:1").unwrap();
                let now = Utc::now();
                let store = ThreadStore::open(dir.path()).unwrap();
                let (before, prior) = store.load_bookmark_with_profile(&key).unwrap();
                let mut result = response(action);
                let pending = start_with(dir.path(), &threads, &key, &mut result, now, |_, _| {
                    let mut data = started();
                    data["status"] = json!(status);
                    Ok(data)
                });
                assert_eq!(pending.unwrap_err().status, 409);
                assert!(result.run_id.is_none() && result.bookmark_sha256.is_none());
                let (profile, current) = store.load_bookmark_with_profile(&key).unwrap();
                assert_eq!(current, prior);
                assert_eq!(profile.runtime, before.runtime);
                assert_eq!(
                    profile.pending_t3_context.unwrap().run_id.as_deref(),
                    Some("r:1")
                );
                db.execute(
                    "INSERT INTO orchestration_v2_projection_runs VALUES('mcp:1',?1,4,'r:1','{}',2)",
                    [terminal],
                ).unwrap();
                let reopened = ThreadStore::open(dir.path()).unwrap();
                reconcile(dir.path(), "mcp:1", &reopened, &key, now).unwrap();
                let (profile, current) = reopened.load_bookmark_with_profile(&key).unwrap();
                assert!(profile.pending_t3_context.is_none());
                if terminal == "completed" {
                    assert_ne!(current, prior);
                    assert!(profile.runtime.last_clear.is_some());
                    assert_eq!(
                        profile.runtime.last_restore_sha.is_some(),
                        action == ThreadContextAction::ClearAndRestore
                    );
                } else {
                    assert_eq!(current, prior);
                    assert_eq!(profile.runtime, before.runtime);
                }
            }
        }
    }
}

fn interrupted_submission(restore: bool) -> (TempDir, Connection, Mutex<ThreadStore>) {
    let (dir, db, threads) = if restore {
        queued_restore(stale())
    } else {
        projected_reset(false, stale())
    };
    db.execute_batch(
        "UPDATE orchestration_v2_projection_runs SET status='interrupted',
         completed_at=4,payload_json=json_object('startedAt',3)",
    )
    .unwrap();
    (dir, db, threads)
}

#[test]
fn cancelled_restore_retry_keeps_an_interrupted_reset_or_restore_unconfirmed() {
    for restore in [false, true] {
        let (dir, db, threads) = interrupted_submission(restore);
        let key = ThreadKey::parse("t3:mcp:1").unwrap();
        let mut result = response(ThreadContextAction::ClearAndRestore);
        // The retry has a newer source, but pruning it must leave the original boundary.
        db.execute_batch(
            "INSERT INTO orchestration_v2_projection_messages VALUES
             ('m3','mcp:1','assistant',5,json_object('text','retry source'),NULL)",
        )
        .unwrap();
        let retry_at = stale() + chrono::Duration::minutes(16);
        let retry = start_with(dir.path(), &threads, &key, &mut result, retry_at, |_, _| {
            let mut data = started();
            data["delivery"] = json!("queued");
            data["runId"] = json!("r:2");
            Ok(data)
        });
        assert_eq!(retry.unwrap_err().status, 409);
        let store = ThreadStore::open(dir.path()).unwrap();
        let pending = || {
            store
                .thread_profile(&key)
                .unwrap()
                .pending_t3_context
                .unwrap()
        };
        assert_eq!(pending().run_id.as_deref(), Some("r:2"));
        db.execute_batch(
            "DELETE FROM orchestration_v2_projection_messages WHERE message_id='m3';
             INSERT INTO orchestration_v2_projection_runs VALUES
             ('mcp:1','cancelled',6,'r:2','{}',3)",
        )
        .unwrap();
        assert_unconfirmed(&dir, &threads);
        let retained = pending();
        assert_eq!(retained.reset_attempts, 2);
        assert_eq!(retained.lost_after.as_deref(), Some("m2"));
        assert!(retained.run_id.is_none());
        assert!(retained.deferred_summary.is_none() && retained.bookmark_sha256.is_none());
        assert_unconfirmed(&dir, &threads);
    }
}

#[test]
fn interrupted_queued_restore_exports_later_completed_work() {
    let (dir, db, threads) = interrupted_submission(true);
    assert_unconfirmed(&dir, &threads);
    db.execute_batch(
        "INSERT INTO orchestration_v2_projection_messages VALUES
         ('m4','mcp:1','assistant',5,json_object('text','later work'),'r:2')",
    )
    .unwrap();
    let sent = export(&dir).unwrap();
    assert_eq!(sent.handoff_summary, "later work");
    assert!(sent.bookmark_sha256.is_none() && sent.generation.is_none());
}
