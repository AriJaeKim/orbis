#[test]
fn parity_endpoints_authenticate_and_default_to_disabled() {
    let (_root, mut sessions, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for (request, anonymous, disabled) in [
        (
            get("/v1/delegates/missing/logs", &hdr),
            get("/v1/delegates/missing/logs", ""),
            "delegate_logs_disabled",
        ),
        (
            post("/v1/verify", &hdr, b"{}"),
            post("/v1/verify", "", b"{}"),
            "verify_disabled",
        ),
    ] {
        assert_eq!(send_session(Some(&sessions), &anonymous).status, 401);
        let response = send_session(Some(&sessions), &request);
        assert_eq!(response.status, 501);
        assert_eq!(code(&response), disabled);
    }
    sessions.delegate_logs_enabled = true;
    let response = send_session(Some(&sessions), &get("/v1/delegates/missing/logs", &hdr));
    assert_eq!(response.status, 404);
    let response = send_session(
        Some(&sessions),
        &get("/v1/delegates/missing/logs?max_bytes=65537", &hdr),
    );
    assert_eq!(response.status, 400);
}

#[test]
fn delegate_logs_rejects_malformed_cursor() {
    let (_root, mut sessions, _) = session_harness();
    sessions.delegate_logs_enabled = true;
    let hdr = auth(&format!("Bearer {TOKEN}"));
    for cursor in ["", "v2_deadbeef", "v1_deadbeef", "v1_!"] {
        let response = send_session(
            Some(&sessions),
            &get(&format!("/v1/delegates/missing/logs?cursor={cursor}"), &hdr),
        );
        assert_eq!(response.status, 400);
        assert_eq!(code(&response), "invalid_cursor");
    }
}

#[test]
fn verify_http_returns_bounded_receipt_for_managed_head() {
    use crate::worktrees::tests::{TempGitFixture, run_test_git};

    let fix = TempGitFixture::new("fw-http-verify");
    let worktrees = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let (_root, mut sessions, _) = session_harness();
    sessions.verify_endpoint_enabled = true;
    let wt = worktrees
        .create("wt_verify", "feat/verify", None, None)
        .unwrap();
    let path = fix.worktree_root.join("wt_verify");
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |sha: &str, max_bytes: usize| {
        route_with_services(
            &post(
                "/v1/verify",
                &hdr,
                json!({
                    "worktree_id": "wt_verify", "head_sha": sha, "max_bytes": max_bytes,
                })
                .to_string()
                .as_bytes(),
            ),
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            Some(&sessions),
            Some(&worktrees),
            Some(&bearer()),
            at(NOW),
        )
    };
    let response = send(&wt.head_sha, 128);
    assert_eq!(response.status, 200);
    assert_eq!(
        body(&response)["receipt"]["check_id"],
        "git_preflight.diff_tree_check.v1"
    );
    assert_eq!(body(&response)["receipt"]["check_scope"], "git_preflight");
    assert_eq!(body(&response)["receipt"]["exit_code"], 0);
    assert_eq!(body(&response)["receipt"]["truncated"], false);

    std::fs::write(path.join("bad.txt"), "trailing whitespace   \n").unwrap();
    run_test_git(&path, &["add", "bad.txt"]);
    run_test_git(&path, &["commit", "-m", "add trailing whitespace"]);
    let head = run_test_git(&path, &["rev-parse", "HEAD"]);
    assert_eq!(send(&wt.head_sha, 8).status, 409);
    assert_eq!(send(head.trim(), 65_537).status, 400);
    let response = send(head.trim(), 8);
    assert_eq!(response.status, 200);
    let result = body(&response);
    assert_eq!(result["schema_version"], 1);
    let receipt = &result["receipt"];
    assert_eq!(receipt["worktree_id"], "wt_verify");
    assert_eq!(receipt["head_sha"], head.trim());
    assert_ne!(receipt["exit_code"].as_i64().unwrap(), 0);
    assert_eq!(receipt["truncated"], true);
    assert!(receipt["elapsed_ms"].as_u64().unwrap() < 5_000);
    assert!(matches!(
        worktrees.verify("wt_verify", head.trim(), 8, std::time::Duration::ZERO),
        Err(WorktreeError::TimedOut(_))
    ));
}

#[test]
fn reviews_require_auth_and_opt_in() {
    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-review-off");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    assert_eq!(
        send_worktree(Some(&svc), &post("/v1/reviews", "", b"{}")).status,
        401
    );
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    for svc in [None, Some(&svc)] {
        assert_eq!(
            send_worktree(svc, &post("/v1/reviews", &hdr, b"{}")).status,
            501
        );
        assert_eq!(
            send_worktree(
                svc,
                &get("/v1/reviews/00000000000000000000000000000000", &hdr)
            )
            .status,
            501
        );
    }
}

