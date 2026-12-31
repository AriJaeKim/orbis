use super::*;
use crate::{
    context_policy::ContextPolicy,
    storage::tests::{RedirectGuard, TempDir},
    threads::{MAIN_CONSOLE_THREAD_ID, NewMessage, profile::ThreadProfilePatch},
};
use serde_json::json;
use std::fs;

fn sample_input(summary: &str) -> BookmarkInput {
    BookmarkInput {
        source: BookmarkSource::Manual,
        summary: summary.to_owned(),
        message_id: Some("msg_1".into()),
        active_goals: vec!["Ship Wave 1B dual bookmarks".into()],
        pending_tasks: vec!["Verify fail-closed clear abort".into()],
        open_files: vec!["rust/crates/fw-daemon/src/threads/bookmark.rs".into()],
        key_decisions: vec!["Read back every file before returning VerifiedBookmark".into()],
        next_step: Some("Run targeted cargo and python tests".into()),
        generation: None,
    }
}

fn patch(value: serde_json::Value) -> ThreadProfilePatch {
    serde_json::from_value(value).unwrap()
}

fn prepared_auto_clear_thread(root: &Path) -> (ThreadStore, crate::threads::ThreadRecord) {
    let store = ThreadStore::open(root).unwrap();
    let now = Utc::now();
    store
        .set_context_policy(ContextPolicy {
            auto_clear_enabled: true,
            ..Default::default()
        })
        .unwrap();
    let (_, thread) = store
        .append_message(
            MAIN_CONSOLE_THREAD_ID,
            NewMessage {
                id: None,
                role: "assistant".into(),
                content: "Completed Wave 1B stage 1; next is verification.".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    (store, thread)
}

#[test]
fn dual_json_and_md_roundtrip_redacts_secrets_and_verifies_digests() {
    let dir = TempDir::new("bookmark-dual");
    let store = ThreadStore::open(dir.path()).unwrap();
    let now = Utc::now();
    let secret = format!("{}{}", "sk-ant-api03-", "z".repeat(36));

    for raw_key in ["main-console", &format!("t3:mcp:launch:{}", "a".repeat(64))] {
        let key = ThreadKey::parse(raw_key).unwrap();
        assert_eq!(store.load_bookmark(&key).unwrap(), None);

        let mut input = sample_input(&format!("Resume after rotating token {secret}"));
        input.source = BookmarkSource::AutoCompact;
        input.pending_tasks.push(format!("Never leak {secret}"));
        let verified = store.save_bookmark(&key, input, now).unwrap();

        assert_eq!(verified.bookmark.schema_version, BOOKMARK_SCHEMA_VERSION);
        assert_eq!(verified.bookmark.thread_key, key.as_str());
        assert_eq!(verified.bookmark.revision, 1);
        assert_eq!(verified.bookmark.source, BookmarkSource::AutoCompact);
        assert_eq!(verified.bookmark.content_sha256.len(), 64);
        assert!(!verified.bookmark.summary.contains(&secret));
        assert!(!verified.markdown_content.contains(&secret));
        assert!(verified.json_path.is_file());
        assert!(verified.markdown_path.is_file());

        let disk_json = fs::read_to_string(&verified.json_path).unwrap();
        let disk_md = fs::read_to_string(&verified.markdown_path).unwrap();
        assert!(!disk_json.contains(&secret));
        assert!(!disk_md.contains(&secret));
        assert!(disk_md.contains(&verified.bookmark.content_sha256));
        assert_eq!(
            render::sha256_hex(disk_md.as_bytes()),
            verified.markdown_sha256
        );

        let loaded = store.load_bookmark(&key).unwrap().unwrap();
        assert_eq!(loaded.bookmark, verified.bookmark);
        assert_eq!(loaded.markdown_content, verified.markdown_content);
        assert_eq!(loaded.markdown_sha256, verified.markdown_sha256);

        let profile = store.thread_profile(&key).unwrap();
        assert_eq!(profile.runtime.last_bookmark, Some(now));
        assert_eq!(
            profile.runtime.last_bookmark_sha.as_deref(),
            Some(verified.bookmark.content_sha256.as_str())
        );
    }
}

#[test]
fn load_bookmark_repairs_interrupted_markdown_but_rejects_tampered_json_or_collision() {
    let dir = TempDir::new("bookmark-tamper");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("main-console").unwrap();
    let saved = store
        .save_bookmark(&key, sample_input("Clean state"), Utc::now())
        .unwrap();

    // Simulate a crash after publishing JSON with stale Markdown still on disk.
    let orig_md = fs::read(&saved.markdown_path).unwrap();
    fs::write(&saved.markdown_path, b"# Older revision\n").unwrap();
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), saved);
    assert_eq!(fs::read(&saved.markdown_path).unwrap(), orig_md);

    // Tamper .json summary without updating digest -> fail closed.
    let orig_json = fs::read(&saved.json_path).unwrap();
    let mut bad = saved.bookmark.clone();
    bad.summary = "Tampered summary".into();
    fs::write(&saved.json_path, serde_json::to_vec(&bad).unwrap()).unwrap();
    assert!(matches!(
        store.load_bookmark(&key),
        Err(StoreError::Corrupt(_))
    ));

    // Key collision in .json -> fail closed.
    let mut collision = saved.bookmark.clone();
    collision.thread_key = "orbis:other-thread".into();
    collision.content_sha256 = render::compute_content_sha256(&collision).unwrap();
    fs::write(&saved.json_path, serde_json::to_vec(&collision).unwrap()).unwrap();
    assert!(matches!(
        store.load_bookmark(&key),
        Err(StoreError::Corrupt(_))
    ));

    // A first publication may have no Markdown at all.
    fs::write(&saved.json_path, &orig_json).unwrap();
    fs::remove_file(&saved.markdown_path).unwrap();
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), saved);
    assert_eq!(fs::read(&saved.markdown_path).unwrap(), orig_md);
    assert_eq!(
        store
            .save_bookmark(&key, sample_input("retry"), Utc::now())
            .unwrap()
            .bookmark
            .revision,
        2
    );
}

