#[test]
fn review_packet_context_is_stable_across_git_configurations() {
    let fix = TempGitFixture::new("fw-review-context");
    let git = |args: &[&str]| run_test_git(&fix.repo, args).trim_end().to_owned();
    let content = (0..120)
        .map(|line| format!("context line {line:03} {}", "x".repeat(100)))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(fix.repo.join("large.txt"), &content).unwrap();
    git(&["add", "large.txt"]);
    git(&["commit", "-m", "add large context file"]);
    let base = git(&["rev-parse", "HEAD"]);
    fs::write(
        fix.repo.join("large.txt"),
        content.replacen("context line 060", "changed line 060", 1),
    )
    .unwrap();
    git(&["commit", "-am", "change one line"]);
    let head = git(&["rev-parse", "HEAD"]);

    let svc = WorktreeConfig::from_json(&json!({
        "enabled": true,
        "reviews_enabled": true,
        "worktree_root": fix.worktree_root,
        "default_repo": fix.repo,
    }))
    .unwrap()
    .build_service()
    .unwrap()
    .unwrap();
    let input = |cap| ReviewRequest {
        worktree_id: None,
        repo_ref: Some("default".into()),
        base_ref: base.clone(),
        head_sha: head.clone(),
        reviewer_profile: None,
        max_diff_bytes: Some(cap),
    };
    let receipts = ReviewReceipts::default();

    git(&["config", "diff.context", "3"]);
    let context_three = receipts.create(&svc, input(8 * 1024), 0).unwrap();
    git(&["config", "diff.context", "60"]);
    let context_sixty = receipts.create(&svc, input(8 * 1024), 0).unwrap();

    assert_eq!(context_three.packet_format_version, "review_diff_packet.v3");
    assert_eq!(context_three.diff_sha256, context_sixty.diff_sha256);
    assert!(context_three.coverage_complete);
    assert!(context_sixty.coverage_complete);
    assert!(!context_three.truncated);
    assert!(!context_sixty.truncated);

    let tiny_cap = receipts.create(&svc, input(32), 0).unwrap();
    assert!(tiny_cap.truncated);
    assert!(!tiny_cap.coverage_complete);
}

#[test]
fn review_analytics_emission_persists_verdicts_and_fails_open() {
    use crate::analytics_sqlite::{
        AnalyticsStore, AnalyticsWorker, GroupBy, ScorecardQuery, day_range_to_utc_ms,
    };
    use crate::storage::tests::TempDir;

    let fix = TempGitFixture::new("fw-review-analytics");
    let head = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
    let svc = WorktreeService::new(fix.worktree_root.clone(), fix.repo.clone()).unwrap();
    let state = TempDir::new("fw-review-analytics-state");
    let worker = AnalyticsWorker::spawn(state.path().to_path_buf());
    let receipts = ReviewReceipts::default().with_analytics(worker.emitter());
    let base_ms = day_range_to_utc_ms(20261225, 20261225).unwrap().0 + 60_000;

    let receipt = receipts
        .create(&svc, request("default", head.trim(), head.trim()), base_ms)
        .unwrap();
    assert!(
        receipts
            .record_verdict(
                &receipt.review_id,
                "anthropic",
                "claude-opus-5-6",
                "claude",
                "gemini",
                "rust",
                "w3",
                1,
                ReviewVerdict::Accept,
                base_ms + 600_000,
            )
            .unwrap()
    );
    worker.emitter().flush_for_test();
    let sc = AnalyticsStore::for_state_dir(state.path())
        .query_scorecard(&ScorecardQuery {
            window_label: "7d".into(),
            start_day: 20261220,
            end_day: 20261225,
            repo: None,
            group_by: GroupBy::None,
        })
        .unwrap();
    assert_eq!(sc.data_completeness.reviews_total, 1);
    assert_eq!(sc.kpis.first_pass_accept_rate, Some(1.0));

    // Disconnected emitter never blocks or fails receipt creation.
    let fail_open =
        ReviewReceipts::default().with_analytics(AnalyticsEmitter::disconnected_for_test());
    assert!(
        fail_open
            .create(&svc, request("default", head.trim(), head.trim()), base_ms)
            .is_ok()
    );
}
