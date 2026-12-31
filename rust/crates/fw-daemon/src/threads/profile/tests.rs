use super::*;
use crate::storage::tests::{RedirectGuard, TempDir};
use serde_json::{Value, json};
use std::fs;

fn patch(value: Value) -> ThreadProfilePatch {
    serde_json::from_value(value).unwrap()
}

#[test]
fn surfaces_are_distinct_and_native_validation_stays_strict() {
    let id = ThreadKey::parse("abc").unwrap();
    assert_eq!(id, ThreadKey::parse("orbis:abc").unwrap());
    assert_eq!(id.storage_key(), "orbis-ba7816bf8f01cfea");
    assert_eq!(
        ThreadKey::parse("t3:abc").unwrap().storage_key(),
        "t3-ba7816bf8f01cfea"
    );
    assert!(ThreadKey::parse("t3:thread:example").is_ok());
    for bad in [
        "",
        "orbis:",
        "t3:",
        "t3:a/b",
        "orbis:CON",
        "t3:a%3Ab",
        "mcp:launch:a",
        "orbis:a:b",
        &"a".repeat(65),
    ] {
        assert!(ThreadKey::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn sparse_settings_and_runtime_survive_reopen_and_independent_writers() {
    let dir = TempDir::new("profile-reopen");
    let now = Utc::now();
    for raw in ["main-console", &format!("t3:mcp:launch:{}", "a".repeat(64))] {
        let key = ThreadKey::parse(raw).unwrap();
        let store = ThreadStore::open(dir.path()).unwrap();
        let other = ThreadStore::open(dir.path()).unwrap();
        let path = dir.path().join("notes.md");
        let p = store
            .patch_thread_profile(
                &key,
                patch(json!({
                    "overrides":{"auto_compact_enabled":false,"custom_bookmark_md_path": path},
                    "bindings":{"branch":"demo","failover_opt_in":false}
                })),
                now,
            )
            .unwrap();
        assert_eq!(p.revision, 1);
        other
            .update_thread_runtime(&key, now, |runtime| {
                runtime.hysteresis_armed = false;
                runtime.observed_tokens = Some(42);
                runtime.token_source = TokenSource::Reported;
                runtime.last_bookmark = Some(now);
            })
            .unwrap();
        let global = ContextPolicy {
            auto_compact_enabled: true,
            auto_restore_enabled: true,
            auto_compact_threshold_pct: 77,
            ..Default::default()
        };
        store.set_context_policy(global.clone()).unwrap();
        drop(store);
        drop(other);
        let store = ThreadStore::open(dir.path()).unwrap();
        let p = store.thread_profile(&key).unwrap();
        assert_eq!(p.revision, 2);
        assert_eq!(p.thread_key, key.as_str());
        assert_eq!(p.runtime.last_bookmark, Some(now));
        assert!(!p.runtime.hysteresis_armed);
        let resolved = effective_policy(&global, Some(&p));
        assert_eq!(
            resolved.overridden_fields,
            ["auto_compact_enabled", "custom_bookmark_md_path"]
        );
        assert!(!resolved.effective_policy.auto_compact_enabled);
        assert!(resolved.effective_policy.auto_restore_enabled);
        assert_eq!(resolved.effective_policy.auto_compact_threshold_pct, 77);
        let reset = store
            .patch_thread_profile(&key, patch(json!({"overrides":null})), now)
            .unwrap();
        assert_eq!(reset.revision, 3);
        assert_eq!(reset.runtime, p.runtime);
        assert_eq!(reset.bindings, p.bindings);
        assert_eq!(
            effective_policy(&global, Some(&reset)).effective_policy,
            global
        );
    }
}

#[test]
fn collision_unknown_fields_and_exhausted_revisions_cannot_be_overwritten() {
    let dir = TempDir::new("profile-collision");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("t3:thread:demo").unwrap();
    let profile = store
        .update_thread_runtime(&key, Utc::now(), |_| {})
        .unwrap();
    let path = store.profile_path(&key);
    for (field, value) in [
        ("thread_key", json!("orbis:demo")),
        ("unknown", json!(true)),
        ("schema_version", json!(2)),
        ("revision", json!(u64::MAX)),
        ("runtime", json!({"unknown":true})),
        ("overrides", json!({"forged":true})),
    ] {
        let mut bad = json!(profile);
        bad[field] = value;
        let bytes = serde_json::to_vec(&bad).unwrap();
        fs::write(&path, &bytes).unwrap();
        if field != "revision" {
            assert!(store.thread_profile(&key).is_err());
        }
        assert!(
            store
                .update_thread_runtime(&key, Utc::now(), |_| {})
                .is_err()
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
}

#[test]
fn redirects_and_unsafe_bookmarks_are_rejected_before_writing() {
    let dir = TempDir::new("profile-paths");
    let target = TempDir::new("profile-target");
    let store = ThreadStore::open(dir.path()).unwrap();
    let link = dir.path().join("sessions").join("profiles");
    let _guard = RedirectGuard::new(link, target.path());
    let key = ThreadKey::parse("main-console").unwrap();
    assert!(store.thread_profile(&key).is_err());
    assert!(
        store
            .update_thread_runtime(&key, Utc::now(), |_| {})
            .is_err()
    );
    assert!(validate_bookmark_path("relative.md").is_err());
    for name in [
        "sessions/profiles/b.md",
        "sessions/../b.md",
        "not.txt",
        "short~1/b.md",
        "COM1/b.md",
        "ASDF/b.md",
        "other/b.md",
        "Other./b.md",
        "aux.md",
        "b:stream.md",
    ] {
        assert!(
            validate_bookmark_path(dir.path().join(name).to_str().unwrap()).is_err(),
            "{name}"
        );
    }
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
}

#[test]
fn runtime_receipts_survive_global_policy_drift() {
    let dir = TempDir::new("profile-drift");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("drift").unwrap();
    let now = Utc::now();
    let settings = || patch(json!({"overrides": {"compact_rearm_pct": 70}}));
    store.patch_thread_profile(&key, settings(), now).unwrap();
    store
        .set_context_policy(ContextPolicy {
            auto_compact_threshold_pct: 65,
            ..Default::default()
        })
        .unwrap();
    assert!(store.patch_thread_profile(&key, settings(), now).is_err());
    store
        .update_thread_runtime(&key, now, |r| r.last_bookmark = Some(now))
        .unwrap();
    let saved = store.thread_profile(&key).unwrap();
    assert_eq!(saved.revision, 2);
    assert_eq!(saved.overrides.compact_rearm_pct, Some(70));
    assert_eq!(saved.runtime.last_bookmark, Some(now));
}

#[test]
fn saved_lifecycle_opt_out_survives_reopening() {
    let dir = crate::storage::tests::TempDir::new("policy-optout");
    let store = ThreadStore::open(dir.path()).unwrap();
    assert_eq!(store.context_policy().unwrap(), ContextPolicy::default());
    let off = ContextPolicy {
        auto_compact_enabled: false,
        auto_clear_enabled: false,
        auto_bookmark_enabled: false,
        auto_restore_enabled: false,
        ..Default::default()
    };
    store.set_context_policy(off.clone()).unwrap();
    let reopened = ThreadStore::open(dir.path()).unwrap();
    assert_eq!(reopened.context_policy().unwrap(), off);
}

#[test]
fn projection_profile_failure_and_interrupted_append_retry_once_after_reopen() {
    check_projection_recovery(true);
}

#[test]
fn tail_recovers_pending_projection_without_snapshot_after_reopen() {
    check_projection_recovery(false);
}

fn check_projection_recovery(with_snapshot: bool) {
    use crate::threads::NewMessage;
    const ID: &str = "thr_projection";
    let root = TempDir::new("paired-user");
    let mut store = ThreadStore::open(root.path()).unwrap();
    // Opening the store eagerly loads Main Console. Exercise the tail reader first.
    crate::threads::tests::new_thread(&store, ID);
    let now = Utc::now();
    let key = ThreadKey::parse(ID).unwrap();
    let (_, initial) = store
        .append_message(
            ID,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "ready".into(),
                partial: false,
                finish_reason: None,
            },
            now,
        )
        .unwrap();
    if with_snapshot {
        store
            .commit_auto_clear(initial.plan_clear("ready", now).unwrap())
            .unwrap();
    }
    let before = store.get_thread(ID).unwrap();
    let prior = store.thread_profile(&key).unwrap();
    let tail = &before.messages.last().unwrap().id;
    let policy = store.context_policy().unwrap();
    let user = store
        .prepare_recorded_user(
            NewMessage {
                id: Some("msg_retry".into()),
                role: "user".into(),
                content: "continue".into(),
                partial: false,
                finish_reason: None,
            },
            None,
            now,
        )
        .unwrap();
    let commit = |s: &ThreadStore| {
        s.commit_projection(
            ID,
            prior.revision,
            &policy,
            Some(tail),
            Some(Projection {
                entries: 1,
                handoff_id: with_snapshot.then(|| tail.clone()),
                summarized: false,
            }),
            prior.runtime.last_bookmark_sha.clone(),
            false,
            false,
            Some(user.clone()),
            now,
        )
    };
    store.fail_profile_write = true;
    assert!(matches!(commit(&store), Err(StoreError::Io(_))));
    drop(store);
    let reopened = ThreadStore::open(root.path()).unwrap();
    assert_eq!(reopened.get_thread(ID).unwrap(), before);
    assert!(reopened.thread_profile(&key).unwrap().runtime.restored_bookmark_sha.is_none());
    assert_eq!(
        reopened.thread_profile(&key).unwrap().revision,
        prior.revision
    );

    // Simulate power loss after the complete line synced, before profile rename.
    storage::atomic_private(&reopened.projection_pending_path(ID), user.id.as_bytes()).unwrap();
    let mut bytes = fs::read(reopened.messages_path(ID)).unwrap();
    serde_json::to_writer(&mut bytes, &user).unwrap();
    bytes.push(b'\n');
    fs::write(reopened.messages_path(ID), bytes).unwrap();
    drop(reopened);
    let mut retry = ThreadStore::open(root.path()).unwrap();
    assert!(retry.projection_pending_path(ID).exists());
    let page = retry.get_thread_tail_limited(ID, 4096, 1, None).unwrap();
    assert_eq!(page.thread.messages, before.messages[before.messages.len() - 1..]);
    assert!(!retry.projection_pending_path(ID).exists());
    assert_eq!(retry.get_thread(ID).unwrap(), before);
    retry.fail_metadata_write = true;
    commit(&retry).unwrap();
    // The other crash window has a committed profile and a stale pending marker.
    storage::atomic_private(&retry.projection_pending_path(ID), user.id.as_bytes()).unwrap();
    drop(retry);
    let saved = ThreadStore::open(root.path()).unwrap();
    let mut expected = before.messages;
    expected.push(user);
    let page = saved.get_thread_tail_limited(ID, 4096, 1, None).unwrap();
    assert_eq!(page.thread.messages, expected[expected.len() - 1..]);
    assert!(!saved.projection_pending_path(ID).exists());
    assert_eq!(saved.get_thread(ID).unwrap().messages, expected);
    let profile = saved.thread_profile(&key).unwrap();
    assert_eq!(profile.revision, prior.revision + 1);
    assert_eq!(profile.runtime.restored_bookmark_sha, prior.runtime.last_bookmark_sha);
    assert_eq!(profile.runtime.prior_compactions, 1);
    assert!(!profile.runtime.hysteresis_armed);
}

#[test]
fn projection_publication_error_after_rename_keeps_synced_user() {
    use crate::threads::{MAIN_CONSOLE_THREAD_ID as ID, NewMessage};
    let root = TempDir::new("projection-dir-sync");
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let key = ThreadKey::parse(ID).unwrap();
    let user = store
        .prepare_recorded_user(
            NewMessage {
                id: Some("msg_committed".into()),
                role: "user".into(),
                content: "continue".into(),
                partial: false,
                finish_reason: None,
            },
            None,
            now,
        )
        .unwrap();
    {
        let _guard = store.thread_lock().unwrap();
        let publish = || {
            store.edit_profile_locked(&key, now, |profile| {
                profile.projection_user = Some(user.id.clone());
                Ok(())
            })?;
            Err(io::Error::other("directory sync failed after rename").into())
        };
        store
            .append_with_profile_locked(ID, user.clone(), None, Some(publish))
            .unwrap();
    }
    assert!(!store.projection_pending_path(ID).exists());
    drop(store);
    let reopened = ThreadStore::open(root.path()).unwrap();
    let profile = reopened.thread_profile(&key).unwrap();
    assert_eq!(profile.projection_user.as_ref(), Some(&user.id));
    assert_eq!(reopened.get_thread(ID).unwrap().messages, [user]);
}

#[test]
fn legacy_saved_thread_overrides_migrate_on_load_without_409() {
    let root = TempDir::new("legacy-thread-overrides");
    let store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    let check = |key: &ThreadKey, name: &str| {
        let loaded = store.thread_profile(key).unwrap();
        let resolved = effective_policy(&store.context_policy().unwrap(), Some(&loaded));
        assert_eq!(
            resolved.effective_policy.validate_persisted(),
            Ok(()),
            "case={name} overrides={:?}",
            loaded.overrides
        );
        loaded
    };
    let mut saved = Vec::new();
    for (name, overrides) in [
        (
            "pair-tok",
            json!({ "auto_compact_threshold_tokens": 155_000, "auto_clear_threshold_tokens": 190_000 }),
        ),
        (
            "one-sided-clear-tok",
            json!({ "auto_clear_threshold_tokens": 190_000 }),
        ),
        (
            "pair-pct",
            json!({ "auto_compact_threshold_pct": 70, "auto_clear_threshold_pct": 92 }),
        ),
        (
            "one-sided-clear-pct",
            json!({ "auto_clear_threshold_pct": 95 }),
        ),
    ] {
        let key = ThreadKey::parse(name).unwrap();
        let profile = store.update_thread_runtime(&key, now, |_| {}).unwrap();
        let mut raw = json!(profile);
        raw["overrides"] = overrides;
        fs::write(store.profile_path(&key), serde_json::to_vec(&raw).unwrap()).unwrap();
        check(&key, name);
        saved.push((name, key, profile));
    }
    let corrupt = root.path().join("sessions/profiles/corrupt.json");
    fs::write(&corrupt, "{").unwrap();

    // The first v3 save writes the upgrade once, without making the observation look newer.
    store.set_context_policy(first_v3.clone()).unwrap();
    for (name, key, before) in &saved {
        let after = check(key, name);
        assert_eq!(after.revision, before.revision + 1, "{name}");
        assert_eq!(after.updated_at, before.updated_at, "{name}");
        let on_disk: Value =
            serde_json::from_slice(&fs::read(store.profile_path(key)).unwrap()).unwrap();
        assert_eq!(on_disk["overrides"], json!(after)["overrides"], "{name}");
    }
    assert_eq!(fs::read(&corrupt).unwrap(), b"{");
    // Later saves leave thread records alone.
    store.set_context_policy(first_v3).unwrap();
    for (name, key, before) in &saved {
        assert_eq!(check(key, name).revision, before.revision + 1, "{name}");
    }
}

#[test]
fn doctor_and_daemon_agree_on_thread_overrides_across_policy_saves() {
    use fw_core::context_precedence::{ContextPrecedencePaths, PrecedenceState, evaluate_from_paths};
    let root = TempDir::new("override-agreement");
    let state = root.path().join("daemon");
    let home = root.path().join("home");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&home).unwrap();
    let store = ThreadStore::open(&state).unwrap();
    let key = ThreadKey::parse("agreement").unwrap();
    let now = Utc::now();
    let write = |overrides: Value| {
        let mut raw = json!(store.update_thread_runtime(&key, now, |_| {}).unwrap());
        raw["overrides"] = overrides;
        fs::write(store.profile_path(&key), raw.to_string()).unwrap();
    };
    let usable = |label: &str| {
        let profile = store.thread_profile(&key).unwrap();
        let daemon = effective_policy(&store.context_policy().unwrap(), Some(&profile))
            .effective_policy
            .validate_persisted()
            .is_ok();
        let paths = ContextPrecedencePaths::discover(Some(root.path()), Some(&state), Some(&home), true);
        let report = evaluate_from_paths(&paths, now);
        assert_eq!(daemon, report.state != PrecedenceState::Blocked, "{label}: {report:?}");
        daemon
    };
    let save = |clear, compact, window| {
        store
            .set_context_policy(ContextPolicy {
                auto_clear_threshold_tokens: clear,
                auto_compact_threshold_tokens: compact,
                context_window_k_tokens: window,
                ..Default::default()
            })
            .unwrap();
    };

    write(json!({"auto_clear_threshold_tokens": 190_000, "auto_compact_threshold_tokens": 155_000}));
    assert!(usable("legacy pair before any save"));
    save(Some(120_000), Some(175_000), None);
    assert!(usable("legacy pair after the first v3 save"));

    // A later, deliberate change is reported rather than silently repaired.
    write(json!({"auto_clear_threshold_tokens": 130_000}));
    assert!(usable("lone clear fits 175K"));
    save(Some(100_000), Some(160_000), None);
    assert!(!usable("lone clear no longer fits 160K"));

    for (overrides, expected) in [
        (json!({"auto_clear_threshold_pct": 80, "auto_compact_threshold_pct": 70}), false),
        (json!({"auto_clear_threshold_pct": 85}), false),
        (json!({"auto_clear_threshold_pct": 84}), true),
        (json!({"auto_compact_threshold_tokens": 110_000}), true),
    ] {
        write(overrides.clone());
        assert_eq!(usable(&overrides.to_string()), expected);
    }
    save(None, None, Some(200));
    for (compact, expected) in [(200_000, false), (199_000, true)] {
        write(json!({"auto_compact_threshold_tokens": compact}));
        assert_eq!(usable(&format!("compact {compact} in a 200K window")), expected);
    }
}

#[test]
fn context_actions_auto_compact_replaces_recent_and_expired_reset_markers() {
    use crate::threads::bookmark::{BookmarkInput, BookmarkSource};
    use fw_core::context_precedence::SNAPSHOT_AND_RECEIPT_WINDOW_SECS;

    for age in [1, SNAPSHOT_AND_RECEIPT_WINDOW_SECS + 1] {
        let root = TempDir::new("compact-after-reset");
        let store = ThreadStore::open(root.path()).unwrap();
        let now = Utc::now();
        let cleared_at = now - chrono::Duration::seconds(age);
        let (_, thread) = store
            .append_project_output_at("demo", "note", "old work", None, cleared_at)
            .unwrap();
        let key = ThreadKey::parse(&thread.id).unwrap();
        store
            .commit_auto_clear(thread.manual_clear(None, cleared_at).unwrap())
            .unwrap();
        let (profile, reset) = store.load_bookmark_with_profile(&key).unwrap();
        let reset = reset.unwrap();
        assert!(reset.is_context_reset());
        let (msg, _) = store
            .append_project_output_at("demo", "note", "new progress", None, now)
            .unwrap();
        store
            .commit_projection_with_alert(
                &thread.id,
                profile.revision,
                &store.context_policy().unwrap(),
                Some(&msg.id),
                Some(Projection {
                    entries: 1,
                    handoff_id: None,
                    summarized: false,
                }),
                None,
                false,
                false,
                None,
                None,
                Some(CompactSnapshotRequest {
                    require_verified: true,
                    input: Some(BookmarkInput::handoff(
                        BookmarkSource::AutoCompact,
                        &msg.content,
                        &msg.id,
                    )),
                }),
                now,
            )
            .unwrap();

        let (profile, latest) = store.load_bookmark_with_profile(&key).unwrap();
        let snapshot = latest.unwrap().bookmark;
        assert_eq!(snapshot.source, BookmarkSource::AutoCompact);
        assert_eq!(snapshot.summary, "new progress");
        assert_ne!(snapshot.content_sha256, reset.bookmark.content_sha256);
        assert_eq!(
            profile.runtime.last_compact_snapshot_sha,
            Some(snapshot.content_sha256)
        );
        assert_eq!(profile.runtime.last_compact_snapshot, Some(now));
    }
}

#[test]
fn backstop_compact_stages_verified_snapshot_reuses_fresh_and_alerts_on_failure() {
    use crate::threads::{
        MAIN_CONSOLE_THREAD_ID as ID, NewMessage,
        bookmark::{BookmarkInput, BookmarkSource},
    };
    let root = TempDir::new("backstop-snap");
    let mut store = ThreadStore::open(root.path()).unwrap();
    let now = Utc::now();
    let key = ThreadKey::parse(ID).unwrap();
    let (_, thread) = store
        .append_message(
            ID,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "important progress state".into(),
                partial: false,
                finish_reason: None,
            },
            now,
        )
        .unwrap();
    let tail = thread.messages.last().unwrap().id.clone();
    let global = store.context_policy().unwrap();

    // 1. No prior bookmark: backstop Compact stages and SHA-verifies a bookmark snapshot.
    let prior = store.thread_profile(&key).unwrap();
    let req = || {
        Some(CompactSnapshotRequest {
            require_verified: true,
            input: Some(BookmarkInput {
                source: BookmarkSource::AutoCompact,
                summary: "important progress state".into(),
                message_id: Some(tail.clone()),
                active_goals: vec![],
                pending_tasks: vec![],
                open_files: vec![],
                key_decisions: vec![],
                next_step: None,
                generation: None,
            }),
        })
    };
    store
        .commit_projection_with_alert(
            ID,
            prior.revision,
            &global,
            Some(&tail),
            Some(Projection {
                entries: 1,
                handoff_id: None,
                summarized: false,
            }),
            None,
            false,
            false,
            None,
            None,
            req(),
            now,
        )
        .unwrap();
    let after1 = store.thread_profile(&key).unwrap();
    let bm1 = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(bm1.bookmark.source, BookmarkSource::AutoCompact);
    assert_eq!(after1.runtime.last_bookmark, Some(now));
    assert_eq!(
        after1.runtime.last_bookmark_sha.as_deref(),
        Some(bm1.bookmark.content_sha256.as_str())
    );
    assert_eq!(after1.runtime.last_compact_snapshot, Some(now));
    assert_eq!(
        after1.runtime.last_compact_snapshot_sha.as_deref(),
        Some(bm1.bookmark.content_sha256.as_str())
    );
    assert_eq!(after1.runtime.last_bookmark_warning, None);

    // 2. Within 10 min with a fresh verified bookmark: reuses existing snapshot without overwriting.
    let t2 = now + chrono::Duration::minutes(2);
    store
        .commit_projection_with_alert(
            ID,
            after1.revision,
            &global,
            Some(&tail),
            Some(Projection {
                entries: 1,
                handoff_id: None,
                summarized: false,
            }),
            None,
            false,
            false,
            None,
            None,
            req(),
            t2,
        )
        .unwrap();
    let after2 = store.thread_profile(&key).unwrap();
    assert_eq!(after2.runtime.last_compact_snapshot, Some(now));
    assert_eq!(
        after2.runtime.last_compact_snapshot_sha.as_deref(),
        Some(bm1.bookmark.content_sha256.as_str())
    );

    // 3. Past 10 min when bookmark write fails: commits Compact with snapshot_failed_backstop_alert.
    let t3 = now + chrono::Duration::minutes(15);
    store.fail_bookmark_write = true;
    store
        .commit_projection_with_alert(
            ID,
            after2.revision,
            &global,
            Some(&tail),
            Some(Projection {
                entries: 1,
                handoff_id: None,
                summarized: false,
            }),
            None,
            false,
            false,
            None,
            None,
            req(),
            t3,
        )
        .unwrap();
    let after3 = store.thread_profile(&key).unwrap();
    assert_eq!(after3.runtime.last_compact, Some(t3));
    assert_eq!(
        after3.runtime.last_bookmark_warning.as_deref(),
        Some("snapshot_failed_backstop_alert")
    );
    assert_eq!(after3.runtime.last_compact_snapshot, None);
    assert_eq!(after3.runtime.last_compact_snapshot_sha, None);
}

#[test]
fn backstop_auto_compact_bookmark_escapes_markers_and_bounds_32kib() {
    use crate::threads::{
        MAX_SUMMARY_BYTES, NewMessage,
        bookmark::{BookmarkInput, BookmarkSource, MANAGED_SECTION_END, MANAGED_SECTION_START},
    };
    const ID: &str = "thr_long_compact_bm";
    let dir = TempDir::new("auto-compact-long-bm");
    let store = ThreadStore::open(dir.path()).unwrap();
    crate::threads::tests::new_thread(&store, ID);
    let now = Utc::now();
    let key = ThreadKey::parse(ID).unwrap();
    // > 32 KiB assistant message containing managed bookmark markers, multibyte UTF-8, and a secret.
    let long_body = format!(
        "Start {MANAGED_SECTION_START} middle {MANAGED_SECTION_END}\npassword: super-secret-val\n{}",
        "progress résumé 🚀 ".repeat(2500)
    );
    assert!(long_body.len() > MAX_SUMMARY_BYTES);
    let (msg, thread) = store
        .append_message(
            ID,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: long_body.clone(),
                partial: false,
                finish_reason: None,
            },
            now,
        )
        .unwrap();
    let global = store.context_policy().unwrap();
    let tail = thread.messages.last().unwrap().id.clone();
    let req = Some(CompactSnapshotRequest {
        require_verified: true,
        input: Some(BookmarkInput {
            source: BookmarkSource::AutoCompact,
            summary: long_body,
            message_id: Some(msg.id),
            active_goals: Vec::new(),
            pending_tasks: Vec::new(),
            open_files: Vec::new(),
            key_decisions: Vec::new(),
            next_step: None,
            generation: None,
        }),
    });
    store
        .commit_projection_with_alert(
            ID,
            0,
            &global,
            Some(&tail),
            Some(Projection {
                entries: 1,
                handoff_id: None,
                summarized: false,
            }),
            None,
            false,
            false,
            None,
            None,
            req,
            now,
        )
        .unwrap();

    let profile = store.thread_profile(&key).unwrap();
    assert_eq!(profile.runtime.last_compact, Some(now));
    assert_eq!(profile.runtime.last_compact_snapshot, Some(now));
    assert!(profile.runtime.last_compact_snapshot_sha.is_some());
    assert_eq!(profile.runtime.last_bookmark_warning, None);

    let bm = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(bm.bookmark.source, BookmarkSource::AutoCompact);
    assert!(bm.bookmark.summary.len() <= MAX_SUMMARY_BYTES);
    assert!(!bm.bookmark.summary.contains(MANAGED_SECTION_START));
    assert!(!bm.bookmark.summary.contains(MANAGED_SECTION_END));
    assert!(bm.bookmark.summary.contains("&lt;!--"));
    assert!(!bm.bookmark.summary.contains("super-secret-val"));
}

#[test]
fn auto_compact_bookmark_survives_redaction_growth_and_boundary_secrets() {
    use crate::threads::{
        MAX_MESSAGE_CONTENT_BYTES, MAX_SUMMARY_BYTES, NewMessage,
        bookmark::{BookmarkInput, BookmarkSource},
    };
    let mut full_size = String::from("status: ready\npassword: x\n");
    full_size.push_str(&"progress line\n".repeat(MAX_MESSAGE_CONTENT_BYTES / 14));
    full_size.truncate(MAX_MESSAGE_CONTENT_BYTES);
    // Every short secret grows when redacted, far past both limits.
    let mut many_secrets = String::from("status: ready\n");
    many_secrets.push_str(&"password: x\n".repeat(MAX_MESSAGE_CONTENT_BYTES / 12));
    many_secrets.truncate(MAX_MESSAGE_CONTENT_BYTES);
    let boundary = "a".repeat(32_756) + "\nx token: super-secret";
    let one_line = "b".repeat(MAX_SUMMARY_BYTES * 2);

    for (id, content, secret) in [
        ("thr_full", full_size, "password: x"),
        ("thr_many", many_secrets, "password: x"),
        ("thr_edge", boundary, "super-secret"),
        ("thr_line", one_line, "super-secret"),
    ] {
        let dir = TempDir::new("auto-compact-redaction");
        let store = ThreadStore::open(dir.path()).unwrap();
        crate::threads::tests::new_thread(&store, id);
        let now = Utc::now();
        let (msg, thread) = store
            .append_message(
                id,
                NewMessage {
                    id: None,
                    role: "assistant".into(),
                    content: content.clone(),
                    partial: false,
                    finish_reason: None,
                },
                now,
            )
            .unwrap();
        store
            .commit_projection_with_alert(
                id,
                0,
                &store.context_policy().unwrap(),
                Some(&thread.messages.last().unwrap().id),
                Some(Projection { entries: 1, handoff_id: None, summarized: false }),
                None,
                false,
                false,
                None,
                None,
                Some(CompactSnapshotRequest {
                    require_verified: true,
                    input: Some(BookmarkInput {
                        source: BookmarkSource::AutoCompact,
                        summary: content,
                        message_id: Some(msg.id),
                        active_goals: Vec::new(),
                        pending_tasks: Vec::new(),
                        open_files: Vec::new(),
                        key_decisions: Vec::new(),
                        next_step: None,
                        generation: None,
                    }),
                }),
                now,
            )
            .unwrap();
        let key = ThreadKey::parse(id).unwrap();
        let runtime = store.thread_profile(&key).unwrap().runtime;
        assert_eq!(runtime.last_bookmark_warning, None, "{id}");
        assert_eq!(runtime.last_compact_snapshot, Some(now), "{id}");
        let summary = store.load_bookmark(&key).unwrap().unwrap().bookmark.summary;
        assert!(summary.len() <= MAX_SUMMARY_BYTES, "{id}: {}", summary.len());
        assert!(summary.len() > MAX_SUMMARY_BYTES / 2, "{id}: {}", summary.len());
        assert!(!summary.contains(secret), "{id}");
    }
}

#[test]
fn legacy_global_and_thread_overrides_accept_valid_updates() {
    let dir = TempDir::new("legacy-override-updates");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("main-console").unwrap();
    let sessions = dir.path().join("sessions");
    let mut global = serde_json::to_value(ContextPolicy::default()).unwrap();
    global["schema_version"] = json!(2);
    global["auto_compact_threshold_tokens"] = json!(150_000);
    global["auto_clear_threshold_tokens"] = json!(180_000);
    std::fs::write(
        sessions.join("context-policy.json"),
        json!({"schema_version": 1, "context_policy": global}).to_string(),
    )
    .unwrap();
    for overrides in [
        json!({"auto_clear_threshold_tokens": 150_000, "auto_compact_threshold_tokens": 155_000}),
        json!({"auto_clear_threshold_tokens": 190_000}),
        json!({"auto_compact_threshold_tokens": 100_000}),
        json!({"auto_compact_threshold_pct": 80, "auto_clear_threshold_pct": 95}),
    ] {
        let mut saved = serde_json::to_value(ThreadProfile::inherited(&key)).unwrap();
        saved["revision"] = json!(1);
        saved["updated_at"] = json!(Utc::now());
        saved["overrides"] = overrides.clone();
        let path = store.profile_path(&key);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, saved.to_string()).unwrap();

        // An unrelated edit, then a new valid pair, both apply to the upgraded record.
        for patch in [
            json!({"overrides": {"auto_bookmark_enabled": true}}),
            json!({"overrides": {
                "auto_clear_threshold_tokens": 110_000,
                "auto_compact_threshold_tokens": 160_000
            }}),
        ] {
            let patch = serde_json::from_value(patch).unwrap();
            let profile = store
                .patch_thread_profile(&key, patch, Utc::now())
                .unwrap_or_else(|e| panic!("{overrides}: {e}"));
            let effective =
                effective_policy(&store.context_policy().unwrap(), Some(&profile)).effective_policy;
            assert_eq!(effective.validate_persisted(), Ok(()), "{overrides}");
        }
    }
}