#[test]
fn custom_md_preserves_authored_content_and_appends_when_markers_absent() {
    let dir = TempDir::new("bookmark-custom-md");
    let custom_dir = TempDir::new("bookmark-custom-notes");
    let custom_path = custom_dir.path().join("ELNATH_BOOKMARK.md");
    let header = "# Human Notes\n\nKeep this header verbatim.\r\n";
    let footer = "\n## Personal Footer\nDo not touch this section.\n";
    fs::write(&custom_path, header).unwrap();

    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("t3:thread:custom-md").unwrap();
    let now = Utc::now();
    store
        .patch_thread_profile(
            &key,
            patch(json!({
                "overrides": {
                    "custom_bookmark_md_path": custom_path.to_string_lossy()
                }
            })),
            now,
        )
        .unwrap();

    // First save: markers absent -> append cleanly at EOF.
    let first = store
        .save_bookmark(&key, sample_input("First checkpoint"), now)
        .unwrap();
    assert_eq!(
        first.custom_markdown_path.as_deref(),
        Some(custom_path.as_path())
    );
    let after_first = fs::read_to_string(&custom_path).unwrap();
    assert!(after_first.starts_with(header));
    assert!(after_first.contains(MANAGED_SECTION_START));
    assert!(after_first.contains(MANAGED_SECTION_END));
    assert!(after_first.contains("First checkpoint"));

    // User adds authored content below the managed section.
    let with_footer = format!("{after_first}{footer}");
    fs::write(&custom_path, &with_footer).unwrap();

    // Second save: updates ONLY the delimited managed section, leaving header & footer byte-exact.
    let second = store
        .save_bookmark(&key, sample_input("Second checkpoint"), now)
        .unwrap();
    assert_eq!(second.bookmark.revision, 2);
    let after_second = fs::read_to_string(&custom_path).unwrap();
    assert!(after_second.starts_with(header));
    assert!(after_second.ends_with(footer));
    assert!(!after_second.contains("First checkpoint"));
    assert!(after_second.contains("Second checkpoint"));
    assert_eq!(after_second.matches(MANAGED_SECTION_START).count(), 1);
    assert_eq!(after_second.matches(MANAGED_SECTION_END).count(), 1);
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), second);
    fs::write(&custom_path, &after_first).unwrap();
    assert!(
        store
            .load_bookmark(&key)
            .unwrap()
            .unwrap()
            .custom_markdown_path
            .is_none()
    );
    fs::remove_file(&custom_path).unwrap();
    assert!(
        store
            .restore_bookmark(&key, None, now)
            .unwrap()
            .paths
            .custom_markdown_path
            .is_none()
    );
}

