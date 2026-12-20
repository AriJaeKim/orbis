use super::*;
use crate::t3_chat::transfer::{launch_args, prefer_bookmark};
use crate::threads::{ThreadKey, ThreadStore, bookmark::ThreadBookmarkSaveRequest};

#[test]
fn reopen_retries_failed_profile_without_relaunch_or_duplicate_revision() {
    let dir = TempDir::new("takeover-recovery");
    let root = dir.path();
    let mut grant = release();
    let sha = "a".repeat(64);
    grant.checkpoint.bookmark_sha256 = Some(sha.clone());
    grant.checkpoint.generation = Some(7);
    grant.checkpoint.ml_tainted = true;
    persist(root, grant.clone());
    let store = ThreadStore::open(root).unwrap();
    let key = ThreadKey::parse("t3:continued").unwrap();
    let path = root.join("sessions/profiles");
    std::fs::write(&path, b"block profile writer").unwrap();
    let mut launches = 0;
    resume(root, &grant, "p", false, |_, _| {
        launches += 1;
        Ok("continued".into())
    })
    .unwrap();
    let pending = load(root).unwrap().remove(0);
    assert!(pending.profile_pending);
    assert!(!send_allowed(root, "continued").unwrap());
    assert_eq!(forget(root, B, &pending), Err("t3_forget_fenced"));
    assert!(resume(root, &pending, "p", false, |_, _| panic!("relaunched")).is_err());
    drop(store);
    std::fs::rename(path, root.join("fixture")).unwrap();
    let reopened = ThreadStore::open(root).unwrap();
    let profile = reopened.thread_profile(&key).unwrap();
    assert_eq!(profile.runtime.restored_bookmark_sha, Some(sha));
    assert_eq!(profile.runtime.generation, 7);
    assert_eq!(profile.bindings.ml_claude_excluded, Some(true));
    assert!(send_allowed(root, "continued").unwrap());
    assert!(!load(root).unwrap()[0].profile_pending);

    // Replay the crash window between the profile commit and outbox acknowledgement.
    update(root, |rows| {
        rows[0] = pending;
        Ok(())
    })
    .unwrap();
    let replay = ThreadStore::open(root)
        .unwrap()
        .thread_profile(&key)
        .unwrap();
    assert_eq!(replay.revision, profile.revision);
    assert_eq!(replay.runtime, profile.runtime);
    assert!(!load(root).unwrap()[0].profile_pending);
    assert_eq!(launches, 1);
}

#[test]
fn archived_cached_checkpoint_refreshes_exclusion_before_takeover() {
    let source = TempDir::new("archived-source");
    let root = source.path();
    let mut cached = record();
    cached.originated_here = true;
    persist(root, cached.clone());
    let mut live = crate::live_routes::LiveServices::new();
    live.bridge_userdata = Some(root.to_owned());
    let db = rusqlite::Connection::open(root.join("statev2.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads(thread_id, archived_at, deleted_at);
         INSERT INTO orchestration_v2_projection_threads VALUES ('mcp:launch:example', 1, NULL);
         CREATE TABLE orchestration_v2_projection_runs(thread_id, completed_at);
         CREATE TABLE orchestration_v2_projection_subagents(thread_id, completed_at);",
    ).unwrap();
    let store = ThreadStore::open(root).unwrap();
    let key = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    store.patch_thread_profile(
        &key,
        serde_json::from_value(serde_json::json!({"bindings":{"ml_claude_excluded":true}})).unwrap(),
        chrono::Utc::now(),
    ).unwrap();
    assert!(!cached.checkpoint.ml_tainted);
    let grant = runtime::drain_local(&live, root, &cached, None).unwrap();
    assert!(grant.released() && grant.checkpoint.ml_tainted);
    let standby = TempDir::new("archived-standby");
    update(standby.path(), |rows| accept(rows, B, A, grant)).unwrap();
    let received = load(standby.path()).unwrap().remove(0);
    resume(standby.path(), &received, "project", false, |checkpoint, key| {
        let args = launch_args("project", checkpoint, key);
        assert_eq!(args["modelSelection"]["instanceId"], "codex");
        assert_eq!(args["modelSelection"]["model"], crate::dispatch_eval::ASTRA_MODEL);
        Ok("continued".into())
    }).unwrap();
}

#[test]
fn inherited_exclusion_survives_two_bookmarkless_takeovers() {
    let first = TempDir::new("first-takeover");
    let second = TempDir::new("second-takeover");
    let mut grant = release();
    grant.checkpoint.handoff_summary = "Review embeddings".into();
    persist(first.path(), grant.clone());
    resume(first.path(), &grant, "project", false, |_, _| {
        Ok("continued".into())
    })
    .unwrap();

    let mut next = release();
    next.checkpoint.source_node = B.into();
    next.checkpoint.active_node = B.into();
    next.checkpoint.source_thread_id = "continued".into();
    next.checkpoint.tombstone_target_node = Some(C.into());
    next.standby = C.into();
    prefer_bookmark(first.path(), &mut next.checkpoint).unwrap();
    assert_eq!(next.checkpoint.handoff_summary, "Check test coverage");
    assert!(next.checkpoint.bookmark_sha256.is_none());
    assert!(next.checkpoint.ml_tainted);
    persist(second.path(), next.clone());
    resume(second.path(), &next, "project", false, |checkpoint, key| {
        let args = launch_args("project", checkpoint, key);
        assert_eq!(args["modelSelection"]["instanceId"], "codex");
        assert_eq!(
            args["modelSelection"]["model"],
            crate::dispatch_eval::ASTRA_MODEL
        );
        Ok("final".into())
    })
    .unwrap();
    for (dir, id) in [(first.path(), "t3:continued"), (second.path(), "t3:final")] {
        let profile = ThreadStore::open(dir)
            .unwrap()
            .thread_profile(&ThreadKey::parse(id).unwrap())
            .unwrap();
        assert_eq!(profile.bindings.ml_claude_excluded, Some(true));
        assert!(profile.runtime.restored_bookmark_sha.is_none());
    }
}

#[test]
fn long_bookmark_keeps_full_digest_generation_and_taint_across_utf8_boundary() {
    let dir = TempDir::new("long-checkpoint");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    let source = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    let mut grant = release();
    let summary = format!("{} review embeddings", "\u{754c}".repeat(6000));
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(serde_json::json!({"summary":summary})).unwrap();
    let saved = store
        .save_bookmark(&source, input.into(), chrono::Utc::now())
        .unwrap();
    assert!(saved.bookmark.summary.len() > 16 * 1024);
    let c = &mut grant.checkpoint;
    prefer_bookmark(root, c).unwrap();
    c.sanitize().unwrap();
    assert_eq!(c.handoff_summary, "\u{754c}".repeat(SUMMARY_BYTES / 3));
    assert_eq!(c.bookmark_sha256, Some(saved.bookmark.content_sha256));
    assert_eq!(c.generation, Some(saved.bookmark.generation));
    assert!(c.ml_tainted);
    persist(root, grant.clone());
    resume(
        root,
        &grant,
        "project",
        false,
        |_, _| Ok("continued".into()),
    )
    .unwrap();
}
