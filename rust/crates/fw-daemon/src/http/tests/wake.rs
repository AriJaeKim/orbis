// ---- wake inbox, PR watch and delegate isolation ----
#[test]
fn wake_inbox_and_pr_routes_require_bearer() {
    let (root, svc, _) = session_harness();
    for raw in [
        get("/v1/wake/inbox", ""),
        get("/v1/wake/inbox?thread_id=..", ""),
        get("/v1/prs", ""),
        post(
            "/v1/prs/watch",
            "",
            br#"{"url":"https://github.com/a/b/pull/1"}"#,
        ),
        delete_req("/v1/prs/watch/pr_1", ""),
        get("/v1/prs/pr_1/ci-logs", ""),
        post("/v1/prs/pr_1/ci-rerun", "", b""),
        post("/v1/prs/pr_1/ci-heal/verify", "", b"{}"),
        post("/v1/prs/pr_1/ci-heal/record-failure", "", b"{}"),
    ] {
        let r = send_session(Some(&svc), &raw);
        assert_unauthorized(&r, &String::from_utf8_lossy(&raw));
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wake_inbox_query_is_strict() {
    let q = wake_inbox_query(Some("thread_id=thr_1&since=7&limit=200")).unwrap();
    assert_eq!(q.thread_id.as_deref(), Some("thr_1"));
    assert_eq!((q.since, q.limit), (7, 200));
    let q = wake_inbox_query(None).unwrap();
    assert_eq!(
        (q.thread_id, q.since, q.limit),
        (None, 0, crate::wake_inbox::DEFAULT_POLL_LIMIT)
    );
    for (query, expected) in [
        ("thread_id=..", "invalid_thread_id"),
        ("since=-1", "invalid_since"),
        ("limit=0", "invalid_limit"),
        ("limit=201", "invalid_limit"),
        ("since=1&since=2", "duplicate_query_parameter"),
        ("cursor=1", "unknown_query_parameter"),
        ("since", "invalid_query"),
    ] {
        assert_eq!(
            wake_inbox_query(Some(query)).err(),
            Some(expected),
            "{query}"
        );
    }
}

#[test]
fn wake_inbox_route_pages_delegate_completion_events() {
    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let r = send_session(
        Some(&svc),
        &post(
            "/v1/threads",
            &hdr,
            br#"{"id":"thr_w","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
        ),
    );
    assert_eq!(r.status, 201);
    for id in ["del_a", "del_b"] {
        let payload = format!(
            r#"{{"id":"{id}","parent_thread_id":"thr_w","provider":"codex","model":"gpt-5.3-codex","prompt":"go"}}"#
        );
        let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, payload.as_bytes()));
        assert_eq!(r.status, 201);
    }
    stub.finish_success("del_a", "done a").unwrap();
    stub.finish_failure("del_b", "exit 3").unwrap();

    let r = send_session(
        Some(&svc),
        &get("/v1/wake/inbox?thread_id=thr_w&limit=1", &hdr),
    );
    assert_eq!(r.status, 200);
    let page = body(&r)["inbox"].clone();
    assert_eq!(page["events"].as_array().unwrap().len(), 1);
    assert_eq!(page["events"][0]["kind"], "delegate_completion");
    assert_eq!(page["events"][0]["payload"]["run_id"], "del_a");
    assert_eq!(page["has_more"], true);
    let next = page["next_since"].as_u64().unwrap();
    let r = send_session(
        Some(&svc),
        &get(
            &format!("/v1/wake/inbox?thread_id=thr_w&since={next}"),
            &hdr,
        ),
    );
    let page = body(&r)["inbox"].clone();
    assert_eq!(page["events"][0]["payload"]["run_id"], "del_b");
    assert_eq!(page["events"][0]["payload"]["state"], "failed");
    assert_eq!(page["has_more"], false);

    let r = send_session(Some(&svc), &get("/v1/wake/inbox?thread_id=other", &hdr));
    assert_eq!(body(&r)["inbox"]["events"], json!([]));
    let r = send_session(Some(&svc), &get("/v1/wake/inbox?limit=x", &hdr));
    assert_eq!((r.status, code(&r)), (400, "invalid_limit".to_owned()));
    let r = send_session(Some(&svc), &post("/v1/wake/inbox", &hdr, b"{}"));
    assert_eq!(r.status, 405);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wake_inbox_route_batches_completed_and_cancelled_delegates() {
    use crate::wake_inbox::{KIND_DELEGATE_COMPLETION_BATCH, MIN_DELEGATE_BATCH_SIZE};

    let (root, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: Vec<u8>| send_session(Some(&svc), &raw);
    let parent = send(post(
        "/v1/threads",
        &hdr,
        br#"{"id":"thr_group","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
    ));
    assert_eq!(parent.status, 201);
    let delegate = |id, batch_size| {
        let payload = json!({
            "id": id, "parent_thread_id": "thr_group", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "go",
            "batch_group_id": "parallel", "batch_size": batch_size,
        });
        send(post("/v1/delegates", &hdr, payload.to_string().as_bytes()))
    };
    let bad = delegate("del_a", MIN_DELEGATE_BATCH_SIZE - 1);
    assert_eq!(
        (bad.status, code(&bad)),
        (400, "invalid_delegate_batch".to_owned())
    );
    assert_eq!(delegate("del_a", MIN_DELEGATE_BATCH_SIZE).status, 201);
    stub.finish_success("del_a", "done a").unwrap();

    let poll =
        || body(&send(get("/v1/wake/inbox?thread_id=thr_group", &hdr)))["inbox"]["events"].clone();
    assert_eq!(poll(), json!([]));
    assert_eq!(delegate("del_b", MIN_DELEGATE_BATCH_SIZE).status, 201);
    let cancel = send(post("/v1/delegates/del_b/cancel", &hdr, b"{}"));
    assert_eq!(cancel.status, 200);

    let wakes = poll();
    assert_eq!(wakes.as_array().unwrap().len(), 1);
    assert_eq!(wakes[0]["kind"], KIND_DELEGATE_COMPLETION_BATCH);
    let results = &wakes[0]["payload"]["completed"];
    assert_eq!(results[0]["run_id"], "del_a");
    assert_eq!(results[0]["summary"], "done a");
    assert_eq!(results[1]["run_id"], "del_b");
    assert_eq!(results[1]["state"], "cancelled");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pr_routes_are_unavailable_without_a_watcher() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for raw in [
        get("/v1/prs", &hdr),
        post(
            "/v1/prs/watch",
            &hdr,
            br#"{"url":"https://github.com/a/b/pull/1"}"#,
        ),
        delete_req("/v1/prs/watch/pr_1", &hdr),
        get("/v1/prs/pr_1/ci-logs", &hdr),
        post("/v1/prs/pr_1/ci-rerun", &hdr, b""),
        post("/v1/prs/pr_1/ci-heal/verify", &hdr, b"{}"),
        post("/v1/prs/pr_1/ci-heal/record-failure", &hdr, b"{}"),
    ] {
        let r = send_session(Some(&svc), &raw);
        assert_eq!(r.status, 503, "{}", String::from_utf8_lossy(&raw));
        assert_eq!(code(&r), "pr_watch_unavailable");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pr_routes_watch_list_logs_rerun_and_unwatch() {
    use crate::pr_watch::tests::{FakeGh, URL, view};
    use crate::pr_watch::{GhError, GhText, PrWatcher};
    let (root, mut svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let gh = std::sync::Arc::new(FakeGh::default());
    let failing = vec![json!({
        "__typename": "CheckRun", "name": "build", "status": "COMPLETED",
        "conclusion": "FAILURE",
        "detailsUrl": "https://github.com/acme/widgets/actions/runs/555/job/1",
    })];
    gh.push_view(URL, Ok(view("OPEN", &"a".repeat(40), failing, "")));
    gh.logs.lock().unwrap().insert(
        555,
        Ok(GhText {
            text: format!(
                "error: boom\nGITHUB_TOKEN={}\n",
                concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789")
            ),
            truncated: false,
        }),
    );
    let watcher = PrWatcher::new(gh.clone(), svc.wake_inbox(), None).unwrap();
    svc.set_pr_watcher(Some(std::sync::Arc::new(watcher)));

    let body_bytes = format!(r#"{{"url":"{URL}/checks","thread_id":"thr_pr"}}"#);
    let r = send_session(
        Some(&svc),
        &post("/v1/prs/watch", &hdr, body_bytes.as_bytes()),
    );
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let created = body(&r);
    assert_eq!(created["schema_version"], 1);
    assert_eq!(created["watching"], true);
    assert_eq!(created["url"], URL);
    let id = created["id"].as_str().unwrap().to_owned();
    // Idempotent re-watch.
    let r = send_session(
        Some(&svc),
        &post("/v1/prs/watch", &hdr, body_bytes.as_bytes()),
    );
    assert_eq!((r.status, body(&r)["created"].clone()), (200, json!(false)));

    let r = send_session(Some(&svc), &get("/v1/prs", &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(body(&r)["count"], 1);
    assert_eq!(body(&r)["watches"][0]["id"], id.as_str());
    let r = send_session(Some(&svc), &get("/v1/prs?x=1", &hdr));
    assert_eq!(
        (r.status, code(&r)),
        (400, "unknown_query_parameter".to_owned())
    );

    let r = send_session(
        Some(&svc),
        &get(&format!("/v1/prs/{id}/ci-logs?max_bytes=4096"), &hdr),
    );
    assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
    let logs = body(&r).to_string();
    assert!(logs.contains("error: boom"));
    assert!(!logs.contains(concat!("ghp_", "abcdefghijklmnopqrstuvwxyz0123456789")));
    let fetch = |view: &str| send_session(
        Some(&svc), &get(&format!("/v1/prs/{id}/ci-logs?view={view}"), &hdr),
    );
    assert_eq!(body(&fetch("full")), body(&r));
    let compact = fetch("diagnostic");
    assert_eq!(compact.status, 200);
    assert!(compact.body.len() <= 2048);
    let summary = body(&compact);
    assert_eq!(summary["runs"][0]["run_id"], 555);
    assert_eq!(summary["runs"][0]["class"], "unknown");
    assert!(summary["runs"][0].get("log").is_none());
    assert!(summary["expand"].as_str().unwrap().contains("view=full"));
    assert!(!summary.to_string().contains("abcdefghijklmnopqrstuvwxyz0123456789"));
    for invalid in ["other", "full&view=diagnostic"] {
        assert_eq!(fetch(invalid).status, 400);
    }
    let r = send_session(
        Some(&svc),
        &get(&format!("/v1/prs/{id}/ci-logs?run_id=0"), &hdr),
    );
    assert_eq!((r.status, code(&r)), (400, "invalid_run_id".to_owned()));
    let r = send_session(
        Some(&svc),
        &get(&format!("/v1/prs/{id}/ci-logs?verbose=1"), &hdr),
    );
    assert_eq!(
        (r.status, code(&r)),
        (400, "unknown_query_parameter".to_owned())
    );
    let r = send_session(Some(&svc), &get("/v1/prs/pr_missing/ci-logs", &hdr));
    assert_eq!(r.status, 404);

    let r = send_session(
        Some(&svc),
        &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, b""),
    );
    assert_eq!(r.status, 202, "{}", String::from_utf8_lossy(&r.body));
    assert_eq!(*gh.reruns.lock().unwrap(), vec![555]);
    let r = send_session(
        Some(&svc),
        &post(
            &format!("/v1/prs/{id}/ci-rerun"),
            &hdr,
            br#"{"run_id":1,"extra":true}"#,
        ),
    );
    assert_eq!(r.status, 400);
    // The run's one rerun is spent, so the answer carries the repair decision instead.
    let r = send_session(
        Some(&svc),
        &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, b""),
    );
    assert_eq!((r.status, code(&r)), (429, "ci_rerun_budget_exhausted".to_owned()));
    assert_eq!(body(&r)["repair"]["run_id"], 555, "{}", body(&r));
    assert_eq!(*gh.reruns.lock().unwrap(), vec![555]);
    *gh.rerun_error.lock().unwrap() = Some(GhError::Unavailable);
    let r = send_session(
        Some(&svc),
        &post(&format!("/v1/prs/{id}/ci-rerun"), &hdr, br#"{"run_id":556}"#),
    );
    assert_eq!((r.status, code(&r)), (503, "gh_unavailable".to_owned()));
    let r = send_session(Some(&svc), &get(&format!("/v1/prs/{id}/ci-rerun"), &hdr));
    assert_eq!(r.status, 405);

    let r = send_session(
        Some(&svc),
        &post("/v1/prs/watch", &hdr, br#"{"url":"https://example.com/x"}"#),
    );
    assert_eq!((r.status, code(&r)), (400, "invalid_pr_url".to_owned()));
    let r = send_session(
        Some(&svc),
        &post("/v1/prs/watch", &hdr, br#"{"url":"x","bogus":1}"#),
    );
    assert_eq!(r.status, 400);

    let r = send_session(
        Some(&svc),
        &delete_req(&format!("/v1/prs/watch/{id}"), &hdr),
    );
    assert_eq!(r.status, 200);
    let r = send_session(
        Some(&svc),
        &delete_req(&format!("/v1/prs/watch/{id}"), &hdr),
    );
    assert_eq!(r.status, 404);
    let r = send_session(Some(&svc), &delete_req("/v1/prs/watch/..", &hdr));
    assert_eq!(r.status, 400);
    let r = send_session(Some(&svc), &get("/v1/prs", &hdr));
    assert_eq!(body(&r)["count"], 0);

    let link = br#"{"url":"https://github.com/a/b/pull/1","thread_id":"thr_links"}"#;
    let r = send_session(Some(&svc), &post("/v1/prs/links", &hdr, link));
    assert_eq!(r.status, 201);
    let link_id = body(&r)["id"].as_str().unwrap().to_owned();
    assert_eq!(
        send_session(Some(&svc), &post("/v1/prs/links", &hdr, link)).status,
        200
    );
    let r = send_session(
        Some(&svc),
        &post(
            "/v1/prs/links",
            &hdr,
            br#"{"url":"https://github.com/a/b/pull/1"}"#,
        ),
    );
    assert_eq!(r.status, 400, "thread_id is required");
    assert_eq!(
        body(&send_session(Some(&svc), &get("/v1/prs", &hdr)))["link_count"],
        2,
        "watch auto-link outlives unwatch"
    );
    let r = send_session(Some(&svc), &get("/v1/prs/links", &hdr));
    assert_eq!(r.status, 405);
    let r = send_session(
        Some(&svc),
        &delete_req(&format!("/v1/prs/links/{link_id}"), &hdr),
    );
    assert_eq!(r.status, 200);
    let r = send_session(
        Some(&svc),
        &delete_req(&format!("/v1/prs/links/{link_id}"), &hdr),
    );
    assert_eq!(r.status, 404);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn delegate_isolation_validates_and_reports_provisioned_worktree() {
    let (root, mut svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let r = send_session(
        Some(&svc),
        &post(
            "/v1/threads",
            &hdr,
            br#"{"id":"thr_iso","title":"Parent","provider":"claude","model":"claude-opus-4-6"}"#,
        ),
    );
    assert_eq!(r.status, 201);
    let base =
        r#""parent_thread_id":"thr_iso","provider":"codex","model":"gpt-5.3-codex","prompt":"go""#;
    let send = |svc: &SessionService, extra: &str| {
        let payload = format!("{{{base}{extra}}}");
        send_session(Some(svc), &post("/v1/delegates", &hdr, payload.as_bytes()))
    };

    for extra in [
        r#","isolation":"container""#,
        r#","base_branch":"main""#,
        r#","isolation":"worktree","worktree":"C:/wt/x""#,
        r#","isolation":"worktree","base_branch":"--force""#,
    ] {
        let r = send(&svc, extra);
        assert_eq!(
            (r.status, code(&r)),
            (400, "invalid_isolation".to_owned()),
            "{extra}"
        );
    }
    let r = send(&svc, r#","id":"del_x","isolation":"worktree""#);
    assert_eq!(
        (r.status, code(&r)),
        (503, "worktree_isolation_unavailable".to_owned())
    );

    let fake = std::sync::Arc::new(crate::runner::tests::FakeWorktrees::default());
    svc.set_worktree_provisioner(Some(fake.clone()));
    let r = send(
        &svc,
        r#","id":"del_iso","isolation":"worktree","base_branch":"main""#,
    );
    assert_eq!(r.status, 201, "{}", String::from_utf8_lossy(&r.body));
    let b = body(&r);
    assert_eq!(
        b["isolation"],
        json!({"mode":"worktree","worktree_id":"del_iso","branch":"fw-delegate/del_iso","path":"C:/wt/del_iso"})
    );
    assert_eq!(b["delegate"]["worktree"], "C:/wt/del_iso");
    assert_eq!(fake.provisioned.lock().unwrap().len(), 1);

    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, br#"{"id":"del_plain","parent_thread_id":"thr_iso","provider":"codex","model":"gpt-5.3-codex","prompt":"go"}"#));
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["isolation"], json!({"mode":"none"}));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn pr_ci_heal_verify_and_record_failure_routes_are_pure_and_persist_ltl3_halt() {
    use crate::merge_train::test_repo::{TempDir, run_git};
    use crate::pr_watch::PrWatcher;
    use crate::pr_watch::tests::{FakeGh, URL, view};

    let dir = TempDir::new().unwrap();
    let (repo, trees) = (dir.path().join("repo"), dir.path().join("trees"));
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&trees).unwrap();
    run_git(&repo, &["init", "-b", "dev"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/auth.rs"), "pub fn check() -> bool {\n    false\n}\n").unwrap();
    run_git(&repo, &["add", "."]);
    run_git(&repo, &["commit", "-m", "base"]);
    let sha_base = run_git(&repo, &["rev-parse", "HEAD"]);

    let (root, mut svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let gh = std::sync::Arc::new(FakeGh::default());
    gh.push_view(URL, Ok(view("OPEN", &sha_base, vec![], "")));
    let watcher = PrWatcher::new(gh, svc.wake_inbox(), None).unwrap();
    svc.set_pr_watcher(Some(std::sync::Arc::new(watcher)));
    let worktrees = WorktreeService::new(&trees, &repo).unwrap();

    let send_pr = |raw: &[u8]| -> Response {
        let (s, p) = (status(), providers());
        route_with_services(
            raw,
            &Snapshot { status: &s.into(), providers: &p },
            Some(&svc),
            Some(&worktrees),
            Some(&bearer()),
            at(NOW),
        )
    };

    let watch_body = format!(r#"{{"url":"{URL}"}}"#);
    let created = send_pr(&post("/v1/prs/watch", &hdr, watch_body.as_bytes()));
    assert_eq!(created.status, 201);
    let id = body(&created)["id"].as_str().unwrap().to_owned();

    let diff_a = "diff --git a/src/auth.rs b/src/auth.rs\n\
                  --- a/src/auth.rs\n\
                  +++ b/src/auth.rs\n\
                  @@ -1,3 +1,3 @@\n\
                   pub fn check() -> bool {\n\
                  -    false\n\
                  +    true\n\
                   }\n";
    let verify_payload = json!({
        "changed_paths": ["src/auth.rs"],
        "unified_diff": diff_a,
        "anchors": [{"path": "src/auth.rs", "line": 2}],
        "baseline_failing_tests": ["auth::check"],
        "post_repair_failing_tests": ["auth::check"],
    });
    let verify_path = format!("/v1/prs/{id}/ci-heal/verify");
    let record_path = format!("/v1/prs/{id}/ci-heal/record-failure");

    // Calling `/ci-heal/verify` twice is pure and never double-records or halts!
    for _ in 0..2 {
        let r = send_pr(&post(&verify_path, &hdr, verify_payload.to_string().as_bytes()));
        assert_eq!(r.status, 200, "{}", String::from_utf8_lossy(&r.body));
        assert_eq!(body(&r)["passed"], true);
        assert_eq!(body(&r)["report"]["ltl3_verdict"], "inconclusive");
    }

    // Recording once records FailedOnce (inconclusive); recording identical diff again halts (`false`).
    let rec_payload = json!({ "unified_diff": diff_a });
    let r1 = send_pr(&post(&record_path, &hdr, rec_payload.to_string().as_bytes()));
    assert_eq!(r1.status, 200, "{}", String::from_utf8_lossy(&r1.body));
    assert_eq!(body(&r1)["ltl3_verdict"], "inconclusive");
    assert_eq!(body(&r1)["oscillation_halted"], false);

    let r2 = send_pr(&post(&record_path, &hdr, rec_payload.to_string().as_bytes()));
    assert_eq!(r2.status, 200);
    assert_eq!(body(&r2)["ltl3_verdict"], "false");
    assert_eq!(body(&r2)["oscillation_halted"], true);

    // Subsequent verify reflects the persisted oscillation halt.
    let r3 = send_pr(&post(&verify_path, &hdr, verify_payload.to_string().as_bytes()));
    assert_eq!(r3.status, 200);
    assert_eq!(body(&r3)["passed"], false);
    assert_eq!(body(&r3)["violation"]["kind"], "mr2_state_oscillation");

    assert_eq!(send_pr(&get(&verify_path, &hdr)).status, 405);
    assert_eq!(send_pr(&get(&record_path, &hdr)).status, 405);
    let _ = std::fs::remove_dir_all(&root);
}