#[test]
fn custom_md_rejects_malformed_markers_and_unsafe_paths() {
    let dir = TempDir::new("bookmark-custom-reject");
    let custom_dir = TempDir::new("bookmark-custom-bad");
    let custom_path = custom_dir.path().join("broken.md");
    let original = format!("# Notes\n{MANAGED_SECTION_START}\nunclosed section\n");
    fs::write(&custom_path, &original).unwrap();

    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("main-console").unwrap();
    let now = Utc::now();
    store
        .patch_thread_profile(
            &key,
            patch(json!({
                "overrides": {
                    "custom_bookmark_md_path": custom_path.to_string_lossy()
                }
            })),
            now,
        )
        .unwrap();

    assert!(matches!(
        store.save_bookmark(&key, sample_input("Should fail"), now),
        Err(StoreError::Corrupt(_))
    ));
    assert_eq!(fs::read_to_string(&custom_path).unwrap(), original);
    assert!(!store.bookmark_json_path(&key).exists());

    // Reject bookmark content trying to inject managed markers.
    let mut bad_input = sample_input("Safe summary");
    bad_input.next_step = Some(format!("inject {MANAGED_SECTION_END}"));
    assert!(matches!(
        store.save_bookmark(&key, bad_input, now),
        Err(StoreError::InvalidInput(_))
    ));

    // Reject unsafe/traversal/forbidden paths directly via prepare_custom_mirror.
    let dummy = ThreadBookmark {
        schema_version: BOOKMARK_SCHEMA_VERSION,
        thread_key: key.as_str().into(),
        generation: 0,
        revision: 1,
        saved_at: now.to_rfc3339(),
        source: BookmarkSource::Manual,
        message_id: None,
        summary: "ok".into(),
        active_goals: vec![],
        pending_tasks: vec![],
        open_files: vec![],
        key_decisions: vec![],
        next_step: None,
        content_sha256: "0".repeat(64),
    };
    for bad_rel in [
        "../escape.md",
        "short~1/bookmark.md",
        "COM1/bookmark.md",
        "asdf/bookmark.md",
        "Other/bookmark.md",
        "not_markdown.txt",
        "missing_parent/bookmark.md",
        "sessions/bookmarks/collide.md",
    ] {
        let candidate = dir.path().join(bad_rel);
        assert!(
            store
                .prepare_custom_mirror(candidate.to_str().unwrap(), &dummy)
                .is_err(),
            "expected rejection for {bad_rel}"
        );
    }

    for name in ["ClAuDe.md", "AGENTS.md", "gemini.md", "absent/notes.md"] {
        let path = custom_dir.path().join(name);
        assert!(matches!(
            store.prepare_custom_mirror(path.to_str().unwrap(), &dummy),
            Err(StoreError::InvalidInput(_))
        ));
    }
    #[cfg(windows)]
    assert!(
        store
            .prepare_custom_mirror(
                dir.path().join("SESSIONS/test.md").to_str().unwrap(),
                &dummy
            )
            .is_err()
    );
    // Reject redirected custom parent directory (junction/symlink).
    let target = TempDir::new("bookmark-redir-target");
    let link = custom_dir.path().join("linked");
    let _guard = RedirectGuard::new(link.clone(), target.path());
    let redirected = link.join("notes.md");
    assert!(
        store
            .prepare_custom_mirror(redirected.to_str().unwrap(), &dummy)
            .is_err()
    );
}