#[test]
fn reviews_evict_the_oldest_receipt_at_capacity() {
    use crate::reviews::ReviewReceipts;
    use crate::worktrees::tests::{TempGitFixture, run_test_git};

    let fix = TempGitFixture::new("fw-http-review-eviction");
    let mut svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    const CAPACITY: usize = 2;
    svc.reviews = Some(ReviewReceipts::with_capacity(CAPACITY).into());
    let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    let body = serde_json::to_vec(&json!({
        "repo_ref": "default",
        "base_ref": "main",
        "head_sha": head.trim(),
        "reviewer_profile": "blind-opus",
    }))
    .unwrap();
    let submit = || {
        let response = send_worktree(Some(&svc), &post("/v1/reviews", &hdr, &body));
        assert_eq!(response.status, 201);
        let receipt = serde_json::from_slice::<Value>(&response.body).unwrap();
        assert_eq!(receipt["review"]["reviewer_profile"], "blind-opus");
        receipt
    };
    let lookup = |receipt: &Value| {
        let id = receipt["review"]["review_id"].as_str().unwrap();
        send_worktree(Some(&svc), &get(&format!("/v1/reviews/{id}"), &hdr))
    };

    let initial: Vec<_> = (0..CAPACITY).map(|_| submit()).collect();
    assert_eq!(lookup(&initial[0]).status, 200);
    let newest = submit();
    assert_eq!(lookup(&initial[0]).status, 404);
    for receipt in initial[1..].iter().chain(std::iter::once(&newest)) {
        let response = lookup(receipt);
        assert_eq!(response.status, 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            *receipt
        );
    }
}

