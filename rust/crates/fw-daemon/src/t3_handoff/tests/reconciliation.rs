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
fn delayed_profile_recovery_restarts_receipt_retention_for_source() {
    let standby = TempDir::new("delayed-profile");
    let root = standby.path();
    let mut source = release();
    source.originated_here = true;
    source.checkpoint.ml_tainted = true;
    let mut pending = source.clone();
    pending.originated_here = false;
    pending.profile_pending = true;
    pending.checkpoint.epoch += 1;
    pending.checkpoint.active_node = B.into();
    pending.checkpoint.resumed_thread_id = Some("continued".into());
    let now = chrono::Utc::now().timestamp();
    pending.checkpoint.updated_at_secs = now - FINISHED_TTL_SECS - 86_400;
    persist(root, pending);

    ThreadStore::open(root).unwrap();
    let mut rows = load(root).unwrap();
    assert_eq!(rows.len(), 1);
    let receipt = rows.remove(0);
    assert!(!receipt.profile_pending);
    assert!(receipt.checkpoint.updated_at_secs >= now);
    let mut primary = vec![source];
    accept(&mut primary, A, B, receipt).unwrap();
    assert_eq!(primary[0].checkpoint.resumed_thread_id.as_deref(), Some("continued"));
}

#[test]
fn legacy_standby_inherits_markers_on_accept_and_clean_replacement() {
    let mut legacy = record();
    legacy.checkpoint.title = "Review embeddings".into();
    let mut rows = Vec::new();
    accept(&mut rows, B, A, legacy.clone()).unwrap();
    assert!(rows[0].checkpoint.ml_tainted);
    // Simulate a standby file written before the explicit flag existed.
    rows[0] = legacy;
    accept(&mut rows, B, A, release()).unwrap();
    assert!(rows[0].checkpoint.ml_tainted);
}

fn mirror_fixture(git: &crate::worktrees::tests::TempGitFixture)
    -> (crate::live_routes::LiveServices, rusqlite::Connection)
{
    use crate::worktrees::tests::run_test_git;
    run_test_git(&git.repo, &["remote", "add", "origin", "git@git.example:team/demo.git"]);
    let root = git.base.as_path();
    let db = rusqlite::Connection::open(root.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"
        CREATE TABLE projection_projects(project_id,workspace_root,archived_at,deleted_at);
        CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,payload_json,archived_at,deleted_at);
        INSERT INTO orchestration_v2_projection_threads VALUES ('mcp:launch:example','Tests','p','{}',NULL,NULL);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
        INSERT INTO orchestration_v2_projection_messages VALUES (1,'mcp:launch:example','assistant',1,'{"text":"Review embeddings"}');
        CREATE TABLE orchestration_v2_projection_runs(thread_id,completed_at);
        CREATE TABLE orchestration_v2_projection_subagents(thread_id,completed_at);
    "#).unwrap();
    db.execute("INSERT INTO projection_projects VALUES ('p',?1,NULL,NULL)", [git.repo.to_str().unwrap()]).unwrap();
    let mut live = crate::live_routes::LiveServices::new();
    live.daemon_dir = Some(root.into());
    live.bridge_userdata = Some(root.into());
    (live, db)
}

#[test]
fn legacy_source_markers_survive_refresh_and_drain() {
    for drain in [false, true] {
        let git = crate::worktrees::tests::TempGitFixture::new("legacy-source");
        let root = git.base.as_path();
        let (live, db) = mirror_fixture(&git);
        db.execute_batch("DELETE FROM orchestration_v2_projection_messages").unwrap();
        let mut legacy = record();
        legacy.originated_here = true;
        legacy.checkpoint.handoff_summary = "Review embeddings".into();
        persist(root, legacy);
        let old = load(root).unwrap().remove(0);
        assert!(!old.checkpoint.ml_tainted);
        let next = if drain {
            let deadline = Some(std::time::Instant::now());
            assert!(matches!(runtime::drain_local(&live, root, &old, deadline), Err("t3_drain_deferred")));
            load(root).unwrap().remove(0)
        } else {
            runtime::refresh(&live, &old).unwrap()
        };
        assert_eq!(next.checkpoint.handoff_summary, "Tests");
        assert!(next.checkpoint.ml_tainted);
    }
}

