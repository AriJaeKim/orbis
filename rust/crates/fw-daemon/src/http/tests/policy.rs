#[test]
fn file_policy_http_persistence_and_workspace_enforcement() {
    let dir = crate::storage::tests::temp_root("fw-policy");
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("demo", dir.clone());
    let other = crate::storage::tests::temp_root("other-workspace");
    roots.insert("otherworkspace", other);
    std::fs::write(dir.join("hidden.txt"), "private").unwrap();
    std::fs::write(dir.join("visible.txt"), "public").unwrap();
    let secret = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(secret).unwrap();
    let empty = json!({});
    let snap = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let call = |path: &str, body: Option<Value>, auth: bool| {
        let store = RagPolicyStore::new(&dir);
        let method = if body.is_some() { "POST" } else { "GET" };
        let data = body.map(|v| v.to_string()).unwrap_or_default();
        let header = if auth {
            format!("Authorization: Bearer {secret}\r\n")
        } else {
            String::new()
        };
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        route_full(
            raw.as_bytes(),
            &snap,
            RouteServices {
                workspace_roots: Some(&roots),
                rag_policy: Some(&store),
                ..Default::default()
            },
            Some(&token),
            &T3QuotaConfig::default(),
            Utc::now(),
        )
    };
    let api = "/v1/file-policy";
    let check = "/v1/file-policy/check";
    let policy = json!({"mode":"specific","allowed_roots":[dir],"blocked_paths":[dir.join("hidden.txt")],"blocked_globs":[]});
    assert_eq!(call(api, None, false).status, 401);
    assert_eq!(call(api, Some(policy.clone()), false).status, 401);
    assert_eq!(call(check, Some(json!({})), false).status, 401);
    assert_eq!(call(api, None, true).status, 200);
    assert_eq!(call(api, Some(policy.clone()), true).status, 200);
    assert_eq!(call(api, Some(json!({"extra":true})), true).status, 400);
    let get = call("/v1/file-policy", None, true);
    assert_eq!(serde_json::from_slice::<Value>(&get.body).unwrap(), policy);
    let result = call(check, Some(json!({"path":dir.join("hidden.txt")})), true);
    assert_eq!(
        serde_json::from_slice::<Value>(&result.body).unwrap()["allowed"],
        false
    );
    let decision: Value = serde_json::from_slice(&result.body).unwrap();
    assert_eq!(decision["mode"], "specific");
    assert_eq!(decision["matched_rule"], json!(dir.join("hidden.txt")));
    let tree = call("/v1/workspace/tree?root=demo", None, true);
    let listing = String::from_utf8(tree.body).unwrap();
    assert!(
        listing.contains("visible.txt") && !listing.contains("hidden.txt"),
        "{listing}"
    );
    assert!(!listing.contains("otherworkspace"));
    let file = call("/v1/workspace/file?root=demo&path=hidden.txt", None, true);
    assert_eq!(file.status, 403);
    assert!(
        String::from_utf8(file.body)
            .unwrap()
            .contains("file_policy_blocked")
    );
    let mut modes = json!({"mode":"specific","allowed_roots":[],"blocked_paths":["hidden.txt"],"blocked_globs":[]});
    let hidden = "/v1/workspace/file?root=demo&path=hidden.txt";
    for (mode, expected) in [("specific", 403), ("exclusions", 403), ("full_access", 200)] {
        modes["mode"] = json!(mode);
        assert_eq!(call(api, Some(modes.clone()), true).status, 200);
        assert_eq!(call(hidden, None, true).status, expected);
        let result = call(check, Some(json!({"path":dir.join("hidden.txt")})), true);
        let decision: Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(decision["mode"], mode);
        assert_eq!(decision["allowed"], expected == 200);
        if mode == "specific" {
            assert_eq!(decision["reason"], "mode:specific (no allowed folders)");
            assert_eq!(call("/v1/workspace/tree?root=demo", None, true).status, 403);
        }
    }
    let child = dir.join("removed");
    std::fs::create_dir(&child).unwrap();
    let allowed = json!({"allowed_roots":[dir],"blocked_paths":[],"blocked_globs":[]});
    assert_eq!(call(api, Some(allowed), true).status, 200);
    assert_eq!(call("/v1/workspace/git?root=demo", None, true).status, 403);
    let saved =
        json!({"mode":"specific","allowed_roots":[child],"blocked_paths":[],"blocked_globs":[]});
    assert_eq!(call(api, Some(saved.clone()), true).status, 200);
    std::fs::remove_dir(&child).unwrap();
    let loaded = crate::file_policy::load(Some(&dir)).unwrap();
    assert!(!crate::file_policy::visible_path(&child, &loaded));
    let get = call(api, None, true);
    assert_eq!(get.status, 200);
    assert_eq!(serde_json::from_slice::<Value>(&get.body).unwrap(), saved);
    assert_eq!(call(api, Some(saved), true).status, 400);
    assert_eq!(call(api, Some(policy), true).status, 200);
    std::fs::write(dir.join("file-policy.json"), "broken").unwrap();
    assert_eq!(
        call("/v1/workspace/file?root=demo&path=visible.txt", None, true).status,
        403
    );
    assert_eq!(call(api, None, true).status, 503);
    let reset = json!({"mode":"specific","allowed_roots":[],"blocked_paths":[],"blocked_globs":[]});
    assert_eq!(call(api, Some(reset), true).status, 200);
    assert_eq!(call(hidden, None, true).status, 403);
}
#[test]
fn mcp_manager_requires_bearer_and_checks_route_methods() {
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    for (method, path, expected) in [
        ("GET", "/v1/packs", Resource::Packs),
        ("POST", "/v1/packs", Resource::Packs),
        ("PUT", "/v1/packs/music", Resource::Pack("music")),
        ("DELETE", "/v1/packs/music", Resource::Pack("music")),
        (
            "POST",
            "/v1/packs/music/export",
            Resource::PackExport("music"),
        ),
        (
            "PUT",
            "/v1/packs/music/waivers",
            Resource::PackWaivers("music"),
        ),
        ("GET", "/v1/pack-removals", Resource::PackRemovals),
        ("POST", "/v1/pack-removals", Resource::PackRemovals),
        (
            "DELETE",
            "/v1/pack-removals/one",
            Resource::PackRemoval("one"),
        ),
        (
            "GET",
            "/v1/review-process",
            Resource::ReviewProcess(crate::review_process_routes::Target::Root),
        ),
        (
            "PUT",
            "/v1/review-process",
            Resource::ReviewProcess(crate::review_process_routes::Target::Root),
        ),
        (
            "POST",
            "/v1/review-process/profiles",
            Resource::ReviewProcess(crate::review_process_routes::Target::Profiles),
        ),
        (
            "DELETE",
            "/v1/review-process/profiles/custom-a",
            Resource::ReviewProcess(crate::review_process_routes::Target::Profile("custom-a")),
        ),
        ("GET", "/v1/harnesses", Resource::CustomHarnesses),
        ("POST", "/v1/harnesses", Resource::CustomHarnesses),
        (
            "DELETE",
            "/v1/harnesses?id=example",
            Resource::CustomHarnesses,
        ),
        ("GET", "/v1/mcp", Resource::McpConfigs),
        ("POST", "/v1/mcp/servers", Resource::McpServers),
        (
            "PATCH",
            "/v1/mcp/servers/example",
            Resource::McpServer("example"),
        ),
        (
            "DELETE",
            "/v1/mcp/servers/example?targets=codex",
            Resource::McpServer("example"),
        ),
    ] {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let head = parse_head(raw.as_bytes()).unwrap();
        for bearer in [None, Some(&token)] {
            let result = preflight_head(&head, bearer, false, false, true, false);
            assert_eq!(result.err().unwrap().status, 401);
        }
        let raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n"
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        let result = preflight_head(&head, Some(&token), false, false, true, false);
        assert!(result.is_ok_and(|resource| resource == expected));
    }
    let head = parse_head(b"GET /v1/mcp/servers HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer 0123456789abcdef0123456789abcdef\r\n\r\n").unwrap();
    let result = preflight_head(&head, Some(&token), false, false, false, false);
    assert_eq!(result.err().unwrap().status, 405);
}

