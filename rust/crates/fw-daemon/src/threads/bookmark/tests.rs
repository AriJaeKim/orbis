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
fn load_bookmark_fails_closed_on_tampered_json_md_or_collision() {
    let dir = TempDir::new("bookmark-tamper");
    let store = ThreadStore::open(dir.path()).unwrap();
    let key = ThreadKey::parse("main-console").unwrap();
    let saved = store
        .save_bookmark(&key, sample_input("Clean state"), Utc::now())
        .unwrap();

    // Tamper .md mirror -> fail closed.
    let orig_md = fs::read(&saved.markdown_path).unwrap();
    fs::write(&saved.markdown_path, b"# Tampered\n").unwrap();
    assert!(matches!(
        store.load_bookmark(&key),
        Err(StoreError::Corrupt(_))
    ));
    fs::write(&saved.markdown_path, &orig_md).unwrap();
    assert!(store.load_bookmark(&key).unwrap().is_some());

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

    // Restore original JSON, remove .md -> incomplete dual store fails closed.
    fs::write(&saved.json_path, &orig_json).unwrap();
    fs::remove_file(&saved.markdown_path).unwrap();
    assert!(matches!(
        store.load_bookmark(&key),
        Err(StoreError::Corrupt(_))
    ));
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
    assert_eq!(first.custom_markdown_path.as_deref(), Some(custom_path.as_path()));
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
    assert_eq!(
        after_second.matches(MANAGED_SECTION_START).count(),
        1
    );
    assert_eq!(after_second.matches(MANAGED_SECTION_END).count(), 1);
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
        "Ariex/bookmark.md",
        "HeavyPlayToys/bookmark.md",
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
        let err = store
            .commit_auto_clear_with_writers(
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
            )
            .unwrap_err();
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
        assert_eq!(fs::read_to_string(&custom_path).unwrap(), "# Keep untouched\n");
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