#[test]
fn fail_closed_clear_aborts_on_bookmark_write_failure_and_leaves_thread_untouched() {
    for failing_target in [
        BookmarkWriteTarget::CanonicalJson,
        BookmarkWriteTarget::CanonicalMarkdown,
        BookmarkWriteTarget::CustomMarkdown,
    ] {
        let dir = TempDir::new("clear-abort-inject");
        let custom_dir = TempDir::new("clear-abort-custom");
        let custom_path = custom_dir.path().join("notes.md");
        fs::write(&custom_path, "# Keep untouched\n").unwrap();

        let (store, before) = prepared_auto_clear_thread(dir.path());
        let key = ThreadKey::parse(&before.id).unwrap();
        let now = Utc::now();
        store
            .patch_thread_profile(
                &key,
                patch(json!({
                    "overrides": {
                        "custom_bookmark_md_path": custom_path.to_string_lossy()
                    }
                })),
                now,
            )
            .unwrap();

        let plan = before
            .plan_clear("Completed Wave 1B stage 1; next is verification.", now)
            .unwrap();
        let result = store.commit_auto_clear_with_writers(
            plan,
            |target, path, bytes| {
                if target == failing_target {
                    Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "injected write failure",
                    ))
                } else {
                    default_bookmark_writer(target, path, bytes)
                }
            },
            |path, bytes| crate::storage::atomic(path, bytes, None),
        );
        if failing_target == BookmarkWriteTarget::CustomMarkdown {
            assert!(result.unwrap().paths.custom_markdown_path.is_none());
            let runtime = store.thread_profile(&key).unwrap().runtime;
            assert_eq!(runtime.generation, 1);
            assert!(runtime.last_bookmark_warning.is_some());
            assert!(runtime.last_clear_blocked_reason.is_none());
            assert_eq!(
                fs::read_to_string(&custom_path).unwrap(),
                "# Keep untouched\n"
            );
            continue;
        }
        let err = result.unwrap_err();
        assert!(
            matches!(err, StoreError::Io(_)),
            "unexpected error for {failing_target:?}: {err}"
        );

        // Context clear MUST be aborted and transcript + clear_events untouched!
        let after = store.get_thread(&before.id).unwrap();
        assert_eq!(after, before);
        assert!(after.clear_events.is_empty());

        // Runtime records clear_blocked_reason and does NOT advance clear/generation.
        let profile = store.thread_profile(&key).unwrap();
        assert_eq!(profile.runtime.generation, 0);
        assert_eq!(profile.runtime.last_clear, None);
        assert!(profile.runtime.last_clear_blocked_reason.is_some());

        // Canonical store rolled back cleanly with no half-written orphan files.
        assert_eq!(store.load_bookmark(&key).unwrap(), None);
        assert_eq!(
            fs::read_to_string(&custom_path).unwrap(),
            "# Keep untouched\n"
        );
    }
}