#[test]
fn reviews_compare_exact_commits_and_retrieve_receipts() {
    use crate::worktrees::tests::{TempGitFixture, run_test_git};
    let fix = TempGitFixture::new("fw-http-review");
    let svc = crate::worktrees::WorktreeConfig::from_json(&json!({
        "enabled": true,
        "reviews_enabled": true,
        "worktree_root": fix.worktree_root,
        "default_repo": fix.repo,
    }))
    .unwrap()
    .build_service()
    .unwrap()
    .unwrap();
    let wt = svc
        .create("review_wt", "review-branch", None, None)
        .unwrap();
    let path = std::path::Path::new(&wt.path);
    let secret = "review-fixture-secret-value";
    std::fs::write(
        path.join("README.md"),
        format!("API_KEY={secret}\nnew line\n"),
    )
    .unwrap();
    run_test_git(path, &["commit", "-am", "review change"]);
    let head = run_test_git(path, &["rev-parse", "HEAD"]).trim().to_owned();
    let hdr = format!("Authorization: Bearer {TOKEN}\r\n");
    let submit = |input: Value| {
        send_worktree(
            Some(&svc),
            &post("/v1/reviews", &hdr, &serde_json::to_vec(&input).unwrap()),
        )
    };
    let input = json!({"worktree_id":"review_wt", "base_ref":"main", "head_sha":head});
    let diff = svc
        .review_diff(&serde_json::from_value(input.clone()).unwrap())
        .unwrap();
    assert!(!diff.truncated);
    assert!(diff.packet.contains("+new line"));
    assert!(!diff.packet.contains(secret));
    let first = submit(input.clone());
    assert_eq!(first.status, 201);
    let receipt = serde_json::from_slice::<Value>(&first.body).unwrap()["review"].clone();
    let base = run_test_git(&fix.repo, &["rev-parse", "main"]);
    let base = base.trim();
    assert_eq!(receipt["base_sha"], base);
    assert_eq!(receipt["head_sha"], head);
    assert_eq!(receipt["packet_format_version"], "review_diff_packet.v3");
    assert_eq!(receipt["coverage_complete"], true);
    assert_eq!(receipt["binary_contents_unreviewed"], false);
    assert_eq!(receipt["submodule_contents_unreviewed"], false);
    assert_eq!(receipt["status"], "recorded");
    assert_eq!(receipt["truncated"], false);
    assert_eq!(receipt["diff_sha256"].as_str().unwrap().len(), 64);
    let id = receipt["review_id"].as_str().unwrap();
    let lookup = send_worktree(Some(&svc), &get(&format!("/v1/reviews/{id}"), &hdr));
    assert_eq!(lookup.status, 200);
    assert_eq!(lookup.body, first.body);
    assert_eq!(
        send_worktree(
            Some(&svc),
            &get("/v1/reviews/00000000000000000000000000000000", &hdr)
        )
        .status,
        404
    );

    std::fs::write(path.join("README.md"), "dirty worktree\n").unwrap();
    let dirty = submit(input.clone());
    assert_eq!(dirty.status, 201);
    assert_eq!(
        serde_json::from_slice::<Value>(&dirty.body).unwrap()["review"]["diff_sha256"],
        receipt["diff_sha256"]
    );
    let repo = submit(json!({"repo_ref":"repo", "base_ref":"main", "head_sha":head}));
    assert_eq!(repo.status, 201);
    assert_eq!(
        serde_json::from_slice::<Value>(&repo.body).unwrap()["review"]["diff_sha256"],
        receipt["diff_sha256"]
    );
    let mut capped = input.clone();
    capped["max_diff_bytes"] = json!(1);
    let capped = submit(capped);
    assert_eq!(capped.status, 201);
    let capped = serde_json::from_slice::<Value>(&capped.body).unwrap()["review"].clone();
    let stored_receipt = |receipt: &Value| {
        svc.reviews
            .as_ref()
            .unwrap()
            .get(receipt["review_id"].as_str().unwrap())
            .unwrap()
            .unwrap()
    };
    use crate::reviews::receipt_supports_full_review_claim;
    assert!(receipt_supports_full_review_claim(
        &stored_receipt(&receipt),
        receipt["repo_id"].as_str().unwrap(),
        base,
        &head
    ));
    assert!(!receipt_supports_full_review_claim(
        &stored_receipt(&receipt),
        receipt["repo_id"].as_str().unwrap(),
        &head,
        &head
    ));
    assert!(!receipt_supports_full_review_claim(
        &stored_receipt(&receipt),
        receipt["repo_id"].as_str().unwrap(),
        base,
        base
    ));
    assert!(!receipt_supports_full_review_claim(
        &stored_receipt(&capped),
        capped["repo_id"].as_str().unwrap(),
        base,
        &head
    ));
    assert_eq!(
        serde_json::to_value(stored_receipt(&capped)).unwrap(),
        json!({
            "review_id": capped["review_id"],
            "status": "recorded",
            "repo_id": capped["repo_id"],
            "base_sha": base,
            "head_sha": head,
            "packet_format_version": "review_diff_packet.v3",
            "coverage_complete": false,
            "binary_contents_unreviewed": false,
            "submodule_contents_unreviewed": false,
            "reviewer_profile": null,
            "diff_sha256": capped["diff_sha256"],
            "truncated": true,
            "created_at_ms": capped["created_at_ms"],
        })
    );
    assert_eq!(
        capped,
        serde_json::to_value(stored_receipt(&capped)).unwrap()
    );

    std::fs::write(fix.repo.join("README.md"), "advanced base\n").unwrap();
    run_test_git(&fix.repo, &["commit", "-am", "advance base"]);
    let advanced_base = run_test_git(&fix.repo, &["rev-parse", "main"]);
    assert_ne!(advanced_base.trim(), base);
    let advanced = submit(input.clone());
    assert_eq!(advanced.status, 201);
    let advanced = &serde_json::from_slice::<Value>(&advanced.body).unwrap()["review"];
    assert_eq!(advanced["base_sha"], advanced_base.trim());
    assert_ne!(advanced["diff_sha256"], receipt["diff_sha256"]);

    let replay = submit(json!({
        "repo_ref": "default",
        "base_ref": receipt["base_sha"],
        "head_sha": receipt["head_sha"],
    }));
    assert_eq!(replay.status, 201);
    let replay = &serde_json::from_slice::<Value>(&replay.body).unwrap()["review"];
    assert_eq!(replay["diff_sha256"], receipt["diff_sha256"]);
    for (key, value) in [
        ("base_ref", json!("main~1")),
        ("head_sha", json!("z".repeat(40))),
        ("worktree_id", json!("../repo")),
        ("reviewer_profile", json!("../profile")),
        ("max_diff_bytes", json!(0)),
        ("repo_ref", json!("repo")),
        ("unexpected", json!(true)),
    ] {
        let mut invalid = input.clone();
        invalid[key] = value;
        assert_eq!(submit(invalid).status, 400, "{key}");
    }
    assert_eq!(
        submit(json!({"repo_ref":"../repo", "base_ref":"main", "head_sha":head})).status,
        400
    );
    let mut stale = input;
    stale["head_sha"] = json!(wt.head_sha);
    assert_eq!(submit(stale).status, 409);
}

