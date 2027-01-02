#[test]
fn from_config_loads_explicit_roots_or_safe_default() {
    let dir = make_temp_dir("cfg");
    let sub = dir.join("repo_a");
    fs::create_dir_all(&sub).unwrap();

    // Explicit object config
    let cfg_obj = json!({
        "workspace_roots": { "alpha": sub.to_string_lossy() },
        "workspace_protected_dirs": ["SecretsDir"]
    });
    let roots_obj = WorkspaceRoots::from_config(&cfg_obj, &dir, None);
    assert_eq!(roots_obj.names(), vec!["alpha"]);
    assert!(roots_obj.is_blocked_segment("secretsdir"));

    // Explicit empty object stays fail-closed
    let cfg_empty = json!({ "workspace_roots": {} });
    let roots_empty = WorkspaceRoots::from_config(&cfg_empty, &dir, Some(&sub));
    assert!(roots_empty.is_empty());
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let token = "workspace-secret-token-1234567890abcdef";
    let auth = BearerToken::new(token).unwrap();
    let map = std::env::home_dir()
        .unwrap()
        .join(".fleet-watch/ARCHITECTURE_MAP.md");
    let path = map
        .display()
        .to_string()
        .replace('\\', "/")
        .replace(' ', "%20");
    let req = get_req(&format!("{WORKSPACE_FILE_PATH}?path={path}"), Some(token));
    for disabled in [None, Some(&roots_empty)] {
        let res = route_with_workspace_roots(&req, &snap, disabled, Some(&auth), Utc::now());
        assert_eq!(res.status, 503);
        assert!(String::from_utf8_lossy(&res.body).contains("workspace_unavailable"));
    }

    // Absent config falls back to default_repo_root when supplied (absolute or relative to skill_dir)
    let cfg_absent = json!({});
    let roots_default = WorkspaceRoots::from_config(&cfg_absent, &dir, Some(&sub));
    assert_eq!(roots_default.names(), vec!["repo_a"]);
    let roots_rel_default =
        WorkspaceRoots::from_config(&cfg_absent, &dir, Some(Path::new("repo_a")));
    assert_eq!(roots_rel_default.names(), vec!["repo_a"]);

    // Cookie auth: rejected without web_host, accepted with web_host + fw_session cookie
    let ui_html = dir.join("index.html");
    fs::write(&ui_html, "<html></html>").unwrap();
    let web_host = WebHostConfig::new().with_web_ui_index_path(&ui_html);
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let tok_str = "workspace-secret-token-1234567890abcdef";
    let tok = BearerToken::new(tok_str).unwrap();
    let legacy = tok.legacy_browser_cookie();
    let cookie_req = get_req_cookie("/v1/workspace/tree?root=alpha", &legacy);
    let without_wh = route_with_workspace_roots_and_web_host(
        &cookie_req,
        &snap,
        Some(&roots_obj),
        None,
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(without_wh.status, 401);
    let with_wh = route_with_workspace_roots_and_web_host(
        &cookie_req,
        &snap,
        Some(&roots_obj),
        Some(&web_host),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(with_wh.status, 200);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_worktree_dot_git_file_is_omitted_and_blocked() {
    let dir = make_temp_dir("wt-dot-git");
    fs::write(
        dir.join(".git"),
        "gitdir: /example/repo/.git/worktrees/wt1\n",
    )
    .unwrap();
    fs::write(dir.join("README.md"), "# Worktree\n").unwrap();

    let mut roots = WorkspaceRoots::new();
    roots.insert("wt", dir.clone());
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let tok_str = "workspace-secret-token-1234567890abcdef";
    let tok = BearerToken::new(tok_str).unwrap();

    let tree = route_with_workspace_roots(
        &get_req("/v1/workspace/tree?root=wt", Some(tok_str)),
        &snap,
        Some(&roots),
        Some(&tok),
        Utc::now(),
    );
    assert_eq!(tree.status, 200);
    let tv: Value = serde_json::from_slice(&tree.body).unwrap();
    let names: Vec<&str> = tv["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["README.md"]);

    for blocked in [
        "/v1/workspace/file?root=wt&path=.git",
        "/v1/workspace/file?root=wt&path=.git.",
        "/v1/workspace/file?root=wt&path=.git",
    ] {
        let r = route_with_workspace_roots(
            &get_req(blocked, Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r.status, 403, "expected 403 for {blocked}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parse_bracket_count_extracts_ahead_and_behind() {
    assert_eq!(
        parse_bracket_count("main...origin/main [ahead 3, behind 2]", "ahead "),
        3
    );
    assert_eq!(
        parse_bracket_count("main...origin/main [ahead 3, behind 2]", "behind "),
        2
    );
    assert_eq!(parse_bracket_count("main...origin/main", "ahead "), 0);
}
