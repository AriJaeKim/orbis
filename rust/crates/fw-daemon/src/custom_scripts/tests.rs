    use super::*;
    use crate::{
        http::{BearerToken, Snapshot, route_with_custom_scripts},
        storage::tests::{RedirectFixture, temp_root},
    };

    const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef";
    const TEST_TIMEOUT_MS: u64 = 250;
    const TEST_MAX_TIMEOUT_ELAPSED_MS: u64 = 5_000;
    const TEST_TRUNCATION_SLACK_BYTES: usize = 16;

    fn test_now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_760_000_000, 0).expect("valid timestamp")
    }

    fn write_script(dir: &Path, name: &str, content: &str) -> PathBuf {
        fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    fn script_req(id: &str, path: &str, invocation: InvocationMethod) -> CreateCustomScriptRequest {
        CreateCustomScriptRequest {
            id: Some(id.into()),
            name: id.into(),
            description: String::new(),
            path: path.into(),
            invocation,
            default_args: Vec::new(),
            env: BTreeMap::new(),
            permissions: ScriptPermissions::default(),
        }
    }

    fn authed(target: &str, body: &str) -> String {
        format!(
            "{target} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn policy_is_checked_on_create_edit_and_each_run() {
        let root = temp_root("script-policy");
        let store = CustomScriptsStore::new(&root);
        let path = write_script(&root, "outside.py", "print(1)");
        let mut req: CreateCustomScriptRequest = serde_json::from_value(json!({
            "name":"Example", "path":path, "invocation":"python"
        })).unwrap();
        assert!(matches!(
            store.create(req.clone(), test_now()),
            Err(CustomScriptsError::PathForbidden(_))
        ));
        req.permissions.policy = RunPolicy::Unrestricted;
        let record = store.create(req, test_now()).unwrap();
        let mut edit = UpdateCustomScriptRequest {
            permissions: Some(ScriptPermissions { policy: RunPolicy::Confirm, ..Default::default() }),
            ..Default::default()
        };
        assert!(store.update(&record.id, edit.clone(), test_now()).is_err());
        edit.path = Some(
            write_script(store.default_scripts_dir(), "inside.py", "print(1)")
                .to_string_lossy()
                .into_owned(),
        );
        let saved = store.update(&record.id, edit, test_now()).unwrap();
        assert!(saved.updated_at_ms > record.updated_at_ms);
        for revision in [None, Some(record.updated_at_ms)] {
            let run = RunCustomScriptRequest { confirmed_revision: revision, ..Default::default() };
            assert_eq!(store.run(&saved.id, run, test_now()), Err(CustomScriptsError::ConfirmationRequired));
        }
        let confirmed_revision = Some(saved.updated_at_ms);
        let approved = RunCustomScriptRequest { confirmed_revision, ..Default::default() };
        for unseen in [
            RunCustomScriptRequest { args: vec!["--force".into()], ..approved.clone() },
            RunCustomScriptRequest {
                env: [("TARGET".to_string(), "prod".to_string())].into(), ..approved.clone()
            },
        ] {
            assert_eq!(store.run(&saved.id, unseen, test_now()),
                Err(CustomScriptsError::InvalidInput("confirm_run_overrides_forbidden")));
        }
        assert!(store.run(&saved.id, approved, test_now()).unwrap().success);
        assert_eq!(store.run(&saved.id, Default::default(), test_now()),
            Err(CustomScriptsError::ConfirmationRequired));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_changed_or_unpinned_confirmed_script_needs_a_new_approval() {
        let root = temp_root("script-pin");
        let store = CustomScriptsStore::new(&root);
        let path = write_script(store.default_scripts_dir(), "pin.py", "print(1)");
        let mut req = script_req("pin", "pin.py", InvocationMethod::Python);
        req.permissions.policy = RunPolicy::Confirm;
        let mut approved = store.create(req, test_now()).unwrap();
        assert_eq!(approved.script_blake3, Some(blake3::hash(b"print(1)").to_hex().to_string()));
        let run = |revision: i64| {
            let confirmed_revision = Some(revision);
            let req = RunCustomScriptRequest { confirmed_revision, ..Default::default() };
            store.run("pin", req, test_now())
        };
        assert_eq!(run(approved.updated_at_ms).unwrap().stdout.trim(), "1");
        // The approved revision stops working after an edit, and stays dead if it is undone.
        for content in ["print(2)", "print(1)"] {
            fs::write(&path, content).unwrap();
            let old = approved.updated_at_ms;
            assert_eq!(run(old), Err(CustomScriptsError::ConfirmationRequired), "{content}");
            assert_eq!(run(old), Err(CustomScriptsError::ConfirmationRequired), "{content}");
            approved = store.get("pin").unwrap();
            assert!(approved.updated_at_ms > old);
            assert!(run(approved.updated_at_ms).unwrap().success);
        }
        // A record written before pins existed has nothing to compare, so it asks again.
        let saved = fs::read_to_string(store.file_path()).unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(&saved).unwrap();
        doc["scripts"][0].as_object_mut().unwrap().remove("script_blake3").unwrap();
        fs::write(store.file_path(), doc.to_string()).unwrap();
        assert_eq!(run(approved.updated_at_ms), Err(CustomScriptsError::ConfirmationRequired));
        assert_eq!(store.get("pin").unwrap().script_blake3, approved.script_blake3);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn passthrough_leaks_no_daemon_or_provider_credential() {
        const INNER: &str = "FW_TEST_PASSTHROUGH_INNER";
        if std::env::var_os(INNER).is_none() {
            // Run this test again in a process that really holds the credentials.
            let status = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "custom_scripts::tests::passthrough_leaks_no_daemon_or_provider_credential"])
                .env("FW_TEST_PASSTHROUGH_INNER", "1")
                .env("FW_LOCAL_API_TOKEN", TEST_TOKEN)
                .env("ANTHROPIC_API_KEY", TEST_TOKEN)
                .env("APP_MODE", "fast")
                .status();
            assert!(status.unwrap().success());
            return;
        }
        let root = temp_root("script-passthrough");
        let store = CustomScriptsStore::new(&root);
        write_script(store.default_scripts_dir(), "env.py", "print(1)");
        let req = script_req("env", "env.py", InvocationMethod::Python);
        let mut record = store.create(req, test_now()).unwrap();
        record.permissions.allow_env_passthrough =
            ["FW_LOCAL_API_TOKEN", "ANTHROPIC_API_KEY", "APP_MODE"].map(String::from).to_vec();
        assert!(validate_permissions(&record.permissions, &[]).is_err());
        let path = Path::new(&record.path);
        let cmd = build_shell_free_command(&record, path, &root, &[], &BTreeMap::new(), &[], false);
        let has = |name: &str| cmd.get_envs().any(|(key, _)| key.eq_ignore_ascii_case(name));
        assert!(!has("FW_LOCAL_API_TOKEN") && !has("ANTHROPIC_API_KEY"));
        assert!(has("APP_MODE"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_version_probe_that_fails_or_hangs_reports_nothing() {
        let started = Instant::now();
        for (code, limit_secs, expected) in [
            ("print('v24.0.0')", 30, Some("v24.0.0")),
            ("print('v24.0.0', flush=True); raise SystemExit(3)", 30, None),
            ("import time; print('v24.0.0', flush=True); time.sleep(300)", 2, None),
        ] {
            let mut cmd = child_env::command(python_executable(), child_env::Child::Tool);
            let printed = probe_stdout(cmd.args(["-c", code]), Duration::from_secs(limit_secs));
            assert_eq!(printed.as_deref().map(str::trim), expected, "{code}");
        }
        assert!(started.elapsed() < Duration::from_secs(120));
    }

    #[test]
    fn a_run_reports_and_applies_its_enforcement() {
        let root = temp_root("script-enforcement");
        let store = CustomScriptsStore::new(&root);
        let node = probe_node_version().is_some_and(|v| node_permission_support(&v).0);
        write_script(store.default_scripts_dir(), "w.py", "open('py.txt', 'w')");
        write_script(store.default_scripts_dir(), "w.js", "require('fs').writeFileSync('js.txt', '')");
        for (file, invocation, by_runtime) in
            [("w.py", InvocationMethod::Python, false), ("w.js", InvocationMethod::Node, node)]
        {
            if invocation == InvocationMethod::Node && !node {
                continue;
            }
            for read_only_fs in [true, false] {
                let mut req = script_req(&format!("{}_{read_only_fs}", invocation.as_str()), file, invocation);
                req.permissions.read_only_fs = read_only_fs;
                let id = store.create(req, test_now()).unwrap().id;
                let run = store.run(&id, Default::default(), test_now()).unwrap();
                let blocked = read_only_fs && (cfg!(windows) || by_runtime);
                assert_eq!(run.success, !blocked, "{id}: {}", run.stderr);
                assert_eq!(run.enforcement_mode.ends_with("+node_permissions"), by_runtime && read_only_fs);
                assert_eq!(run.unenforced.contains(&"filesystem".into()), read_only_fs && !blocked);
                assert!(run.unenforced.contains(&"network".into()));
            }
        }
        for (version, expected) in
            [("v22.12.0", false), ("v22.13.0", true), ("v23.4.0", false), ("v24.1.0", true), ("", false)]
        {
            assert_eq!(node_permission_support(version).0, expected, "{version}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn crud_lifecycle_and_atomic_persistence() {
        let root = temp_root("fw-custom-scripts-crud");
        let store = CustomScriptsStore::new(&root);
        let script_path = write_script(store.default_scripts_dir(), "hello.py", "print('hello world')\n");

        let created = store
            .create(
                CreateCustomScriptRequest {
                    id: Some("hello_script".into()),
                    name: "Hello Script".into(),
                    description: "Prints a greeting".into(),
                    path: "hello.py".into(),
                    invocation: InvocationMethod::Python,
                    default_args: vec!["--flag".into()],
                    env: BTreeMap::from([("FW_CUSTOM_MODE".into(), "demo".into())]),
                    permissions: ScriptPermissions::default(),
                },
                test_now(),
            )
            .expect("create should succeed");
        assert_eq!(created.id, "hello_script");
        assert_eq!(created.name, "Hello Script");
        assert_eq!(PathBuf::from(&created.path), fs::canonicalize(&script_path).unwrap());

        // Duplicate ID is rejected.
        let dup = store.create(script_req("hello_script", "hello.py", InvocationMethod::Python), test_now());
        assert_eq!(dup, Err(CustomScriptsError::DuplicateId));

        // Read back via fresh store instance to prove disk persistence.
        let reloaded = CustomScriptsStore::new(&root);
        let fetched = reloaded.get("hello_script").expect("get should succeed");
        assert_eq!(fetched.id, "hello_script");

        // Update name and disable script.
        let mut perms = fetched.permissions;
        perms.enabled = false;
        let updated = reloaded
            .update(
                "hello_script",
                UpdateCustomScriptRequest {
                    name: Some("Hello Script v2".into()),
                    permissions: Some(perms),
                    ..UpdateCustomScriptRequest::default()
                },
                test_now(),
            )
            .expect("update should succeed");
        assert_eq!(updated.name, "Hello Script v2");
        assert!(!updated.permissions.enabled);

        // Disabled script cannot run.
        let run_disabled = reloaded.run("hello_script", Default::default(), test_now());
        assert_eq!(run_disabled, Err(CustomScriptsError::ScriptDisabled));

        // Delete script.
        let deleted = reloaded.delete("hello_script").expect("delete should succeed");
        assert_eq!(deleted.id, "hello_script");
        assert_eq!(reloaded.get("hello_script"), Err(CustomScriptsError::NotFound));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_path_traversal_outside_allowlist_and_reparse_redirects() {
        let root = temp_root("fw-custom-scripts-paths");
        let store = CustomScriptsStore::new(&root);
        let outside = temp_root("fw-custom-scripts-outside");
        let outside_script = write_script(&outside, "escape.py", "print('nope')\n");

        // 1. Parent traversal `..` is rejected.
        let err = store.create(script_req("trav", "../escape.py", InvocationMethod::Python), test_now());
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("path_traversal_rejected")));

        // 2. Absolute path outside allowlisted dirs is rejected.
        let err = store.create(
            script_req("outside", &outside_script.to_string_lossy(), InvocationMethod::Python),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("script_outside_allowed_dirs")));

        // 3. Symlink / NTFS junction redirect inside allowlisted dir is rejected.
        let fixture = RedirectFixture::new("fw-custom-scripts-reparse");
        let redirected_script = write_script(&fixture.target, "linked.py", "print('redir')\n");
        assert!(redirected_script.exists());
        assert_eq!(
            store.set_allowed_dirs(vec![fixture.link.to_string_lossy().into_owned()]),
            Err(CustomScriptsError::PathForbidden("redirected_allowed_dir"))
        );
        // Allow fixture.root, then try to register a script through fixture.link.
        store
            .set_allowed_dirs(vec![fixture.root.to_string_lossy().into_owned()])
            .expect("real dir should be allowlisted");
        let err = store.create(
            script_req("via_link", &fixture.link.join("linked.py").to_string_lossy(), InvocationMethod::Python),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("redirected_script_parent")));

        // 4. Shell batch extensions are forbidden for Direct invocation.
        let bat_path = write_script(&fixture.target, "bad.cmd", "@echo off\n");
        let err = store.create(
            script_req("bad_cmd", &bat_path.to_string_lossy(), InvocationMethod::Direct),
            test_now(),
        );
        assert_eq!(err, Err(CustomScriptsError::PathForbidden("shell_script_extension_forbidden")));

        drop(fixture);
        let _ = fs::remove_dir_all(&outside);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bounded_execution_timeout_and_secret_redaction() {
        let root = temp_root("fw-custom-scripts-exec");
        let store = CustomScriptsStore::new(&root);

        // Script 1: emits large output + synthetic secrets to stdout/stderr.
        let synthetic_key = ["sk", "ant", "1234567890abcdef1234567890"].join("-");
        let noisy_script = format!(
            "import sys\n\
             print('ok: ' + 'A' * 3000)\n\
             print('api_key={synthetic_key}', file=sys.stderr)\n\
             print('url=https://user:supersecret@example.com/path', file=sys.stderr)\n"
        );
        write_script(store.default_scripts_dir(), "noisy_secret.py", &noisy_script);
        let perms = ScriptPermissions {
            max_output_bytes: MIN_SCRIPT_MAX_OUTPUT_BYTES,
            ..ScriptPermissions::default()
        };
        store
            .create(
                CreateCustomScriptRequest {
                    permissions: perms,
                    ..script_req("noisy", "noisy_secret.py", InvocationMethod::Python)
                },
                test_now(),
            )
            .expect("register noisy");

        let res = store
            .run("noisy", RunCustomScriptRequest::default(), test_now()).expect("run noisy");
        assert!(res.success);
        assert!(!res.timed_out);
        assert_eq!(res.exit_code, Some(0));
        assert!(res.stdout_truncated, "stdout exceeding cap must be truncated");
        assert!(res.stdout.len() <= MIN_SCRIPT_MAX_OUTPUT_BYTES + TEST_TRUNCATION_SLACK_BYTES);
        assert!(
            !res.stderr.contains(&synthetic_key),
            "raw API key must be redacted: {}",
            res.stderr
        );
        assert!(
            !res.stderr.contains("supersecret"),
            "URL password must be redacted: {}",
            res.stderr
        );
        assert!(res.stderr.contains(secrets::REDACTED));

        // Script 2: sleeps longer than timeout -> must be killed and marked timed_out.
        write_script(store.default_scripts_dir(), "sleeper.py", "import time\ntime.sleep(10)\n");
        let slow_perms = ScriptPermissions {
            timeout_ms: TEST_TIMEOUT_MS,
            ..ScriptPermissions::default()
        };
        store
            .create(
                CreateCustomScriptRequest {
                    permissions: slow_perms,
                    ..script_req("sleeper", "sleeper.py", InvocationMethod::Python)
                },
                test_now(),
            )
            .expect("register sleeper");

        let slow_res = store
            .run("sleeper", RunCustomScriptRequest::default(), test_now()).expect("run sleeper");
        assert!(slow_res.timed_out);
        assert!(!slow_res.success);
        assert!(slow_res.duration_ms < TEST_MAX_TIMEOUT_ELAPSED_MS);
        assert_eq!((res.survivors, slow_res.survivors), (Survivors::None, Survivors::None));

        // Secret env key/value rejected at registration time.
        let bad_env = store.create(
            CreateCustomScriptRequest {
                env: BTreeMap::from([("OPENAI_API_KEY".into(), "plain".into())]),
                ..script_req("bad_env", "noisy_secret.py", InvocationMethod::Python)
            },
            test_now(),
        );
        assert_eq!(bad_env, Err(CustomScriptsError::InvalidInput("forbidden_secret_env_key")));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn node_read_only_fs_scopes_allow_fs_read_and_discloses_wildcard() {
        let root = temp_root("fw-custom-scripts-node-scope");
        let store = CustomScriptsStore::new(&root);
        let script_dir = store.default_scripts_dir().to_path_buf();
        let work_dir = root.join("work");
        fs::create_dir_all(&script_dir).unwrap();
        fs::create_dir_all(&work_dir).unwrap();

        let perms = ScriptPermissions {
            read_only_fs: true,
            allow_network: false,
            ..ScriptPermissions::default()
        };
        assert!(node_permission_flags_for_version("v22.12.0", &perms, Some(&script_dir), &work_dir).is_empty());

        let expected_script_dir =
            crate::cli_paths::strip_windows_verbatim_prefix(fs::canonicalize(&script_dir).unwrap());
        let expected_work_dir =
            crate::cli_paths::strip_windows_verbatim_prefix(fs::canonicalize(&work_dir).unwrap());
        let canon_script_dir = fs::canonicalize(&script_dir).unwrap();
        let canon_work_dir = fs::canonicalize(&work_dir).unwrap();

        let scoped = node_permission_flags_for_version(
            "v22.13.0",
            &perms,
            Some(&canon_script_dir),
            &canon_work_dir,
        );
        assert!(scoped.contains(&"--permission".to_owned()));
        assert!(!scoped.contains(&"--allow-fs-read=*".to_owned()), "flags={scoped:?}");
        assert!(
            scoped.contains(&format!("--allow-fs-read={}", expected_script_dir.to_string_lossy())),
            "flags={scoped:?}"
        );
        assert!(
            scoped.contains(&format!("--allow-fs-read={}", expected_work_dir.to_string_lossy())),
            "flags={scoped:?}"
        );
        assert!(!scoped.contains(&"--allow-net".to_owned()));

        // Deduplicates when working_dir == script_dir.
        let deduped = node_permission_flags_for_version(
            "v24.0.0",
            &perms,
            Some(&canon_script_dir),
            &canon_script_dir,
        );
        assert_eq!(
            deduped.iter().filter(|f| f.starts_with("--allow-fs-read=")).count(),
            1,
            "flags={deduped:?}"
        );

        let mut net_perms = perms.clone();
        net_perms.allow_network = true;
        let v25_flags = node_permission_flags_for_version(
            "v25.0.0",
            &net_perms,
            Some(&canon_script_dir),
            &canon_work_dir,
        );
        assert!(v25_flags.contains(&"--allow-net".to_owned()), "flags={v25_flags:?}");

        // enforcement() must disclose "filesystem_read" if wildcard read is ever passed,
        // and omit it when --allow-fs-read is tightly scoped.
        let record = CustomScriptRecord {
            id: "node_scope".into(),
            name: "node_scope".into(),
            description: String::new(),
            path: script_dir.join("a.js").to_string_lossy().into_owned(),
            invocation: InvocationMethod::Node,
            default_args: Vec::new(),
            env: BTreeMap::new(),
            permissions: perms,
            created_at_ms: 0,
            updated_at_ms: 0,
            script_blake3: None,
            last_run_at_ms: None,
            last_exit_code: None,
        };
        let (_, wildcard_unenforced) = enforcement(
            &record,
            "test_mode",
            &["--permission".to_owned(), "--allow-fs-read=*".to_owned()],
        );
        assert!(wildcard_unenforced.contains(&"filesystem_read".to_owned()));
        let (scoped_mode, scoped_unenforced) = enforcement(&record, "test_mode", &scoped);
        assert_eq!(scoped_mode, "test_mode+node_permissions");
        assert!(!scoped_unenforced.contains(&"filesystem_read".to_owned()));
        assert!(!scoped_unenforced.contains(&"filesystem".to_owned()));

        // End-to-end check on Node >= 22.13 when installed.
        if probe_node_version().is_some_and(|v| node_permission_support(&v).0) {
            let outside_secret = root.join("outside_secret.txt");
            fs::write(&outside_secret, "TOP_SECRET").unwrap();
            fs::write(script_dir.join("helper.txt"), "SCRIPT_DIR_OK").unwrap();
            fs::write(work_dir.join("work.txt"), "WORK_DIR_OK").unwrap();
            write_script(
                &script_dir,
                "read_allowed.js",
                "const fs = require('fs'); const path = require('path');\n\
                 const h = fs.readFileSync(path.join(__dirname, 'helper.txt'), 'utf8').trim();\n\
                 console.log(h + '|' + fs.readFileSync('work.txt', 'utf8').trim());",
            );
            write_script(
                &script_dir,
                "read_outside.js",
                "const fs = require('fs'); console.log(fs.readFileSync(process.argv[2], 'utf8'));",
            );
            store
                .set_allowed_dirs(vec![
                    script_dir.to_string_lossy().into_owned(),
                    work_dir.to_string_lossy().into_owned(),
                ])
                .unwrap();
            let mut ok_req = script_req("read_ok", "read_allowed.js", InvocationMethod::Node);
            ok_req.permissions.read_only_fs = true;
            ok_req.permissions.working_dir = Some(work_dir.to_string_lossy().into_owned());
            store.create(ok_req, test_now()).unwrap();
            let ok_run = store.run("read_ok", Default::default(), test_now()).unwrap();
            assert!(ok_run.success, "stderr={}", ok_run.stderr);
            assert_eq!(ok_run.stdout.trim(), "SCRIPT_DIR_OK|WORK_DIR_OK");
            assert!(!ok_run.unenforced.contains(&"filesystem_read".to_owned()));

            let mut deny_req = script_req("read_deny", "read_outside.js", InvocationMethod::Node);
            deny_req.permissions.read_only_fs = true;
            deny_req.permissions.working_dir = Some(work_dir.to_string_lossy().into_owned());
            deny_req.default_args = vec![outside_secret.to_string_lossy().into_owned()];
            store.create(deny_req, test_now()).unwrap();
            let deny_run = store.run("read_deny", Default::default(), test_now()).unwrap();
            assert!(!deny_run.success, "outside read unexpectedly succeeded: {}", deny_run.stdout);
            assert!(
                deny_run.stderr.contains("ERR_ACCESS_DENIED")
                    || deny_run.stderr.contains("FileSystemRead"),
                "stderr={}",
                deny_run.stderr
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn node_read_only_fs_discloses_filesystem_read_when_permission_flags_absent() {
        let script_dir = Path::new("/tmp/scripts");
        let work_dir = Path::new("/tmp/work");
        let read_only_perms = ScriptPermissions {
            read_only_fs: true,
            allow_network: false,
            ..ScriptPermissions::default()
        };
        let mut record = CustomScriptRecord {
            id: "node_unscoped".into(),
            name: "node_unscoped".into(),
            description: String::new(),
            path: "/tmp/scripts/a.js".into(),
            invocation: InvocationMethod::Node,
            default_args: Vec::new(),
            env: BTreeMap::new(),
            permissions: read_only_perms.clone(),
            created_at_ms: 0,
            updated_at_ms: 0,
            script_blake3: None,
            last_run_at_ms: None,
            last_exit_code: None,
        };

        // Node < 22.13 or failed probe leaves runtime flags empty.
        for probe_out in ["v22.12.0", "v20.11.0", ""] {
            let flags = node_permission_flags_for_version(
                probe_out,
                &read_only_perms,
                Some(script_dir),
                work_dir,
            );
            assert!(flags.is_empty(), "probe={probe_out}");
            let (mode, unenforced) = enforcement(&record, "sandbox", &flags);
            assert_eq!(mode, "sandbox");
            assert!(
                unenforced.contains(&"filesystem_read".to_owned()),
                "probe={probe_out}, unenforced={unenforced:?}"
            );
        }

        // Non-empty flags without `--permission` also disclose `filesystem_read`.
        let (_, no_perm_unenforced) = enforcement(
            &record,
            "sandbox",
            &["--no-warnings".to_owned()],
        );
        assert!(no_perm_unenforced.contains(&"filesystem_read".to_owned()));

        // Non-read-only Node script does not claim `filesystem_read` is unenforced.
        record.permissions.read_only_fs = false;
        let (_, rw_unenforced) = enforcement(&record, "sandbox", &[]);
        assert!(!rw_unenforced.contains(&"filesystem_read".to_owned()));
    }

    #[test]
    fn direct_executable_safety_rejects_win32_ads_and_trailing_dot_space() {
        for bad_ext in ["t.bat.", "t.bat..", "t.cmd. ", "t.ps1.", "t.sh "] {
            assert_eq!(
                validate_direct_executable_safety(Path::new(bad_ext)),
                Err(CustomScriptsError::PathForbidden(
                    "shell_script_extension_forbidden"
                )),
                "ext={bad_ext}"
            );
        }
        for bad_bin in ["cmd.exe.", "pwsh.exe ", "powershell.", "bash. "] {
            assert_eq!(
                validate_direct_executable_safety(Path::new(bad_bin)),
                Err(CustomScriptsError::PathForbidden("shell_binary_forbidden")),
                "bin={bad_bin}"
            );
        }
        assert_eq!(validate_direct_executable_safety(Path::new("tool.exe")), Ok(()));

        let root = temp_root("fw-custom-scripts-direct-win32");
        let store = CustomScriptsStore::new(&root);
        fs::create_dir_all(store.default_scripts_dir()).unwrap();
        let dot_err = store.create(
            script_req("dot_bat", "t.bat.", InvocationMethod::Direct),
            test_now(),
        );
        assert_eq!(
            dot_err,
            Err(CustomScriptsError::PathForbidden(
                "shell_script_extension_forbidden"
            ))
        );

        #[cfg(windows)]
        {
            for ads_ext in [
                r"C:\scripts\t.bat:st",
                r"C:\scripts\t.bat::$DATA",
                r"C:\scripts\t.cmd:stream",
                r"C:\scripts\t.ps1:ads",
            ] {
                assert_eq!(
                    validate_direct_executable_safety(Path::new(ads_ext)),
                    Err(CustomScriptsError::PathForbidden(
                        "shell_script_extension_forbidden"
                    )),
                    "ads_ext={ads_ext}"
                );
            }
            for ads_bin in [
                r"C:\scripts\cmd.exe:st",
                r"C:\scripts\pwsh.exe::$DATA",
                r"C:\scripts\cmd:st",
            ] {
                assert_eq!(
                    validate_direct_executable_safety(Path::new(ads_bin)),
                    Err(CustomScriptsError::PathForbidden(
                        "shell_binary_forbidden"
                    )),
                    "ads_bin={ads_bin}"
                );
            }
            for bad_comp in [
                r"C:\scripts\tool.exe:st",
                r"C:\scripts\tool.exe.",
                r"C:\scripts\tool.exe ",
                r"C:\scripts\dir.\tool.exe",
                r"C:\scripts\dir \tool.exe",
            ] {
                assert_eq!(
                    validate_direct_executable_safety(Path::new(bad_comp)),
                    Err(CustomScriptsError::PathForbidden(
                        "invalid_win32_path_component"
                    )),
                    "bad_comp={bad_comp}"
                );
            }
            assert_eq!(
                validate_direct_executable_safety(Path::new(
                    r"C:\Program Files\Tools\tool.exe"
                )),
                Ok(())
            );
            let ads_create = store.create(
                script_req("ads_bat", "t.bat:st", InvocationMethod::Direct),
                test_now(),
            );
            assert_eq!(
                ads_create,
                Err(CustomScriptsError::PathForbidden(
                    "shell_script_extension_forbidden"
                ))
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

include!("routes_tests.rs");