#[test]
fn worktree_routes_require_bearer_before_method_body_or_opt_in_checks() {
    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-auth");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let oversized_body = vec![b'x'; MAX_WORKTREE_BODY_BYTES + 1];

    let unauth_cases: Vec<Vec<u8>> = vec![
        post("/v1/worktrees", "", br#"{"id":"wt_1","branch":"feat/a"}"#),
        post("/v1/worktrees", "", &oversized_body),
        get("/v1/worktrees", ""),
        get("/v1/worktrees/wt_1/diff", ""),
        get("/v1/worktrees/../diff", ""),
        delete_req("/v1/worktrees/wt_1", ""),
        delete_req("/v1/worktrees/CON", ""),
        get("/v1/worktrees/wt_1", ""),
    ];
    for raw in &unauth_cases {
        // Both when configured AND when disabled, unauthenticated calls return 401.
        assert_unauthorized(&send_worktree(Some(&svc), raw), "configured");
        assert_unauthorized(&send_worktree(None, raw), "disabled");
    }
}

#[test]
fn worktree_routes_fail_closed_when_disabled_and_enforce_strict_input_and_body_limits() {
    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-sec");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Disabled by default (None) -> 503 worktrees_unavailable with Cache-Control: no-store.
    for raw in [
        post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"wt_1","branch":"feat/disabled"}"#,
        ),
        get("/v1/worktrees/wt_1/diff", &hdr),
        delete_req("/v1/worktrees/wt_1", &hdr),
    ] {
        let r = send_worktree(None, &raw);
        assert_eq!(r.status, 503);
        assert_eq!(code(&r), "worktrees_unavailable");
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }

    // Wrong methods -> 405 with exact Allow header.
    let wrong_cases = [
        ("DELETE", "/v1/worktrees", "GET, HEAD, POST"),
        ("POST", "/v1/worktrees/wt_1/diff", "GET, HEAD"),
        ("DELETE", "/v1/worktrees/wt_1/diff", "GET, HEAD"),
        ("GET", "/v1/worktrees/wt_1", "DELETE"),
        ("POST", "/v1/worktrees/wt_1", "DELETE"),
    ];
    for (method, path, allow) in wrong_cases {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n");
        let r = send_worktree(Some(&svc), raw.as_bytes());
        assert_eq!(r.status, 405, "{method} {path}");
        assert_eq!(r.header("allow"), Some(allow), "{method} {path}");
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }

    // Unknown JSON field -> 400 invalid_request.
    let r = send_worktree(
        Some(&svc),
        &post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"wt_1","branch":"feat/x","extra":"nope"}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_request");
    assert_eq!(r.header("cache-control"), Some("no-store"));

    // Oversized POST body (> 16 KiB, specifically MAX_WORKTREE_BODY_BYTES + 1) -> 413 payload_too_large.
    let prefix = r#"{"id":"wt_1","branch":""#;
    let suffix = r#""}"#;
    let exact_over = format!(
        "{prefix}{}{suffix}",
        "a".repeat(MAX_WORKTREE_BODY_BYTES + 1 - prefix.len() - suffix.len())
    );
    assert_eq!(exact_over.len(), MAX_WORKTREE_BODY_BYTES + 1);
    let r = send_worktree(
        Some(&svc),
        &post("/v1/worktrees", &hdr, exact_over.as_bytes()),
    );
    assert_eq!(r.status, 413);
    assert_eq!(code(&r), "payload_too_large");
    assert_eq!(r.header("cache-control"), Some("no-store"));

    // Flag-injection branch and path-traversal IDs fail closed with 400.
    let r = send_worktree(
        Some(&svc),
        &post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"wt_1","branch":"--upload-pack=evil"}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_request");

    let r = send_worktree(
        Some(&svc),
        &post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"../escape","branch":"feat/x"}"#,
        ),
    );
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "invalid_request");

    for bad_path in [
        "/v1/worktrees/..",
        "/v1/worktrees/CON",
        "/v1/worktrees/..%2fescape",
    ] {
        let r = send_worktree(Some(&svc), &delete_req(bad_path, &hdr));
        assert_eq!(r.status, 400, "{bad_path}");
        assert_eq!(code(&r), "invalid_id", "{bad_path}");
    }

    // Redirected outside-root target cannot be deleted via HTTP (403 forbidden_path).
    let sentinel = fix.outside.join("keep.txt");
    std::fs::write(&sentinel, "safe").unwrap();
    let _redirect =
        crate::storage::tests::RedirectGuard::new(fix.worktree_root.join("wt_esc"), &fix.outside);
    let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_esc", &hdr));
    assert_eq!(r.status, 403);
    assert_eq!(code(&r), "forbidden_path");
    assert!(sentinel.is_file());
}