#[test]
fn fail_closed_clear_aborts_on_unwritable_bookmarks_dir_and_succeeds_when_repaired() {
    let dir = TempDir::new("clear-abort-fs");
    let (store, before) = prepared_auto_clear_thread(dir.path());
    let key = ThreadKey::parse(&before.id).unwrap();
    let now = Utc::now();

    // Replace sessions/bookmarks with a regular file so bookmark dir creation fails closed.
    let bookmarks_dir = store.bookmarks_dir();
    fs::write(&bookmarks_dir, b"blocker").unwrap();
    let plan = before
        .plan_clear("Completed Wave 1B stage 1; next is verification.", now)
        .unwrap();
    assert!(store.commit_auto_clear(plan).is_err());
    assert_eq!(store.get_thread(&before.id).unwrap(), before);
    let blocked = store.thread_profile(&key).unwrap();
    assert_eq!(blocked.runtime.generation, 0);
    assert_eq!(blocked.runtime.last_clear, None);
    assert!(blocked.runtime.last_clear_blocked_reason.is_some());

    // Remove blocker and retry: full 6-step clear transaction succeeds.
    fs::remove_file(&bookmarks_dir).unwrap();
    let plan = before
        .plan_clear("Completed Wave 1B stage 1; next is verification.", now)
        .unwrap();
    let bundle = store.commit_auto_clear(plan).unwrap();
    assert_eq!(bundle.thread_key, key.as_str());
    assert_eq!(bundle.generation, 1);
    assert_eq!(bundle.bookmark.source, BookmarkSource::AutoClear);
    assert!(bundle.restore_prompt.contains(&bundle.content_sha256));

    let after_clear = store.get_thread(&before.id).unwrap();
    assert_eq!(after_clear.clear_events.len(), 1);
    assert!(after_clear.verified_history().unwrap().1);

    let profile = store.thread_profile(&key).unwrap();
    assert_eq!(profile.runtime.generation, 1);
    assert_eq!(profile.runtime.last_clear, Some(now));
    assert_eq!(
        profile.runtime.last_bookmark_sha.as_deref(),
        Some(bundle.content_sha256.as_str())
    );
    assert_eq!(profile.runtime.last_clear_blocked_reason, None);

    // Restore records last_restore_sha and rejects stale SHA precondition.
    let restored = store
        .restore_bookmark(&key, Some(&bundle.content_sha256), now)
        .unwrap();
    assert_eq!(restored.content_sha256, bundle.content_sha256);
    assert_eq!(
        restored.last_restore_sha.as_deref(),
        Some(bundle.content_sha256.as_str())
    );
    let after_restore = store.thread_profile(&key).unwrap();
    assert_eq!(
        after_restore.runtime.last_restore_sha.as_deref(),
        Some(bundle.content_sha256.as_str())
    );
    assert_eq!(
        after_restore.runtime.restored_bookmark_sha.as_deref(),
        Some(bundle.content_sha256.as_str())
    );
    assert!(matches!(
        store.restore_bookmark(&key, Some(&"0".repeat(64)), now),
        Err(StoreError::HistoryChanged)
    ));
}

#[test]
fn auto_clear_escapes_quoted_markers_and_rolls_back_all_files_on_audit_failure() {
    let root = TempDir::new("bookmark-audit");
    let notes = TempDir::new("bookmark-audit-notes");
    let path = notes.path().join("notes.md");
    let (store, thread) = prepared_auto_clear_thread(root.path());
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = Utc::now();
    store
        .patch_thread_profile(
            &key,
            patch(json!({"overrides":{"custom_bookmark_md_path":path}})),
            now,
        )
        .unwrap();
    let quoted = format!("Document {MANAGED_SECTION_START} then {MANAGED_SECTION_END}");
    let plan = || thread.plan_clear(&quoted, now).unwrap();
    let fail = || {
        store.commit_auto_clear_with_writers(plan(), default_bookmark_writer, |_, _| {
            Err(io::Error::other("audit failure"))
        })
    };
    assert!(fail().is_err());
    assert!(!path.exists());
    assert!(store.load_bookmark(&key).unwrap().is_none());
    fs::write(&path, "authored text").unwrap();
    let first = store
        .save_bookmark(&key, sample_input("before"), now)
        .unwrap();
    let original = fs::read(&path).unwrap();
    assert!(fail().is_err());
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), first);
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(
        store
            .thread_profile(&key)
            .unwrap()
            .runtime
            .last_clear_blocked_reason
            .is_some()
    );
    let bundle = store.commit_auto_clear(plan()).unwrap();
    assert!(bundle.bookmark.summary.contains("orbis:bookmark:start"));
    assert!(!bundle.bookmark.summary.contains(MANAGED_SECTION_END));
    let text = fs::read_to_string(path).unwrap();
    assert_eq!(text.matches(MANAGED_SECTION_START).count(), 1);
    assert_eq!(text.matches(MANAGED_SECTION_END).count(), 1);
}