#[test]
fn oversized_legacy_override_migration_fails_the_save_without_writing() {
    let root = TempDir::new("oversized-legacy-override");
    let store = ThreadStore::open(root.path()).unwrap();
    let key = ThreadKey::parse("near-limit").unwrap();
    let profile = store.update_thread_runtime(&key, Utc::now(), |_| {}).unwrap();
    let mut raw = json!(profile);
    raw["overrides"] = json!({ "auto_clear_threshold_tokens": 190_000 });
    raw["bindings"]["role"] = json!("");
    // Exactly at the 64 KiB cap as saved, so the migrated record cannot fit.
    let padding = 64 * 1024 - raw.to_string().len();
    raw["bindings"]["role"] = json!("r".repeat(padding));
    let path = store.profile_path(&key);
    fs::write(&path, raw.to_string()).unwrap();
    store.thread_profile(&key).unwrap();

    let first_v3 = ContextPolicy {
        auto_clear_threshold_tokens: Some(120_000),
        auto_compact_threshold_tokens: Some(175_000),
        ..Default::default()
    };
    let failure = store.set_context_policy(first_v3).unwrap_err();
    assert!(failure.to_string().contains("profile too large"), "{failure}");
    assert_eq!(fs::read(&path).unwrap(), raw.to_string().into_bytes());
    assert!(!root.path().join("sessions/context-policy.json").exists());
}
