#[test]
fn worktree_prune_requires_auth_and_reports_preview() {
    let f = crate::worktrees::tests::TempGitFixture::new("fw-http-prune");
    let s = WorktreeService::new(&f.worktree_root, &f.repo).unwrap();
    std::fs::create_dir(f.worktree_root.join("empty")).unwrap();
    let send =
        |hdr: &str, data: &[u8]| send_worktree(Some(&s), &post("/v1/worktrees/prune", hdr, data));
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let preview = br#"{"dry_run":true,"min_idle_secs":60}"#;
    assert_eq!(send("", preview).status, 401);
    assert_eq!(send(&hdr, b"{}").status, 400);
    for value in ["null", "0", "59", "2592001"] {
        let data = format!(r#"{{"dry_run":true,"min_idle_secs":{value}}}"#);
        assert_eq!(send(&hdr, data.as_bytes()).status, 400);
    }
    let response = send(&hdr, preview);
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["candidates"], json!([]));
    assert!(f.worktree_root.join("empty").exists());
}
