#[test]
fn watch_is_idempotent_and_validates_inputs() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let (watcher, _) = watcher(gh.clone());
    let first = watcher.watch(URL, Some("thr_parent"), now()).unwrap();
    assert_eq!(first["created"], true);
    assert_eq!(first["watching"], true);
    assert_eq!(first["snapshot"]["checks"]["overall"], "pending");
    let again = watcher
        .watch(
            "https://github.com/acme/widgets/pull/42/",
            Some("thr_parent"),
            now(),
        )
        .unwrap();
    assert_eq!(again["created"], false);
    assert_eq!(again["id"], first["id"]);
    assert_eq!(
        *lock(&gh.view_calls),
        1,
        "idempotent watch must not re-poll"
    );
    // A different thread watching the same PR is a separate watch.
    watcher.watch(URL, None, now()).unwrap();
    assert_eq!(watcher.len(), 2);
    assert_eq!(watcher.list()["count"], 2);

    assert_eq!(
        watcher.watch("nope", None, now()).unwrap_err().code,
        "invalid_pr_url"
    );
    assert_eq!(
        watcher.watch(URL, Some("../x"), now()).unwrap_err().code,
        "invalid_thread_id"
    );
    assert_eq!(watcher.unwatch("pr_missing").unwrap_err().status, 404);
    let id = first["id"].as_str().unwrap();
    assert_eq!(watcher.unwatch(id).unwrap()["watching"], false);
    assert_eq!(watcher.len(), 1);
}

#[test]
fn watch_reports_already_merged_pr_without_storing() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("MERGED", "a", passing(), "APPROVED")));
    let (watcher, inbox) = watcher(gh);
    let body = watcher.watch(URL, Some("thr_parent"), now()).unwrap();
    assert_eq!(body["watching"], false);
    assert_eq!(body["last_event"], "merged");
    assert!(watcher.is_empty());
    assert_eq!(inbox.latest_sequence(), 0);
}

#[test]
fn watch_fails_closed_when_gh_is_missing() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Err(GhError::Unavailable));
    let (watcher, _) = watcher(gh);
    let err = watcher.watch(URL, None, now()).unwrap_err();
    assert_eq!((err.status, err.code), (503, "gh_unavailable"));
    assert!(watcher.is_empty());
}

#[test]
fn watch_limit_is_enforced() {
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let (watcher, _) = watcher(gh);
    for i in 0..MAX_WATCHES {
        watcher.watch(URL, Some(&format!("thr{i}")), now()).unwrap();
    }
    assert_eq!(
        watcher
            .watch(URL, Some("thr_over"), now())
            .unwrap_err()
            .code,
        "watch_limit_reached"
    );
}

#[test]
fn engine_limit_counts_distinct_pull_requests() {
    let dir = temp_root("watch-engine-limits");
    let toggles = crate::toggles::ToggleStore::new(&dir);
    let patch = serde_json::from_value(json!({"engine_settings":{
        "disk_free_gb":50,"tailscale_enabled":false,"tailscale_hosts":"","phone_https_bridge":false,
        "parallel_streams":null,"slot_refill":{"enabled":false,"min_active_streams":1},
        "limits":{"max_concurrent_agents":1,"max_open_prs":1,"max_backlog_items":1}
    }}))
    .unwrap();
    toggles
        .apply_patch(&patch, Utc::now().timestamp_millis())
        .unwrap();
    // Count distinct PRs while allowing a second parent to follow an existing watch.
    let gh = Arc::new(FakeGh::default());
    let other = "https://github.com/acme/widgets/pull/43";
    for url in [URL, URL, other] {
        gh.push_view(url, Ok(view("OPEN", "a", vec![], "")));
    }
    let watcher = PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(&dir)).unwrap();
    watcher.watch(URL, Some("thr_a"), Utc::now()).unwrap();
    watcher.watch(URL, Some("thr_b"), Utc::now()).unwrap();
    assert_eq!(
        watcher.watch(other, None, Utc::now()).unwrap_err().code,
        "open_pr_limit_reached"
    );
}