#[test]
fn worktree_http_create_diff_and_delete_round_trip() {
    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-roundtrip");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // 1. POST /v1/worktrees -> 201 Created.
    let r = send_worktree(
        Some(&svc),
        &post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"wt_http1","branch":"feat/http-test","base_ref":"main"}"#,
        ),
    );
    assert_eq!(r.status, 201);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let created = body(&r);
    assert_eq!(created["schema_version"], 1);
    assert_eq!(created["worktree"]["id"], "wt_http1");
    assert_eq!(created["worktree"]["branch"], "feat/http-test");
    let wt_path = std::path::PathBuf::from(created["worktree"]["path"].as_str().unwrap());
    assert!(wt_path.is_dir());

    std::fs::create_dir(fix.worktree_root.join("unregistered")).unwrap();
    let listed = send_worktree(Some(&svc), &get("/v1/worktrees", &hdr));
    assert_eq!(listed.status, 200);
    assert_eq!(
        body(&listed)["worktrees"],
        json!([{
            "id": "wt_http1",
            "branch": "feat/http-test",
            "head_sha": created["worktree"]["head_sha"],
        }])
    );

    // 2. Edit a tracked file with a large diff and read bounded diff via GET.
    let mut big = String::from("hello world\n");
    for i in 0..50 {
        big.push_str(&format!("line {i:02} extra content for truncation test\n"));
    }
    std::fs::write(wt_path.join("README.md"), &big).unwrap();

    let r = send_worktree(
        Some(&svc),
        &get("/v1/worktrees/wt_http1/diff?max_bytes=128", &hdr),
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let diff_json = body(&r);
    assert_eq!(diff_json["schema_version"], 1);
    assert_eq!(diff_json["id"], "wt_http1");
    assert_eq!(diff_json["status_truncated"], false);
    assert_eq!(diff_json["stat_truncated"], false);
    assert_eq!(diff_json["truncated"], true);
    assert_eq!(diff_json["max_bytes"], 128);
    assert!(diff_json["diff"].as_str().unwrap().len() <= 128);
    assert!(diff_json["status"].as_str().unwrap().contains("README.md"));

    // HEAD /v1/worktrees/<id>/diff returns headers with empty body and matching Content-Length.
    let head_req = format!(
        "HEAD /v1/worktrees/wt_http1/diff?max_bytes=128 HTTP/1.1\r\nHost: 127.0.0.1\r\n{hdr}\r\n"
    );
    let hr = send_worktree(Some(&svc), head_req.as_bytes());
    assert_eq!(hr.status, 200);
    assert!(hr.body.is_empty());
    assert_eq!(hr.header("cache-control"), Some("no-store"));
    assert_eq!(hr.header("content-length"), r.header("content-length"));

    // Dirty DELETE without ?force=true returns 409 Conflict.
    let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_http1", &hdr));
    assert_eq!(r.status, 409);
    assert_eq!(code(&r), "conflict");

    // Restore file cleanly, then DELETE /v1/worktrees/wt_http1 -> 200 OK.
    std::fs::write(wt_path.join("README.md"), "hello world\n").unwrap();
    let r = send_worktree(Some(&svc), &delete_req("/v1/worktrees/wt_http1", &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    let del_json = body(&r);
    assert_eq!(del_json["worktree"]["id"], "wt_http1");
    assert_eq!(del_json["worktree"]["removed"], true);
    assert!(!wt_path.exists());
}

#[test]
fn worktree_routes_fail_closed_when_no_bearer_token_configured() {
    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-no-token");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };

    let requests = [
        post(
            "/v1/worktrees",
            "",
            br#"{"id":"wt_notok","branch":"feat/no-token"}"#,
        ),
        get("/v1/worktrees/wt_notok/diff", ""),
        delete_req("/v1/worktrees/wt_notok", ""),
    ];
    for raw in requests {
        let r = route_with_services(&raw, &snap, None, Some(&svc), None, at(NOW));
        assert_eq!(r.status, 503);
        assert_eq!(code(&r), "worktree_auth_required");
        assert_eq!(r.header("cache-control"), Some("no-store"));
    }
    assert!(!fix.worktree_root.join("wt_notok").exists());
}

#[test]
fn worktree_timeout_maps_to_504_gateway_timeout() {
    let ignored = map_worktree_error(WorktreeError::IgnoredUntrackedFiles { count: 3 });
    let ignored_body = String::from_utf8_lossy(&ignored.to_bytes()).into_owned();
    assert_eq!(ignored.status, 409);
    assert!(ignored_body.contains("ignored_untracked_files"));
    assert!(ignored_body.contains("\"count\":3"));
    assert!(!ignored_body.contains(".env"));
    let incomplete = map_worktree_error(WorktreeError::IgnoredInventoryIncomplete);
    assert_eq!(incomplete.status, 409);
    assert_eq!(code(&incomplete), "ignored_inventory_incomplete");

    let mapped = map_worktree_error(WorktreeError::TimedOut("exceeded 30000ms".into()));
    assert_eq!(mapped.status, 504);
    assert_eq!(code(&mapped), "git_timeout");
    assert_eq!(mapped.header("cache-control"), Some("no-store"));
    assert!(
        String::from_utf8_lossy(&mapped.to_bytes()).starts_with("HTTP/1.1 504 Gateway Timeout\r\n")
    );

    let fix = crate::worktrees::tests::TempGitFixture::new("fw-http-wt-timeout");
    let svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let r = send_worktree(
        Some(&svc),
        &post(
            "/v1/worktrees",
            &hdr,
            br#"{"id":"wt_to","branch":"feat/timeout-test","base_ref":"main"}"#,
        ),
    );
    assert_eq!(r.status, 201);

    let tight_svc = svc.with_git_timeout(Duration::from_nanos(1)).unwrap();
    let r = send_worktree(Some(&tight_svc), &get("/v1/worktrees/wt_to/diff", &hdr));
    assert_eq!(r.status, 504);
    assert_eq!(code(&r), "git_timeout");
    assert!(String::from_utf8_lossy(&r.to_bytes()).starts_with("HTTP/1.1 504 Gateway Timeout\r\n"));
}

#[test]
fn capacity_rejection_returns_503_without_consuming_id_and_same_id_retry_succeeds() {
    let root = crate::storage::tests::temp_root("fw-http-cap-retry");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    let runner = std::sync::Arc::new(crate::runner::tests::CappedStubRunner::new(1));
    let svc = SessionService::new(store, runner.clone());
    let hdr = auth(&format!("Bearer {TOKEN}"));

    let r = send_session(
            Some(&svc),
            &post(
                "/v1/threads",
                &hdr,
                br#"{"id":"thr_cap","title":"Cap Thread","provider":"claude","model":"claude-opus-4-6"}"#,
            ),
        );
    assert_eq!(r.status, 201);

    // Fill the single runner slot.
    let r = send_session(
            Some(&svc),
            &post(
                "/v1/delegates",
                &hdr,
                br#"{"id":"del_first","parent_thread_id":"thr_cap","provider":"codex","model":"gpt-5.3-codex","prompt":"First"}"#,
            ),
        );
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["delegate"]["state"], "working");

    // Second request hits 503 runner_at_capacity without persisting a failed delegate or emitting a wake.
    let retry_payload = br#"{"id":"del_retry","parent_thread_id":"thr_cap","provider":"claude","model":"claude-opus-4-6","prompt":"Retry me"}"#;
    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, retry_payload));
    assert_eq!(r.status, 503);
    assert_eq!(code(&r), "runner_at_capacity");
    assert!(svc.wakeup_events().is_empty());

    let r = send_session(Some(&svc), &get("/v1/delegates/del_retry", &hdr));
    assert_eq!(r.status, 404);
    assert_eq!(code(&r), "not_found");

    // Free slot 1 and retry with the exact same delegate ID.
    runner.finish_success("del_first", "done").unwrap();
    assert_eq!(svc.wakeups_for_thread("thr_cap").len(), 1);

    let r = send_session(Some(&svc), &post("/v1/delegates", &hdr, retry_payload));
    assert_eq!(r.status, 201);
    assert_eq!(body(&r)["delegate"]["id"], "del_retry");
    assert_eq!(body(&r)["delegate"]["state"], "working");

    runner.finish_success("del_retry", "retry done").unwrap();
    let wakes = svc.wakeups_for_thread("thr_cap");
    assert_eq!(wakes.len(), 2);
    assert!(
        wakes
            .iter()
            .all(|e| e.state == crate::threads::DelegateState::Completed)
    );

    let _ = std::fs::remove_dir_all(&root);
}