#[test]
fn custom_scripts_and_hook_timers_writes_and_runs_require_bearer() {
    const TOK: &str = "0123456789abcdef0123456789abcdef";
    let token = BearerToken::new(TOK).unwrap();
    let cookie = format!(
        "Cookie: {}={}\r\n",
        token.session_cookie(),
        token.legacy_browser_cookie()
    );

    // Read-only GET routes remain reachable with a console session cookie.
    for (path, expected) in [
        ("/v1/custom-scripts", Resource::CustomScripts),
        ("/v1/custom-scripts/config", Resource::CustomScriptsConfig),
        ("/v1/custom-scripts/s1", Resource::CustomScript("s1")),
        ("/v1/hook-timers", Resource::HookTimers),
        ("/v1/hook-timers/ht-1", Resource::HookTimer("ht-1")),
        ("/v1/hook-timers/ht-1/logs", Resource::HookTimerLogs("ht-1")),
    ] {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{cookie}\r\n");
        let head = parse_head(raw.as_bytes()).unwrap();
        assert!(
            preflight_head(&head, Some(&token), false, false, true, false)
                .is_ok_and(|r| r == expected),
            "GET {path} should allow cookie auth"
        );
        assert_eq!(
            preflight_head(&head, Some(&token), false, false, false, false)
                .err()
                .unwrap()
                .status,
            401,
            "GET {path} must reject cookie when cookie auth disabled"
        );
    }

    // All mutating and execution routes strictly require the primary bearer even with
    // a valid cookie and matching Origin header.
    for (method, path, expected) in [
        ("POST", "/v1/custom-scripts", Resource::CustomScripts),
        ("HEAD", "/v1/custom-scripts", Resource::CustomScripts),
        ("PUT", "/v1/custom-scripts/config", Resource::CustomScriptsConfig),
        ("HEAD", "/v1/custom-scripts/config", Resource::CustomScriptsConfig),
        ("PUT", "/v1/custom-scripts/s1", Resource::CustomScript("s1")),
        ("PATCH", "/v1/custom-scripts/s1", Resource::CustomScript("s1")),
        ("DELETE", "/v1/custom-scripts/s1", Resource::CustomScript("s1")),
        ("POST", "/v1/custom-scripts/s1/run", Resource::CustomScriptRun("s1")),
        ("POST", "/v1/hook-timers", Resource::HookTimers),
        ("HEAD", "/v1/hook-timers", Resource::HookTimers),
        ("PATCH", "/v1/hook-timers/ht-1", Resource::HookTimer("ht-1")),
        ("DELETE", "/v1/hook-timers/ht-1", Resource::HookTimer("ht-1")),
        ("POST", "/v1/hook-timers/ht-1/run", Resource::HookTimerRun("ht-1")),
    ] {
        let cookie_raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nOrigin: http://127.0.0.1:7777\r\n{cookie}\r\n"
        );
        let cookie_head = parse_head(cookie_raw.as_bytes()).unwrap();
        assert_eq!(
            preflight_head(&cookie_head, Some(&token), false, false, true, false)
                .err()
                .unwrap()
                .status,
            401,
            "{method} {path} must reject cookie-only auth"
        );

        let unauth_raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n\r\n");
        let unauth_head = parse_head(unauth_raw.as_bytes()).unwrap();
        assert_eq!(
            preflight_head(&unauth_head, Some(&token), false, false, true, false)
                .err()
                .unwrap()
                .status,
            401,
            "{method} {path} must reject unauthenticated requests"
        );

        let bearer_raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nAuthorization: Bearer {TOK}\r\n\r\n"
        );
        let bearer_head = parse_head(bearer_raw.as_bytes()).unwrap();
        assert!(
            preflight_head(&bearer_head, Some(&token), false, false, true, false)
                .is_ok_and(|r| r == expected),
            "{method} {path} should allow bearer auth"
        );
    }
}