#[test]
fn mirrored_ml_restriction_survives_clean_refresh_drain_and_standby_update() {
    let git = crate::worktrees::tests::TempGitFixture::new("mirror-restriction");
    let root = git.base.as_path();
    let (live, db) = mirror_fixture(&git);
    let mut initial = record();
    initial.originated_here = true;
    persist(root, initial.clone());
    let restricted = runtime::refresh(&live, &initial).unwrap();
    assert!(restricted.checkpoint.ml_tainted);
    let standby = TempDir::new("mirror-standby");
    update(standby.path(), |rows| accept(rows, B, A, restricted.clone())).unwrap();

    db.execute_batch(r#"INSERT INTO orchestration_v2_projection_messages VALUES
        (2,'mcp:launch:example','assistant',2,'{"text":"Tests passed"}');"#).unwrap();
    let clean = runtime::refresh(&live, &restricted).unwrap();
    assert_eq!(clean.checkpoint.handoff_summary, "Tests passed");
    assert!(clean.checkpoint.ml_tainted);
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(serde_json::json!({"summary":"Run checks"})).unwrap();
    ThreadStore::open(root).unwrap().save_bookmark(
        &ThreadKey::parse("t3:mcp:launch:example").unwrap(), input.into(), chrono::Utc::now(),
    ).unwrap();
    // Stage the active projection, then complete the drain after local archival.
    let expired = Some(std::time::Instant::now());
    assert!(matches!(runtime::drain_local(&live, root, &clean, expired), Err("t3_drain_deferred")));
    let staged = load(root).unwrap().remove(0);
    assert_eq!(staged.checkpoint.handoff_summary, "Run checks");
    assert!(staged.checkpoint.ml_tainted);
    db.execute_batch("UPDATE orchestration_v2_projection_threads SET archived_at=1").unwrap();
    let mut grant = runtime::drain_local(&live, root, &staged, None).unwrap();
    assert!(grant.checkpoint.ml_tainted);

    // A legacy source may still send a clean release to a restricted standby.
    grant.checkpoint.ml_tainted = false;
    update(standby.path(), |rows| accept(rows, B, A, grant)).unwrap();
    let received = load(standby.path()).unwrap().remove(0);
    assert!(received.checkpoint.ml_tainted);
    resume(standby.path(), &received, "project", false, |checkpoint, key| {
        let args = launch_args("project", checkpoint, key, true);
        assert_eq!(args["modelSelection"]["instanceId"], "codex");
        assert_eq!(args["modelSelection"]["model"], crate::dispatch_eval::ASTRA_MODEL);
        Ok("continued".into())
    }).unwrap();
    let profile = ThreadStore::open(standby.path()).unwrap()
        .thread_profile(&ThreadKey::parse("t3:continued").unwrap()).unwrap();
    assert_eq!(profile.bindings.ml_claude_excluded, Some(true));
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
        let args = launch_args("project", checkpoint, key, true);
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
    prefer_bookmark(first.path(), first.path(), &mut next.checkpoint).unwrap();
    assert_eq!(next.checkpoint.handoff_summary, "Check test coverage");
    assert!(next.checkpoint.bookmark_sha256.is_none());
    assert!(next.checkpoint.ml_tainted);
    persist(second.path(), next.clone());
    resume(second.path(), &next, "project", false, |checkpoint, key| {
        let args = launch_args("project", checkpoint, key, true);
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
fn context_actions_transfer_defers_staged_snapshot_until_dispatch_rolls_back() {
    let dir = TempDir::new("transfer-staged-snapshot");
    let root = dir.path();
    let store = ThreadStore::open(root).unwrap();
    let key = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    let now = chrono::Utc::now();
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(serde_json::json!({"summary":"original notes"})).unwrap();
    let original = store.save_bookmark(&key, input.into(), now).unwrap();
    let prompt = store.try_lock_thread_prompt(key.as_str()).unwrap().unwrap();
    let (tx, _) = store.stage_t3_snapshot(&key, "unconfirmed handoff", now, |_, _| Some(()))
        .unwrap().unwrap();
    let (profile, staged) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.pending_t3_context.is_none());
    assert_eq!(staged.unwrap(), tx.verified);

    let mut checkpoint = release().checkpoint;
    let before = checkpoint.clone();
    assert!(prefer_bookmark(root, root, &mut checkpoint).is_none());
    assert!(checkpoint == before);
    store.rollback_t3_snapshot(&key, tx).unwrap();
    drop(prompt);

    prefer_bookmark(root, root, &mut checkpoint).unwrap();
    assert_eq!(checkpoint.handoff_summary, "original notes");
    assert_eq!(checkpoint.bookmark_sha256, Some(original.bookmark.content_sha256));
    assert!(store.try_lock_thread_prompt(key.as_str()).unwrap().is_some());
}

#[test]
fn context_actions_transfer_reconciles_a_queued_reset_before_using_cached_text() {
    let dir = TempDir::new("transfer-queued-reset");
    let root = dir.path();
    let db = rusqlite::Connection::open(root.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"CREATE TABLE orchestration_v2_projection_runs(thread_id,run_id,status,ordinal,payload_json);
        CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json,run_id);
        INSERT INTO orchestration_v2_projection_runs VALUES('mcp:launch:example','before','completed',1,'{}');
        INSERT INTO orchestration_v2_projection_messages VALUES
            ('m1','mcp:launch:example','assistant',1,'{"text":"old reply"}','before'),
            ('m2','mcp:launch:example','assistant',2,'{"text":"unattributed reply"}',NULL);"#).unwrap();
    let store = ThreadStore::open(root).unwrap();
    let key = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    let now = chrono::Utc::now();
    let input: ThreadBookmarkSaveRequest =
        serde_json::from_value(serde_json::json!({"summary":"old notes"})).unwrap();
    let old = store.save_bookmark(&key, input.into(), now).unwrap();
    let pending = crate::threads::profile::PendingT3Context {
        run_id: Some("queued".into()), bookmark_sha256: None,
        prior_bookmark_sha256: Some(old.bookmark.content_sha256), lost_after: None, recorded_at: now,
    };
    store.retain_t3_submission(&key, None, Some(pending), now).unwrap();
    let mut checkpoint = release().checkpoint;
    assert!(prefer_bookmark(root, root, &mut checkpoint).is_none());
    db.execute_batch("INSERT INTO orchestration_v2_projection_runs VALUES
        ('mcp:launch:example','queued','completed',2,'{}')").unwrap();
    let prompt = store.try_lock_thread_prompt(key.as_str()).unwrap().unwrap();
    assert!(prefer_bookmark(root, root, &mut checkpoint).is_none());
    assert!(store.thread_profile(&key).unwrap().pending_t3_context.is_some());
    drop(prompt);
    prefer_bookmark(root, root, &mut checkpoint).unwrap();
    checkpoint.sanitize().unwrap();
    let (profile, verified) = store.load_bookmark_with_profile(&key).unwrap();
    assert!(profile.pending_t3_context.is_none());
    let reset = verified.unwrap();
    assert!(reset.is_context_reset());
    assert_eq!(checkpoint.bookmark_sha256, Some(reset.bookmark.content_sha256));
    assert_eq!(checkpoint.generation, Some(reset.bookmark.generation));
    assert_eq!(checkpoint.handoff_summary, "Context cleared.");
    let args = launch_args("project", &checkpoint, "key", true);
    let message = args["message"].as_str().unwrap();
    assert!(!message.contains("old notes") && !message.contains("Check test coverage"));

    // Later completed work replaces the placeholder. An unfinished turn does not.
    for (rows, expected) in [
        (r#"('m3','mcp:launch:example','assistant',3,'{"text":"partial","streaming":true}','queued')"#, "Context cleared."),
        (r#"('m4','mcp:launch:example','assistant',4,'{"text":"Tests now pass"}','after')"#, "Tests now pass"),
        (r#"('m5','mcp:launch:example','assistant',5,'{"text":"checking","finishReason":"tool_calls"}','after')"#, "Tests now pass"),
    ] {
        db.execute_batch(&format!("INSERT INTO orchestration_v2_projection_messages VALUES {rows};
            DELETE FROM orchestration_v2_projection_runs WHERE run_id='after';
            INSERT INTO orchestration_v2_projection_runs VALUES('mcp:launch:example','after','completed',3,'{{}}')")).unwrap();
        let mut later = release().checkpoint;
        prefer_bookmark(root, root, &mut later).unwrap();
        assert_eq!(later.handoff_summary, expected);
        assert_eq!(later.bookmark_sha256, checkpoint.bookmark_sha256);
        assert!(!later.ml_tainted);
    }
    // A marker past the exported excerpt still taints the checkpoint.
    let long = serde_json::json!({"text": format!("{} review embeddings", "a ".repeat(SUMMARY_BYTES))});
    db.execute("INSERT INTO orchestration_v2_projection_messages VALUES
        ('m6','mcp:launch:example','assistant',6,?1,'after')", [long.to_string()]).unwrap();
    let mut later = release().checkpoint;
    prefer_bookmark(root, root, &mut later).unwrap();
    later.sanitize().unwrap();
    assert!(later.ml_tainted && later.handoff_summary.starts_with("a a"));
}

#[test]
fn context_actions_transfer_uses_the_newest_completed_reply_during_a_tool_turn() {
    let git = crate::worktrees::tests::TempGitFixture::new("unfinished-source");
    let root = git.base.as_path();
    let (live, db) = mirror_fixture(&git);
    db.execute_batch(r#"INSERT INTO orchestration_v2_projection_messages VALUES
        (2,'mcp:launch:example','assistant',2,'{"text":"checking","finishReason":"tool_calls"}')"#).unwrap();
    let mut initial = record();
    initial.originated_here = true;
    persist(root, initial.clone());
    let refreshed = runtime::refresh(&live, &initial).unwrap();
    assert_eq!(refreshed.checkpoint.handoff_summary, "Review embeddings");
    assert!(refreshed.checkpoint.ml_tainted);
    db.execute_batch("DELETE FROM orchestration_v2_projection_messages WHERE message_id=1").unwrap();
    let untitled = runtime::refresh(&live, &refreshed).unwrap();
    assert_eq!(untitled.checkpoint.handoff_summary, "Tests");
}

#[test]
fn context_actions_checkpoint_checks_generated_excerpt_and_omits_snapshot_boilerplate() {
    let dir = TempDir::new("t3-checkpoint");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("t3:mcp:launch:example").unwrap();
    for (text, marked) in [("Check the release notes", false), ("Review embeddings", true)] {
        let now = chrono::Utc::now();
        let summary = crate::threads::ThreadRecord::handoff_text("mcp:launch:example", "t3", text, now).unwrap();
        let (tx, _) = store.stage_t3_snapshot(&key, &summary, now, |_, _| Some(())).unwrap().unwrap();
        store.confirm_t3_clear(&key, Some(&tx.verified.bookmark.content_sha256), None, "r:1", now).unwrap();
        let mut c = release().checkpoint;
        prefer_bookmark(dir.path(), dir.path(), &mut c).unwrap();
        c.sanitize().unwrap();
        assert!(c.handoff_summary.contains(text));
        assert_eq!(crate::t3_chat::transfer::excluded(&c), marked);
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
    prefer_bookmark(root, root, c).unwrap();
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

#[test]
fn interrupted_restricted_launch_fences_until_same_key_recovery() {
    let dir = TempDir::new("takeover-interrupted");
    let root = dir.path();
    let mut grant = release();
    grant.checkpoint.ml_tainted = true;
    persist(root, grant.clone());
    let mut launched = String::new();
    // The launch succeeds, but publication of the resumed ID fails. Restore
    // the last durable file exactly as it would look after a process crash.
    let path = root.join(FILE);
    let previous = root.join("before-launch");
    assert!(resume(root, &grant, "p", false, |_, key| {
        launched = key.to_owned();
        std::fs::rename(&path, &previous).unwrap();
        std::fs::create_dir(&path).unwrap();
        Ok("continued".into())
    }).is_err());
    std::fs::rename(&path, root.join("blocked")).unwrap();
    std::fs::rename(previous, path).unwrap();
    let pending = load(root).unwrap().remove(0);
    assert_eq!(pending.pending_project.as_deref(), Some("p"));
    assert!(!send_allowed(root, "continued").unwrap());
    assert!(!profile_ready(root, "continued").unwrap());
    resume(root, &pending, "p", false, |_, key| {
        assert_eq!(key, launched);
        Ok("continued".into())
    }).unwrap();
    assert!(send_allowed(root, "continued").unwrap());
    let profile = ThreadStore::open(root).unwrap()
        .thread_profile(&ThreadKey::parse("t3:continued").unwrap()).unwrap();
    assert_eq!(profile.bindings.ml_claude_excluded, Some(true));
}

#[test]
fn restricted_refusal_releases_only_a_fresh_launch_fence() {
    use crate::t3_chat::{DeliveryError::*, transfer};
    let launch_error = |err| transfer::transfer_error("t3_thread_launch", err);
    assert_eq!(launch_error(Unconfirmed), "t3_launch_unconfirmed");
    let offline = transfer::launch(&crate::live_routes::LiveServices::new(), "p", &release().checkpoint, "test").unwrap_err();
    assert_eq!(offline, "t3_unavailable");
    check_launch_refusal(offline);
    for err in [Unavailable, RuntimeChanged, NotSendable, Runtime, Interaction] {
        check_launch_refusal(launch_error(err));
    }
}

fn check_launch_refusal(code: &'static str) {
    for ambiguous in [false, true] {
        let dir = TempDir::new("takeover-refusal");
        let root = dir.path();
        let mut grant = release();
        grant.checkpoint.ml_tainted = true;
        persist(root, grant.clone());
        if ambiguous {
            let result = resume(root, &grant, "p", false, |_, _| Err("t3_launch_unconfirmed"));
            assert_eq!(result, Err("t3_launch_unconfirmed"));
            grant = load(root).unwrap().remove(0);
        }
        let result = resume(root, &grant, "p", false, |_, _| {
            assert!(!send_allowed(root, "other").unwrap());
            Err(code)
        });
        assert_eq!(result, Err(code));
        let saved = load(root).unwrap().remove(0);
        assert_eq!(saved.pending_project.is_some(), ambiguous);
        assert_eq!(send_allowed(root, "other").unwrap(), !ambiguous);
        assert_eq!(profile_ready(root, "other").unwrap(), !ambiguous);
    }
}