#[test]
fn bookmark_manual_clear_verifies_pair_before_replacing_history() {
    let root = TempDir::new("bookmark-manual");
    let (store, thread) = prepared_auto_clear_thread(root.path());
    let key = ThreadKey::parse(&thread.id).unwrap();
    let clear = || {
        store.clear_with_handoff(
            &thread.id,
            &thread.messages.last().unwrap().id,
            "Current work",
            Utc::now(),
        )
    };
    fs::write(store.bookmarks_dir(), "blocked").unwrap();
    assert!(clear().is_err());
    assert_eq!(store.get_thread(&thread.id).unwrap(), thread);
    fs::remove_file(store.bookmarks_dir()).unwrap();
    let after = clear().unwrap();
    let saved = store.load_bookmark(&key).unwrap().unwrap();
    assert_eq!(
        saved.bookmark.message_id.as_ref(),
        Some(&after.messages[0].id)
    );
    assert_eq!(saved.bookmark.summary, "Current work");
    assert_eq!(saved.bookmark.generation, 1);
}

#[test]
fn bookmark_rejects_bad_envelope_even_with_recomputed_digest_and_accepts_escaped_summary() {
    let root = TempDir::new("bookmark-envelope");
    let store = ThreadStore::open(root.path()).unwrap();
    let key = ThreadKey::parse("thr_envelope").unwrap();
    let summary = "\"".repeat(crate::threads::MAX_SUMMARY_BYTES);
    let saved = store
        .save_bookmark(&key, sample_input(&summary), Utc::now())
        .unwrap();
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), saved);
    for timestamp in [true, false] {
        let mut bad = saved.bookmark.clone();
        if timestamp {
            bad.saved_at = "invalid".into();
        } else {
            bad.message_id = Some("../bad".into());
        }
        bad.content_sha256 = render::compute_content_sha256(&bad).unwrap();
        assert!(matches!(
            verify_bookmark_envelope(&key, &bad),
            Err(StoreError::Corrupt(_))
        ));
    }
}

