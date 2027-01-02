#[test]
fn http_routes_require_bearer_auth_and_support_crud_and_run() {
    let root = temp_root("fw-custom-scripts-http");
    let store = CustomScriptsStore::new(&root);
    write_script(
        store.default_scripts_dir(),
        "echo_arg.py",
        "import sys\nprint('arg=' + (sys.argv[1] if len(sys.argv) > 1 else ''))\n",
    );
    let token = BearerToken::new(TEST_TOKEN).unwrap();
    let status_val = json!({});
    let providers_val = json!({});
    let snap = Snapshot {
        status: &status_val.into(),
        providers: &providers_val,
    };

    let call =
        |raw: &[u8]| route_with_custom_scripts(raw, &snap, Some(&store), Some(&token), test_now());

    // Unauthenticated GET /v1/custom-scripts -> 401.
    let unauth = call(b"GET /v1/custom-scripts HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(unauth.status, 401);

    // Missing token configuration also fails closed with 401.
    let no_token = route_with_custom_scripts(
        b"GET /v1/custom-scripts HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        &snap,
        Some(&store),
        None,
        test_now(),
    );
    assert_eq!(no_token.status, 401);

    // Authenticated POST /v1/custom-scripts -> 201.
    let body = r#"{"id":"echo_one","name":"Echo One","path":"echo_arg.py","invocation":"python"}"#;
    let create_req = authed("POST /v1/custom-scripts", body);
    let created = call(create_req.as_bytes());
    assert_eq!(created.status, 201);

    // Authenticated POST /v1/custom-scripts/echo_one/run -> 200 with stdout.
    let run_body = r#"{"args":["hello-fw"]}"#;
    let run_req = authed("POST /v1/custom-scripts/echo_one/run", run_body);
    let ran = call(run_req.as_bytes());
    assert_eq!(ran.status, 200);
    let parsed: serde_json::Value = serde_json::from_slice(&ran.body).unwrap();
    assert_eq!(parsed["result"]["success"], true);
    assert_eq!(parsed["result"]["stdout"], "arg=hello-fw\n");

    // Authenticated PUT /v1/custom-scripts/echo_one -> 200.
    let update_body = r#"{"description":"Updated description"}"#;
    let update_req = authed("PUT /v1/custom-scripts/echo_one", update_body);
    let updated = call(update_req.as_bytes());
    assert_eq!(updated.status, 200);
    let updated_json: serde_json::Value = serde_json::from_slice(&updated.body).unwrap();
    assert_eq!(updated_json["script"]["description"], "Updated description");

    // Authenticated GET /v1/custom-scripts/config -> 200.
    let cfg_req = authed("GET /v1/custom-scripts/config", "");
    let cfg_resp = call(cfg_req.as_bytes());
    assert_eq!(cfg_resp.status, 200);

    // Authenticated DELETE /v1/custom-scripts/echo_one -> 200.
    let del_req = authed("DELETE /v1/custom-scripts/echo_one", "");
    let deleted = call(del_req.as_bytes());
    assert_eq!(deleted.status, 200);

    // Corrupt store fails closed with 503 and is never overwritten.
    fs::write(store.file_path(), b"{not valid json").unwrap();
    let corrupt_req = authed("GET /v1/custom-scripts", "");
    let corrupt_resp = call(corrupt_req.as_bytes());
    assert_eq!(corrupt_resp.status, 503);
    assert_eq!(fs::read(store.file_path()).unwrap(), b"{not valid json");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_forbidden_env_keys_in_env_passthrough_and_tampered_store() {
    let root = temp_root("fw-custom-scripts-forbidden-env");
    let store = CustomScriptsStore::new(&root);
    write_script(store.default_scripts_dir(), "ok.py", "print('ok')\n");

    for key in [
        "LD_PRELOAD",
        "ld_preload",
        "PATH",
        "path",
        "FW_SCRIPT_SANDBOX",
        "fw_script_id",
        "NODE_OPTIONS",
        "PYTHONSTARTUP",
        "COMSPEC",
    ] {
        let mut req = script_req("bad_env_key", "ok.py", InvocationMethod::Python);
        req.env = BTreeMap::from([(key.into(), "1".into())]);
        let err = store.create(req, test_now());
        assert_eq!(
            err,
            Err(CustomScriptsError::InvalidInput("forbidden_env_key")),
            "env key {key} must be rejected"
        );

        let mut req = script_req("bad_passthrough", "ok.py", InvocationMethod::Python);
        req.permissions.allow_env_passthrough = vec![key.into()];
        let passthrough_err = store.create(req, test_now());
        assert_eq!(
            passthrough_err,
            Err(CustomScriptsError::InvalidInput("forbidden_env_key")),
            "allow_env_passthrough key {key} must be rejected"
        );
    }

    // Register a valid script, then verify run() also rejects forbidden env keys.
    store
        .create(
            script_req("good_one", "ok.py", InvocationMethod::Python),
            test_now(),
        )
        .expect("valid script should register");
    let env = BTreeMap::from([("FW_SCRIPT_SANDBOX".into(), "0".into())]);
    let run_req = RunCustomScriptRequest {
        env,
        ..Default::default()
    };
    let run_err = store.run("good_one", run_req, test_now());
    assert_eq!(
        run_err,
        Err(CustomScriptsError::InvalidInput("forbidden_env_key"))
    );

    // Tampering with custom-scripts.json on disk to inject LD_PRELOAD must fail closed on load/run.
    let mut raw_doc: serde_json::Value =
        serde_json::from_slice(&fs::read(store.file_path()).unwrap()).unwrap();
    raw_doc["scripts"][0]["env"] = json!({ "LD_PRELOAD": "/tmp/evil.so" });
    fs::write(
        store.file_path(),
        serde_json::to_vec_pretty(&raw_doc).unwrap(),
    )
    .unwrap();
    let run_err = store.run("good_one", RunCustomScriptRequest::default(), test_now());
    assert!(matches!(
        run_err,
        Err(CustomScriptsError::StoreUnavailable(_))
    ));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_posix_shell_extensions_on_direct_invocation() {
    let root = temp_root("fw-custom-scripts-shell-ext");
    let store = CustomScriptsStore::new(&root);

    for ext in ["sh", "bash", "zsh", "dash", "ksh", "fish"] {
        let filename = format!("run.{ext}");
        write_script(store.default_scripts_dir(), &filename, "echo nope\n");
        let err = store.create(
            script_req(
                &format!("direct_{ext}"),
                &filename,
                InvocationMethod::Direct,
            ),
            test_now(),
        );
        assert_eq!(
            err,
            Err(CustomScriptsError::PathForbidden(
                "shell_script_extension_forbidden"
            )),
            "Direct invocation must reject .{ext}"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_nonexistent_or_file_working_dir_on_create_and_update() {
    let root = temp_root("fw-custom-scripts-workdir");
    let store = CustomScriptsStore::new(&root);
    let script_file = write_script(store.default_scripts_dir(), "work.py", "print('ok')\n");
    let missing_dir = store.default_scripts_dir().join("does-not-exist");

    // Nonexistent working_dir rejected at create time (HTTP 400 InvalidInput, not runtime 500).
    let create_missing = store.create(
        CreateCustomScriptRequest {
            permissions: ScriptPermissions {
                working_dir: Some(missing_dir.to_string_lossy().into_owned()),
                ..ScriptPermissions::default()
            },
            ..script_req("missing_wd", "work.py", InvocationMethod::Python)
        },
        test_now(),
    );
    assert_eq!(
        create_missing,
        Err(CustomScriptsError::InvalidInput("working_dir_not_found"))
    );

    // Regular file passed as working_dir is rejected at create time.
    let create_file_wd = store.create(
        CreateCustomScriptRequest {
            permissions: ScriptPermissions {
                working_dir: Some(script_file.to_string_lossy().into_owned()),
                ..ScriptPermissions::default()
            },
            ..script_req("file_wd", "work.py", InvocationMethod::Python)
        },
        test_now(),
    );
    assert_eq!(
        create_file_wd,
        Err(CustomScriptsError::PathForbidden("redirected_working_dir"))
    );

    // Existing subdirectory succeeds on create, and updating to a nonexistent working_dir fails.
    let valid_wd = store.default_scripts_dir().join("subdir");
    fs::create_dir_all(&valid_wd).unwrap();
    let created = store
        .create(
            CreateCustomScriptRequest {
                permissions: ScriptPermissions {
                    working_dir: Some(valid_wd.to_string_lossy().into_owned()),
                    ..ScriptPermissions::default()
                },
                ..script_req("valid_wd", "work.py", InvocationMethod::Python)
            },
            test_now(),
        )
        .expect("existing working_dir inside allowlist should succeed");
    assert!(created.permissions.working_dir.is_some());

    let update_missing = store.update(
        "valid_wd",
        UpdateCustomScriptRequest {
            permissions: Some(ScriptPermissions {
                working_dir: Some(missing_dir.to_string_lossy().into_owned()),
                ..ScriptPermissions::default()
            }),
            ..UpdateCustomScriptRequest::default()
        },
        test_now(),
    );
    assert_eq!(
        update_missing,
        Err(CustomScriptsError::InvalidInput("working_dir_not_found"))
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn map_store_err_surfaces_wait_failure_survivor_note_without_raw_detail() {
    let some = map_store_err(CustomScriptsError::ExecutionWaitFailed {
        detail: "wait failed: os error 5; cleanup: 2 processes still running after kill".into(),
        survivors: Survivors::Some(2),
    });
    assert_eq!(some.status, 500);
    let body: serde_json::Value = serde_json::from_slice(&some.body).unwrap();
    assert_eq!(body["error"]["code"], "script_execution_failed");
    assert_eq!(
        body["error"]["message"],
        "2 processes still running after kill"
    );
    assert_eq!(body["survivors"], json!({ "status": "some", "count": 2 }));
    assert!(!String::from_utf8_lossy(&some.body).contains("os error 5"));

    let unknown = map_store_err(CustomScriptsError::ExecutionWaitFailed {
        detail: "wait failed: io".into(),
        survivors: Survivors::Unknown,
    });
    assert_eq!(unknown.status, 500);
    let body: serde_json::Value = serde_json::from_slice(&unknown.body).unwrap();
    assert_eq!(body["error"]["code"], "script_execution_failed");
    assert_eq!(
        body["error"]["message"],
        "process exit could not be verified"
    );
    assert_eq!(body["survivors"], json!({ "status": "unknown" }));

    let clean = map_store_err(CustomScriptsError::ExecutionWaitFailed {
        detail: "wait failed: io".into(),
        survivors: Survivors::None,
    });
    assert_eq!(clean.status, 500);
    let body: serde_json::Value = serde_json::from_slice(&clean.body).unwrap();
    assert_eq!(body["error"]["code"], "script_execution_failed");
    assert!(body["error"].get("message").is_none());
    assert!(body.get("survivors").is_none());
}
