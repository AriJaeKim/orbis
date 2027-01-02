#[test]
fn http_routes_enforce_auth_methods_and_cache_control() {
    let tmp = TempDirGuard::new("http-routes");
    let home = tmp.path.join("home");
    fs::create_dir_all(&home).expect("home");
    populate_clean_native_auth(&home);
    let schedules_path = tmp.path.join(SCHEDULES_FILE_NAME);
    write_file(
        &schedules_path,
        &serde_json::to_string(&json!({ "version": 1, "items": [] })).expect("schedules"),
    );
    let web_ui = home.join("index.html");
    write_file(&web_ui, "<html></html>");

    let now = Utc::now();
    let status = fresh_snapshot(now);
    let providers_val = json!({});
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers_val,
    };
    let paths = StandaloneCutoverPaths {
        home_dir: Some(home),
        schedules_path: Some(schedules_path),
        web_ui_index_path: Some(web_ui),
    };
    let token = BearerToken::new(TEST_TOKEN).expect("token");

    {
        let path = STANDALONE_CUTOVER_PATH;
        // 1. No configured token -> 401 fail-closed
        let no_cfg = route_with_standalone_cutover_paths(
            &http_req("GET", path, ""),
            &snap,
            Some(&paths),
            None,
            now,
        );
        assert_eq!(no_cfg.status, 401);

        // 2. Missing Authorization header -> 401
        let missing_auth = route_with_standalone_cutover_paths(
            &http_req("GET", path, ""),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(missing_auth.status, 401);

        // 3. Wrong bearer token -> 401
        let wrong_auth = route_with_standalone_cutover_paths(
            &http_req(
                "GET",
                path,
                &format!("Authorization: Bearer {WRONG_TOKEN}\r\n"),
            ),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(wrong_auth.status, 401);

        // 4. Valid GET -> 200 with Cache-Control: no-store and structured JSON
        let ok_get = route_with_standalone_cutover_paths(
            &http_req(
                "GET",
                path,
                &format!("Authorization: Bearer {TEST_TOKEN}\r\n"),
            ),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(ok_get.status, 200);
        assert!(
            ok_get
                .headers
                .iter()
                .any(|(k, v)| k.eq_ignore_ascii_case("cache-control") && v == "no-store"),
            "expected Cache-Control: no-store, got {:?}",
            ok_get.headers
        );
        let parsed: Value = serde_json::from_slice(&ok_get.body).expect("json body");
        assert_eq!(parsed["schema_version"], SCHEMA_VERSION);
        assert_eq!(parsed["ready"], true);
        assert_eq!(parsed["blockers"], json!([]));
        assert_eq!(parsed["providers"]["status"], "pass");
        assert_eq!(parsed["schedules"]["status"], "pass");
        assert_eq!(parsed["daemon"]["status"], "pass");

        // 5. Unexpected query parameter -> 400
        let bad_query = route_with_standalone_cutover_paths(
            &http_req(
                "GET",
                &format!("{path}?foo=bar"),
                &format!("Authorization: Bearer {TEST_TOKEN}\r\n"),
            ),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(bad_query.status, 400);

        // 6. Valid HEAD -> 200 with empty body
        let ok_head = route_with_standalone_cutover_paths(
            &http_req(
                "HEAD",
                path,
                &format!("Authorization: Bearer {TEST_TOKEN}\r\n"),
            ),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(ok_head.status, 200);
        assert!(ok_head.body.is_empty());

        // 7. Disallowed method -> 405
        let post_resp = route_with_standalone_cutover_paths(
            &http_req(
                "POST",
                path,
                &format!("Authorization: Bearer {TEST_TOKEN}\r\n"),
            ),
            &snap,
            Some(&paths),
            Some(&token),
            now,
        );
        assert_eq!(post_resp.status, 405);
    }
}