#[test]
fn bookmark_reuse_removes_native_files_only() {
    let root = TempDir::new("bookmark-delete");
    let store = ThreadStore::open(root.path()).unwrap();
    let key = ThreadKey::parse("thr_reused").unwrap();
    let now = Utc::now();
    let create = || {
        store
            .create_thread(
                crate::threads::NewThread {
                    id: Some("thr_reused".into()),
                    title: "demo".into(),
                    provider: "bonsai".into(),
                    model: "demo".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap()
    };
    let save = || {
        store
            .save_bookmark(&key, sample_input("older incarnation"), now)
            .unwrap()
    };
    let seed = || {
        let prior = save();
        store.restore_bookmark(&key, None, now).unwrap();
        store
            .update_thread_runtime(&key, now, |runtime| {
                runtime.generation = 7;
                runtime.observed_tokens = Some(42);
            })
            .unwrap();
        prior
    };
    let check_reset = || {
        let runtime = store.thread_profile(&key).unwrap().runtime;
        assert_eq!(runtime.generation, 0);
        assert!(runtime.last_bookmark_sha.is_none() && runtime.last_restore_sha.is_none());
        assert!(runtime.restored_bookmark_sha.is_none());
        assert!(runtime.last_bookmark.is_none() && runtime.last_restore.is_none());
        assert_eq!(runtime.observed_tokens, Some(42));
    };
    seed();
    create();
    check_reset();
    assert!(store.load_bookmark(&key).unwrap().is_none());
    let prior = seed();
    store.delete_thread("thr_reused").unwrap();
    check_reset();
    assert!(!prior.json_path.exists() && !prior.markdown_path.exists());
    create();
    assert!(store.load_bookmark(&key).unwrap().is_none());
}

#[test]
fn manual_bookmark_profile_failure_restores_authored_and_canonical_bytes() {
    let root = TempDir::new("bookmark-profile");
    let notes = TempDir::new("bookmark-profile-custom");
    let path = notes.path().join("notes.md");
    let (store, thread) = prepared_auto_clear_thread(root.path());
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = Utc::now();
    store
        .patch_thread_profile(
            &key,
            patch(json!({"overrides":{"custom_bookmark_md_path":path}})),
            now,
        )
        .unwrap();
    let saved = store.save_bookmark(&key, sample_input("old"), now).unwrap();
    let custom = fs::read(&path).unwrap();
    {
        let _lock = store.thread_lock().unwrap();
        let result =
            store.save_manual_locked(&key, sample_input("new"), now, |target, path, bytes| {
                if target == BookmarkWriteTarget::CustomMarkdown {
                    default_bookmark_writer(target, path, bytes)?;
                    return Err(io::Error::other("error after rename"));
                }
                default_bookmark_writer(target, path, bytes)
            });
        assert!(result.is_err());
    }
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), saved);
    assert_eq!(fs::read(&path).unwrap(), custom);
    let profile_path = root
        .path()
        .join("sessions/profiles")
        .join(format!("{}.json", key.storage_key()));
    let mut profile = store.thread_profile(&key).unwrap();
    profile.revision = u64::MAX;
    fs::write(profile_path, serde_json::to_vec(&profile).unwrap()).unwrap();
    assert!(store.save_bookmark(&key, sample_input("new"), now).is_err());
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), saved);
    assert_eq!(fs::read(path).unwrap(), custom);
    assert!(
        store
            .commit_auto_clear(thread.plan_clear("new", now).unwrap())
            .is_err()
    );
    assert_eq!(store.get_thread(&thread.id).unwrap(), thread);
}

#[test]
fn auto_clear_post_commit_profile_failure_keeps_prompt_and_recovers_generation() {
    let root = crate::storage::tests::TempDir::new("clear-runtime");
    let (store, before) = prepared_auto_clear_thread(root.path());
    let profiles = root.path().join("sessions/profiles");
    let plan = before.plan_clear("first", Utc::now()).unwrap();
    let bundle = store
        .commit_auto_clear_with_writers(plan, default_bookmark_writer, |path, bytes| {
            storage::atomic(path, bytes, None)?;
            fs::write(&profiles, "block profile writes")
        })
        .unwrap();
    assert_eq!(bundle.generation, 1);
    fs::remove_file(profiles).unwrap();
    let recovered = store.get_thread(&before.id).unwrap();
    assert_eq!(recovered.clear_events.len(), 1);
    let next = store
        .commit_auto_clear(recovered.plan_clear("next", Utc::now()).unwrap())
        .unwrap();
    assert_eq!(next.generation, 2);
}