#[test]
fn conflict_and_repeat_review_wake_only_the_owner_across_restart() {
    let root = temp_root("pr-conflict");
    let gh = Arc::new(FakeGh::default());
    let mut current = view("OPEN", "a", pending(), "");
    current["latestReviews"] = json!([{
        "author":{"login":"octo"}, "state":"COMMENTED", "id":"R1"
    }]);
    gh.push_view(URL, Ok(current.clone()));
    current["mergeStateStatus"] = json!("DIRTY");
    current["latestReviews"][0]["id"] = json!("R2");
    gh.push_view(URL, Ok(current));
    let inbox = Arc::new(WakeInbox::new());
    let first = PrWatcher::new(gh.clone(), inbox.clone(), Some(&root)).unwrap();
    first.watch(URL, Some("thr_parent"), now()).unwrap();
    drop(first);
    let resumed = PrWatcher::new(gh, inbox.clone(), Some(&root)).unwrap();
    assert_eq!(resumed.tick(now()).wakes, 2);
    assert_eq!(resumed.tick(now()).wakes, 0);
    let events = inbox.events_for("thr_parent");
    assert_eq!(events[0].payload["event"], "conflict");
    assert_eq!(events[0].payload["merge_state"], "DIRTY");
    assert_eq!(events[1].payload["event"], "review_changed");
    assert!(inbox.events_for("thr_other").is_empty());
    drop(resumed);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn watches_persist_across_restarts() {
    let root = temp_root("pr-watch");
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let inbox = Arc::new(WakeInbox::new());
    let first = PrWatcher::new(gh.clone(), inbox.clone(), Some(&root)).unwrap();
    let id = first.watch(URL, Some("thr_parent"), now()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let reopened = PrWatcher::new(gh.clone(), inbox.clone(), Some(&root)).unwrap();
    assert_eq!(reopened.len(), 1);
    assert_eq!(reopened.list()["watches"][0]["id"], id.as_str());
    reopened.unwatch(&id).unwrap();
    assert!(PrWatcher::new(gh, inbox, Some(&root)).unwrap().is_empty());
    std::fs::write(root.join(STATE_FILE), b"{not json").unwrap();
    assert!(PrWatcher::new(Arc::new(FakeGh::default()), Arc::new(WakeInbox::new()), Some(&root)).is_err());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn failed_state_replace_preserves_live_watches() {
    let root = temp_root("watch-write-failure");
    let gh = Arc::new(FakeGh::default());
    let watcher = PrWatcher::new(gh.clone(), Arc::new(WakeInbox::new()), Some(&root)).unwrap();
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    gh.push_view(URL, Ok(view("MERGED", "a", passing(), "")));
    let path = root.join(STATE_FILE);
    std::fs::create_dir(&path).unwrap();
    assert_eq!(watcher.watch(URL, None, now()).unwrap_err().status, 503);
    assert_eq!(*lock(&gh.view_calls), 0);
    assert!(watcher.is_empty());
    std::fs::remove_dir(&path).unwrap();
    let created = watcher.watch(URL, None, now()).unwrap();
    let before = watcher.list();
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(watcher.unwatch(created["id"].as_str().unwrap()).unwrap_err().status, 503);
    let report = watcher.tick(now());
    assert_eq!((report.errors, report.unwatched), (1, 0));
    assert_eq!(watcher.list(), before);
    std::fs::remove_dir(&path).unwrap();
    assert_eq!(watcher.tick(now()).unwatched, 1);
    assert!(watcher.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn concurrent_persistent_watchers_keep_both_updates() {
    let root = crate::storage::tests::temp_root("pr-peer");
    std::fs::create_dir_all(&root).unwrap();
    let create = || {
        let gh = Arc::new(FakeGh::default());
        gh.push_view(URL, Ok(view("OPEN", "a", passing(), "")));
        PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(&root)).unwrap()
    };
    let (a, b) = (create(), create());
    std::thread::scope(|scope| {
        scope.spawn(|| a.watch(URL, Some("first"), now()).unwrap());
        b.watch(URL, Some("second"), now()).unwrap();
    });
    assert_eq!(create().len(), 2);
    assert_eq!(a.list()["count"], 2);
}

#[test]
fn undecodable_watch_row_is_isolated_and_preserved_across_writes() {
    let root = temp_root("pr-watch-corrupt-row");
    let gh = Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", "a", pending(), "")));
    let other = "https://github.com/acme/widgets/pull/43";
    gh.push_view(other, Ok(view("OPEN", "b", pending(), "")));
    let first = PrWatcher::new(gh.clone(), Arc::new(WakeInbox::new()), Some(&root)).unwrap();
    let valid_id = first.watch(URL, Some("thr_valid"), now()).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    drop(first);

    // Inject one undecodable watch row alongside the valid persisted watch.
    let path = root.join(STATE_FILE);
    let mut raw: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    let corrupt_row = json!({"id": "pr_corrupt", "pr": {"owner": 123}});
    raw["watches"].as_array_mut().unwrap().push(corrupt_row.clone());
    std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();

    // Watcher starts cleanly, loads the valid watch, isolates the corrupt row,
    // and keeps the corrupt row verbatim when persisting new watches.
    let watcher = PrWatcher::new(gh, Arc::new(WakeInbox::new()), Some(&root)).unwrap();
    assert_eq!(watcher.len(), 1);
    let list = watcher.list();
    assert_eq!(list["count"], 1);
    assert_eq!(list["quarantined_count"], 1);
    assert_eq!(list["watches"][0]["id"], valid_id.as_str());
    watcher.watch(other, Some("thr_other"), now()).unwrap();
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["watches"].as_array().unwrap().len(), 3);
    assert!(saved["watches"].as_array().unwrap().contains(&corrupt_row));
    let _ = std::fs::remove_dir_all(root);
}
