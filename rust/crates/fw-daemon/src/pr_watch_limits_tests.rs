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
