use super::*;

#[test]
fn limited_pages_recheck_edited_logs_and_order_recovered_appends() {
    let root = temp_root("threads-page-recovery");
    let mut store = ThreadStore::open(&root).unwrap();
    let now = fixed_time("2026-12-06T10:01:00Z");
    for id in ["bravo", "alpha", "charlie"] {
        new_thread(&store, id);
        store
            .append_message(id, input("first", "hello".into()), now)
            .unwrap();
    }
    store
        .patch_thread(
            "charlie",
            ThreadPatch {
                pinned: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .patch_thread(
            "bravo",
            ThreadPatch {
                archived: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    for archived in [None, Some(true), Some(false)] {
        let mut expected = store.list_threads().unwrap();
        if let Some(a) = archived {
            expected.retain(|r| r.archived == a);
            expected.sort_by_key(|r| !r.pinned);
        }
        for limit in 0..5 {
            let page = store.list_page(None, archived, Some(limit)).unwrap();
            assert_eq!(page, expected[..expected.len().min(limit)]);
        }
    }
    store.fail_metadata_write = true;
    let (_, saved) = store
        .append_message(
            "charlie",
            input("second", "new".into()),
            now + chrono::Duration::seconds(1),
        )
        .unwrap();
    assert_eq!(store.list_page(None, None, Some(2)).unwrap()[1], saved);
    let log = store.messages_path("bravo");
    let old = fs::read_to_string(&log).unwrap();
    fs::write(&log, old.replace("hello", "world")).unwrap();
    assert_eq!(
        store.get_thread("bravo").unwrap().messages[0].content,
        "world"
    );
    fs::write(&log, old.replace("user", "oops")).unwrap();
    assert!(matches!(
        store.list_page(None, Some(false), Some(1)),
        Err(StoreError::Corrupt(_))
    ));
    let _ = fs::remove_dir_all(root);
}

#[test]
fn scoped_reads_skip_unchanged_unrelated_parses_but_detect_corruption() {
    let root = temp_root("threads-scope");
    let store = ThreadStore::open(&root).unwrap();
    for i in 0..12 {
        let id = format!("t-{i}");
        new_thread(&store, &id);
        store
            .append_message(&id, input("first", "hello".into()), Utc::now())
            .unwrap();
    }
    let store = ThreadStore::open(&root).unwrap();
    for _ in 0..2 {
        assert!(store.list_by_project("other", None).unwrap().is_empty());
        assert_eq!(store.logs.lock().unwrap().parsed, 12);
    }
    fs::write(store.messages_path("t-0"), b"bad").unwrap();
    assert!(store.list_by_project("other", None).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn peer_delegates_filter_before_limiting() {
    let root = temp_root("peer-top-k");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    use crate::workload_balancer::linked::remote_parent;
    let parents = [
        remote_parent("a", "run-0", "old"),
        remote_parent("a", "run-1", "recent"),
        remote_parent("b", "run-2", "recent"),
        "local".into(),
    ];
    for (offset, parent) in parents.iter().map(String::as_str).enumerate() {
        new_thread(&store, parent);
        store
            .create_delegate(
                NewDelegate {
                    id: Some(format!("run-{offset}")),
                    parent_thread_id: parent.into(),
                    provider: "codex".into(),
                    model: "m".into(),
                    worktree: None,
                },
                now + chrono::Duration::seconds(offset as i64),
            )
            .unwrap();
    }
    assert_eq!(store.latest_delegates(1).unwrap()[0].id, "run-3");
    let page = store.latest_peer_delegates(1, "a").unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, "run-1");
    let _ = fs::remove_dir_all(root);
}

#[test]
fn cached_delegates_match_uncached_order_and_refresh_modified_files() {
    let root = temp_root("delegate-cache");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    new_thread(&store, "parent");
    for id in ["run-b", "run-a"] {
        store.create_delegate(
            NewDelegate {
                id: Some(id.into()),
                parent_thread_id: "parent".into(),
                provider: "codex".into(),
                model: "m".into(),
                worktree: None,
            },
            now,
        ).unwrap();
    }
    let expected = store.list_delegates().unwrap();
    assert_eq!(store.latest_delegates(2).unwrap(), expected);
    // A clone shares the cache.
    let clone = || store.clone();
    assert_eq!(clone().latest_delegates(2).unwrap(), expected);
    assert_eq!(store.delegate_cache.lock().unwrap().hits, 2);

    let changed = store.transition_delegate(
        "run-b", DelegateState::Working, Some("updated".into()), now + chrono::Duration::seconds(1),
    ).unwrap();
    assert_eq!(store.latest_delegates(1).unwrap(), vec![changed]);
    assert_eq!(store.delegate_cache.lock().unwrap().hits, 1);

    // Simulate a peer preserving the timestamp and length during replacement.
    let path = store.delegate_path("run-b").unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    let body = fs::read_to_string(&path).unwrap();
    let replaced = body.replace("updated\"", "revised\"");
    assert_ne!(body, replaced);
    assert_eq!(body.len(), replaced.len());
    fs::write(&path, replaced).unwrap();
    fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(modified).unwrap();
    let fresh = store.get_delegate("run-b").unwrap();
    assert_eq!(store.latest_delegates(1).unwrap(), vec![fresh]);
    assert_eq!(store.delegate_cache.lock().unwrap().hits, 1);
    let _ = fs::remove_dir_all(root);
}

#[test]
fn globally_limited_delegates_validate_every_file() {
    let root = temp_root("delegate-top-k");
    let store = ThreadStore::open(&root).unwrap();
    let now = Utc::now();
    new_thread(&store, "parent");
    for id in ["run-b", "run-a", "run-c"] {
        store
            .create_delegate(
                NewDelegate {
                    id: Some(id.into()),
                    parent_thread_id: "parent".into(),
                    provider: "codex".into(),
                    model: "m".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
    }
    let page = store.latest_delegates(1).unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, "run-a");
    fs::write(store.delegates_dir.join("run-c.json"), b"bad").unwrap();
    assert!(store.latest_delegates(1).is_err());
    let _ = fs::remove_dir_all(root);
}

#[test]
fn settlement_controls_limit_recovery_across_reopen() {
    let root = temp_root("threads-settled");
    let store = ThreadStore::open(&root).unwrap();
    new_thread(&store, "example");
    for settled in [true, false] {
        store.patch_thread("example", ThreadPatch {
            settled: Some(settled),
            ..Default::default()
        }).unwrap();
        let reopened = ThreadStore::open(&root).unwrap();
        assert_eq!(reopened.allows_limit_recovery("example", 0), !settled);
    }
    fs::remove_dir_all(root).unwrap();
}