#[test]
fn custom_mirror_rollback_preserves_concurrent_edits_and_deletion() {
    let root = TempDir::new("bookmark-concurrent");
    let notes = TempDir::new("bookmark-concurrent-notes");
    let path = notes.path().join("notes.md");
    let (store, thread) = prepared_auto_clear_thread(root.path());
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = Utc::now();
    store
        .set_context_policy(ContextPolicy {
            custom_bookmark_md_path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    let _lock = store.thread_lock().unwrap();
    for change in ["before", "edit", "delete"] {
        fs::write(&path, "author").unwrap();
        let mut expected = None;
        let result =
            store.save_manual_locked(&key, sample_input("new"), now, |target, dest, bytes| {
                default_bookmark_writer(target, dest, bytes)?;
                match (target, change) {
                    (BookmarkWriteTarget::CanonicalMarkdown, "before") => {
                        // Another editor publishes identical bytes before the custom write.
                        let record =
                            serde_json::from_slice(&fs::read(store.bookmark_json_path(&key))?)
                                .unwrap();
                        let copy = store
                            .prepare_custom_mirror(path.to_str().unwrap(), &record)
                            .unwrap();
                        fs::write(&path, &copy.bytes)?;
                        expected = Some(copy.bytes);
                    }
                    (BookmarkWriteTarget::CustomMarkdown, "edit") => {
                        fs::write(dest, "concurrent edit")?;
                        expected = Some(b"concurrent edit".to_vec());
                    }
                    (BookmarkWriteTarget::CustomMarkdown, "delete") => fs::remove_file(dest)?,
                    (BookmarkWriteTarget::CustomMarkdown, _) => panic!("unexpected write"),
                    _ => {}
                }
                Ok(())
            });
        assert!(matches!(result, Err(StoreError::HistoryChanged)));
        assert_eq!(fs::read(&path).ok(), expected);
        assert!(store.load_bookmark_locked(&key).unwrap().is_none());
    }
}

#[test]
fn auto_clear_warns_when_global_mirror_goes_offline_but_restore_still_works() {
    let root = TempDir::new("bookmark-offline");
    let notes = TempDir::new("bookmark-offline-notes");
    let path = notes.path().join("notes.md");
    let (store, thread) = prepared_auto_clear_thread(root.path());
    let key = ThreadKey::parse(&thread.id).unwrap();
    let now = Utc::now();
    let policy = store
        .set_context_policy(ContextPolicy {
            auto_clear_enabled: true,
            custom_bookmark_md_path: Some(path.to_string_lossy().into_owned()),
            ..Default::default()
        })
        .unwrap();
    let prior = store
        .save_bookmark(&key, sample_input("before"), now)
        .unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(store.set_context_policy(policy).is_err());
    assert!(
        store
            .thread_context_policy(&thread.id)
            .unwrap()
            .auto_clear_enabled
    );
    assert!(
        store
            .save_bookmark(&key, sample_input("blocked"), now)
            .is_err()
    );
    let restored = store.restore_bookmark(&key, None, now).unwrap();
    assert_eq!(restored.bookmark, prior.bookmark);
    assert!(restored.paths.custom_markdown_path.is_none());
    store
        .commit_auto_clear(thread.plan_clear("new", now).unwrap())
        .unwrap();
    let runtime = store.thread_profile(&key).unwrap().runtime;
    assert_eq!(
        runtime.last_bookmark_warning.as_deref(),
        Some(transaction::MIRROR_WARNING)
    );
    assert!(path.is_dir());
}

#[test]
fn context_actions_t3_clean_marker_tolerates_offline_mirror_and_rolls_back_on_profile_failure() {
    let root = TempDir::new("t3-clear-marker");
    let notes = TempDir::new("t3-clear-mirror");
    let path = notes.path().join("notes.md");
    let mut store = ThreadStore::open(root.path()).unwrap();
    let key = ThreadKey::parse("t3:mcp:1").unwrap();
    let now = Utc::now();
    store.patch_thread_profile(&key, patch(json!({"overrides":{"custom_bookmark_md_path":path}})), now).unwrap();
    let prior = store.save_bookmark(&key, sample_input("original"), now).unwrap();
    let mirror = fs::read(&path).unwrap();
    store.fail_profile_write = true;
    let digest = Some(prior.bookmark.content_sha256.as_str());
    assert!(store.confirm_t3_clear(&key, None, digest, "r:1", now).is_err());
    assert_eq!(store.load_bookmark(&key).unwrap().unwrap(), prior);
    assert_eq!(fs::read(&path).unwrap(), mirror);
    store.fail_profile_write = false;
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    store.confirm_t3_clear(&key, None, digest, "r:1", now).unwrap();
    let (profile, latest) = store.load_bookmark_with_profile(&key).unwrap();
    assert_eq!(profile.runtime.last_bookmark_warning.as_deref(), Some(transaction::MIRROR_WARNING));
    assert_eq!(latest.unwrap().bookmark.summary, crate::threads::ThreadRecord::reset_marker());
}
