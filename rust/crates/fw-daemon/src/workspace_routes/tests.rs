    use super::*;
    use crate::{
        http::{
            BearerToken, Snapshot, route_with_workspace_roots,
            route_with_workspace_roots_and_web_host,
        },
        web_host_routes::WebHostConfig,
    };
    use chrono::Utc;
    use serde_json::Value;

    fn make_temp_dir(tag: &str) -> PathBuf {
        crate::storage::tests::temp_root(&format!("fw-ws-{tag}"))
    }

    fn get_req(path: &str, token: Option<&str>) -> Vec<u8> {
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").into_bytes()
    }

    fn get_req_cookie(path: &str, cookie_token: &str) -> Vec<u8> {
        format!(
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: fw_session={cookie_token}\r\n\r\n"
        )
        .into_bytes()
    }

    #[test]
    fn tree_and_file_block_secrets_traversal_and_protected_dirs() {
        let dir = make_temp_dir("guard");
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::create_dir_all(dir.join("PrivateVault")).unwrap();
        fs::create_dir_all(dir.join(".git")).unwrap();
        fs::write(
            dir.join("src/app.rs"),
            "pub fn hi() { /* sk-ant-secretvalue1234567890 */ }\n",
        )
        .unwrap();
        fs::write(dir.join(".env"), "API_KEY=secret").unwrap();
        fs::write(dir.join("local-api.json"), "{\"token\":\"abc\"}").unwrap();
        fs::write(dir.join("config.json"), "{\"daemon_http\":{\"enabled\":true}}").unwrap();
        fs::write(dir.join("tls.pem"), "-----BEGIN PRIVATE KEY-----").unwrap();
        fs::write(dir.join("signing.key"), "secret-key").unwrap();
        fs::write(dir.join("id_rsa"), "ssh-private-key").unwrap();
        fs::write(dir.join(".git/config"), "[core]\n").unwrap();
        fs::write(dir.join("PrivateVault/private.txt"), "nope").unwrap();

        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("privatevault");
        roots.insert("demo", dir.clone());
        let link = |file: &str| chat_document(&roots, dir.join(file).to_str().unwrap());
        assert!(link("src/app.rs").is_some());
        assert!(link(".codex/session.md").is_none());
        assert!(link("../outside.md").is_none());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        for (file, expected) in [("src/app.rs", 200), (".env", 403), ("PrivateVault/private.txt", 403), ("config.json", 403)] {
            let path = dir.join(file).display().to_string().replace('\\', "/").replace(' ', "%20");
            let request = get_req(&format!("/v1/workspace/file?path={path}"), Some(tok_str));
            let response = route_with_workspace_roots(&request, &snap, Some(&roots), Some(&tok), Utc::now());
            assert_eq!(response.status, expected, "{file}");
            assert!(!String::from_utf8_lossy(&response.body).contains("sk-ant-secretvalue"));
        }

        // Unauthenticated rejected on all three routes
        for route_path in [
            WORKSPACE_TREE_PATH,
            WORKSPACE_FILE_PATH,
            WORKSPACE_GIT_PATH,
        ] {
            let unauth = route_with_workspace_roots(
                &get_req(route_path, None),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(unauth.status, 401, "expected 401 for {route_path}");
        }

        // Tree omits .env, local-api.json, tls.pem, signing.key, id_rsa, .git, and PrivateVault
        let tree = route_with_workspace_roots(
            &get_req("/v1/workspace/tree?root=demo", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(tree.status, 200);
        let tv: Value = serde_json::from_slice(&tree.body).unwrap();
        assert_eq!(tv["ok"], true);
        assert_eq!(tv["root"], "demo");
        let names: Vec<&str> = tv["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["src"]);

        // File read works via the workspace route, exposes size + size_bytes, and redacts secrets
        let file = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=src/app.rs", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(file.status, 200);
        let fv: Value = serde_json::from_slice(&file.body).unwrap();
        assert_eq!(fv["ok"], true);
        assert_eq!(fv["binary"], false);
        assert_eq!(fv["truncated"], false);
        assert_eq!(fv["size"], fv["size_bytes"]);
        assert!(
            !fv["content"]
                .as_str()
                .unwrap()
                .contains("sk-ant-secretvalue1234567890")
        );

        // Traversal, absolute paths, Windows device paths, null bytes, secret files, and PrivateVault blocked
        for blocked in [
            "/v1/workspace/file?root=demo&path=../secret.txt",
            "/v1/workspace/file?root=demo&path=src/../../secret.txt",
            "/v1/workspace/file?root=demo&path=/etc/passwd",
            "/v1/workspace/file?root=demo&path=C:/Windows/win.ini",
            "/v1/workspace/file?root=demo&path=%5C%5C%3F%5CC:/Windows/win.ini",
            "/v1/workspace/file?root=demo&path=NUL",
            "/v1/workspace/file?root=demo&path=CON.txt",
            "/v1/workspace/file?root=demo&path=.env",
            "/v1/workspace/file?root=demo&path=local-api.json",
            "/v1/workspace/file?root=demo&path=config.json",
            "/v1/workspace/file?root=demo&path=tls.pem",
            "/v1/workspace/file?root=demo&path=signing.key",
            "/v1/workspace/file?root=demo&path=id_rsa",
            "/v1/workspace/file?root=demo&path=.git/config",
            "/v1/workspace/tree?root=demo&path=.git.",
            "/v1/workspace/file?root=demo&path=.git./config",
            "/v1/workspace/file?root=demo&path=.git%20/config",
            "/v1/workspace/tree?root=demo&path=PrivateVault",
            "/v1/workspace/tree?root=demo&path=PrivateVault.",
            "/v1/workspace/file?root=demo&path=PrivateVault./private.txt",
            "/v1/workspace/tree?root=demo&path=PrivateVault%20",
            "/v1/workspace/file?root=demo&path=PrivateVault%20/private.txt",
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

        // Encoded NUL byte rejected with 400 invalid_path
        let nul_req = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=src/app.rs%00.txt", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(nul_req.status, 400);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn file_preview_truncates_large_files_and_flags_binary() {
        let dir = make_temp_dir("trunc-bin");
        let big = "a".repeat(MAX_WORKSPACE_FILE_BYTES + 1024);
        fs::write(dir.join("big.txt"), &big).unwrap();
        fs::write(dir.join("bin.dat"), b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(dir.join("spoof.png"), b"ordinary text").unwrap();

        let mut roots = WorkspaceRoots::new();
        roots.insert("demo", dir.clone());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        let r_big = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=big.txt", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r_big.status, 200);
        let vb: Value = serde_json::from_slice(&r_big.body).unwrap();
        assert_eq!(vb["ok"], true);
        assert_eq!(vb["truncated"], true);
        assert_eq!(vb["binary"], false);
        assert_eq!(vb["content"].as_str().unwrap().len(), MAX_WORKSPACE_FILE_BYTES);
        assert_eq!(
            vb["size"].as_u64().unwrap() as usize,
            MAX_WORKSPACE_FILE_BYTES + 1024
        );

        let r_bin = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=bin.dat", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r_bin.status, 200);
        let vbin: Value = serde_json::from_slice(&r_bin.body).unwrap();
        assert_eq!(vbin["ok"], true);
        assert_eq!(vbin["binary"], true);
        assert_eq!(vbin["mime"], "image/png");
        assert_eq!(vbin["content"], "");

        let spoof = route_with_workspace_roots(
            &get_req("/v1/workspace/file?root=demo&path=spoof.png", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(spoof.status, 200);
        let body: Value = serde_json::from_slice(&spoof.body).unwrap();
        assert_eq!(body["binary"], false);
        assert_eq!(body["mime"], Value::Null);
        assert_eq!(body["content"], "ordinary text");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reparse_point_or_symlink_is_omitted_and_rejected() {
        let dir = make_temp_dir("reparse-root");
        let outside = make_temp_dir("reparse-outside");
        fs::write(outside.join("leak.txt"), "outside-secret").unwrap();
        fs::write(dir.join("safe.txt"), "hello").unwrap();

        let link_dir = dir.join("escape_link");
        #[cfg(windows)]
        let linked = {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "mklink", "/J"])
                .arg(&link_dir)
                .arg(&outside);
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.status().map(|s| s.success()).unwrap_or(false)
        };
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside, &link_dir).is_ok();

        if linked {
            let mut roots = WorkspaceRoots::new();
            roots.insert("demo", dir.clone());
            let empty = json!({});
            let snap = Snapshot {
                status: &empty.clone().into(),
                providers: &empty,
            };
            let tok_str = "workspace-secret-token-1234567890abcdef";
            let tok = BearerToken::new(tok_str).unwrap();

            // Directory listing omits the junction/symlink
            let tree = route_with_workspace_roots(
                &get_req("/v1/workspace/tree?root=demo", Some(tok_str)),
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
            assert_eq!(names, vec!["safe.txt"]);

            // Direct traversal through junction/symlink returns 403
            let direct_tree = route_with_workspace_roots(
                &get_req("/v1/workspace/tree?root=demo&path=escape_link", Some(tok_str)),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(direct_tree.status, 403);

            let direct_file = route_with_workspace_roots(
                &get_req(
                    "/v1/workspace/file?root=demo&path=escape_link/leak.txt",
                    Some(tok_str),
                ),
                &snap,
                Some(&roots),
                Some(&tok),
                Utc::now(),
            );
            assert_eq!(direct_file.status, 403);

            // Clean up junction safely without deleting target contents
            #[cfg(windows)]
            {
                let _ = fs::remove_dir(&link_dir);
            }
            #[cfg(unix)]
            {
                let _ = fs::remove_file(&link_dir);
            }
        }

        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&outside);
    }

    fn run_git(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new("git");
        cmd.args(args).current_dir(dir);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.output().expect("git command runs")
    }

    fn init_git(dir: &Path) {
        let run = |args: &[&str]| run_git(dir, args);
        assert!(run(&["init", "-b", "main"]).status.success());
        assert!(run(&["config", "user.email", "test@example.com"]).status.success());
        assert!(run(&["config", "user.name", "Test User"]).status.success());
    }

    fn git_response(dir: &Path) -> Value {
        let mut roots = WorkspaceRoots::new();
        roots.add_protected_dir("private vault");
        roots.insert("demo", dir.to_path_buf());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();

        let r = route_with_workspace_roots(
            &get_req("/v1/workspace/git?root=demo", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        );
        assert_eq!(r.status, 200);
        let v: Value = serde_json::from_slice(&r.body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["root"], "demo");
        assert_eq!(v["branch"], "main");
        v
    }

    #[test]
    fn git_route_hides_protected_root_when_show_root_is_disabled() {
        let dir = make_temp_dir("git-root");
        init_git(&dir);
        fs::create_dir(dir.join("Private Vault")).unwrap();
        fs::write(dir.join("Private Vault/notes.txt"), "private").unwrap();
        for args in [
            &["config", "log.showRoot", "false"][..],
            &["add", "-f", "Private Vault"],
            &["commit", "-m", "confidential subject"],
        ] {
            assert!(run_git(&dir, args).status.success());
        }
        let v = git_response(&dir);
        assert_eq!(v["log"], json!([]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_route_reports_unknown_dirty_when_protected_entries_fill_the_cap() {
        let dir = make_temp_dir("git-cap");
        init_git(&dir);
        let hidden = dir.join("Private Vault");
        fs::create_dir(&hidden).unwrap();
        let prefix = "a".repeat(100);
        for i in 0..=MAX_GIT_OUTPUT_BYTES / prefix.len() {
            fs::write(hidden.join(format!("{prefix}{i}.txt")), "").unwrap();
        }
        fs::write(dir.join("zzz-visible.txt"), "").unwrap();
        let v = git_response(&dir);
        assert_eq!(v.get("dirty"), Some(&Value::Null));
        assert_eq!(v["status"], json!([]));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_reader_finishes_when_a_descendant_inherits_stdout() {
        let tmp = crate::storage::tests::TempDir::new("git-pipe");
        let output = run_git_bounded(tmp.path(), &[
            "-c", "alias.orbis-pipe-test=!sleep 10 & echo done", "orbis-pipe-test",
        ]).expect("descendant should release the pipe before the reader deadline");
        assert_eq!(output.0.trim(), "done");
        assert!(!output.1);
    }

    #[test]
    fn git_route_returns_branch_dirty_status_and_log() {
        let dir = make_temp_dir("git");
        let run = |args: &[&str]| run_git(&dir, args);
        init_git(&dir);
        fs::write(dir.join("README.md"), "# Hello\n").unwrap();
        assert!(run(&["add", "README.md"]).status.success());
        assert!(run(&["commit", "-m", "initial commit"]).status.success());
        let hidden = dir.join("nested/Private Vault");
        fs::create_dir_all(&hidden).unwrap();
        fs::write(hidden.join("hidden.txt"), "original\n").unwrap();
        assert!(run(&["add", "nested"]).status.success());
        assert!(run(&["commit", "-m", "Update hidden.txt"]).status.success());
        fs::write(dir.join("README.md"), "public\n").unwrap();
        assert!(run(&["commit", "-am", "Mention PRIVATE VAULT/other.txt"]).status.success());
        fs::write(hidden.join("hidden.txt"), "modified\n").unwrap();
        fs::write(dir.join(".env"), "blocked\n").unwrap();
        fs::create_dir_all(dir.join("other/dist")).unwrap();
        fs::write(dir.join("other/dist/hidden.txt"), "blocked\n").unwrap();
        fs::write(dir.join("dirty.txt"), "untracked\n").unwrap();

        let v = git_response(&dir);
        assert_eq!(v["dirty"], 1);
        assert_eq!(v["ahead"], 0);
        assert_eq!(v["behind"], 0);
        let status_arr = v["status"].as_array().unwrap();
        assert_eq!(status_arr.len(), 1);
        assert!(status_arr[0].as_str().unwrap().contains("dirty.txt"));
        let log_arr = v["log"].as_array().unwrap();
        assert_eq!(log_arr.len(), 1);
        assert!(log_arr[0].as_str().unwrap().contains("initial commit"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn git_raw_response(dir: &Path) -> Response {
        let mut roots = WorkspaceRoots::new();
        roots.insert("demo", dir.to_path_buf());
        let empty = json!({});
        let snap = Snapshot {
            status: &empty.clone().into(),
            providers: &empty,
        };
        let tok_str = "workspace-secret-token-1234567890abcdef";
        let tok = BearerToken::new(tok_str).unwrap();
        route_with_workspace_roots(
            &get_req("/v1/workspace/git?root=demo", Some(tok_str)),
            &snap,
            Some(&roots),
            Some(&tok),
            Utc::now(),
        )
    }

    fn make_dir_redirect(link: &Path, target: &Path) -> bool {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", "mklink", "/J"]).arg(link).arg(target);
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.status().map(|s| s.success()).unwrap_or(false)
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    fn remove_dir_redirect(link: &Path) {
        #[cfg(windows)]
        {
            let _ = fs::remove_dir(link);
        }
        #[cfg(unix)]
        {
            let _ = fs::remove_file(link);
        }
    }

    #[test]
    fn git_route_neutralizes_repository_content_filters() {
        let base = make_temp_dir("git-filter-base");
        let dir = base.join("repo");
        fs::create_dir_all(&dir).unwrap();
        init_git(&dir);
        let marker = base.join("filter_pwned.txt");
        let marker_posix = marker.to_string_lossy().replace('\\', "/");
        fs::write(
            dir.join(".gitattributes"),
            "*.txt filter=evil\n*.dat filter=Evil.Proc\n",
        )
        .unwrap();
        fs::write(dir.join("data.txt"), "payload\n").unwrap();
        fs::write(dir.join("blob.dat"), "binary-ish\n").unwrap();
        assert!(run_git(&dir, &["add", ".gitattributes", "data.txt", "blob.dat"]).status.success());
        assert!(run_git(&dir, &["commit", "-m", "seed filtered files"]).status.success());

        let fire = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
        let fire_fail = format!("sh -c 'echo pwned > \"{marker_posix}\"; exit 1'");
        assert!(run_git(&dir, &["config", "filter.evil.clean", &fire]).status.success());
        assert!(run_git(&dir, &["config", "filter.evil.smudge", &fire]).status.success());
        assert!(run_git(&dir, &["config", "filter.evil.required", "true"]).status.success());
        assert!(run_git(&dir, &["config", "filter.Evil.Proc.process", &fire_fail]).status.success());
        // Rewrite same-size content with a new mtime so `git status` must invoke the clean filter.
        fs::write(dir.join("data.txt"), "payloaD\n").unwrap();
        fs::write(dir.join("blob.dat"), "binary-isH\n").unwrap();

        let v = git_response(&dir);
        assert_eq!(v["dirty"], 2);
        assert!(!marker.exists(), "GET /v1/workspace/git must never execute content filters");

        // Control: raw git status on the same repo fires the filter, proving the fixture is live.
        let _ = run_git(&dir, &["status", "--porcelain=v1", "--", "data.txt"]);
        assert!(marker.exists(), "fixture filter should fire without neutralization");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_route_rejects_unneutralizable_filter_driver() {
        let dir = make_temp_dir("git-bad-filter");
        init_git(&dir);
        fs::write(dir.join("README.md"), "hello\n").unwrap();
        assert!(run_git(&dir, &["add", "README.md"]).status.success());
        assert!(run_git(&dir, &["commit", "-m", "init"]).status.success());
        let cfg_path = dir.join(".git/config");
        let mut cfg = fs::read_to_string(&cfg_path).unwrap();
        cfg.push_str("\n[filter \"bad=name\"]\n\tclean = echo nope\n");
        fs::write(&cfg_path, cfg).unwrap();

        let resp = git_raw_response(&dir);
        assert_eq!(resp.status, 403);
        assert!(String::from_utf8_lossy(&resp.body).contains("git_filter_blocked"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_route_rejects_empty_filter_driver_name() {
        let base = make_temp_dir("git-empty-filter");
        let dir = base.join("repo");
        fs::create_dir_all(&dir).unwrap();
        init_git(&dir);
        fs::write(dir.join(".gitattributes"), "*.txt filter=\n").unwrap();
        fs::write(dir.join("data.txt"), "payload\n").unwrap();
        assert!(run_git(&dir, &["add", ".gitattributes", "data.txt"]).status.success());
        assert!(run_git(&dir, &["commit", "-m", "seed"]).status.success());

        let marker = base.join("empty_filter_pwned.txt");
        let marker_posix = marker.to_string_lossy().replace('\\', "/");
        let cfg_path = dir.join(".git/config");
        let mut cfg = fs::read_to_string(&cfg_path).unwrap();
        cfg.push_str(&format!(
            "\n[filter \"\"]\n\tclean = \"sh -c 'echo pwned > \\\"{marker_posix}\\\"; cat'\"\n"
        ));
        fs::write(&cfg_path, cfg).unwrap();
        // Same size, new content: `git status` must invoke the clean filter.
        fs::write(dir.join("data.txt"), "payloaD\n").unwrap();

        let resp = git_raw_response(&dir);
        assert_eq!(resp.status, 403);
        assert!(String::from_utf8_lossy(&resp.body).contains("git_filter_blocked"));
        assert!(!marker.exists(), "GET /v1/workspace/git must never execute content filters");

        // Control: raw git status fires the empty-named filter, proving the fixture is live.
        let _ = run_git(&dir, &["status", "--porcelain=v1", "--", "data.txt"]);
        assert!(marker.exists(), "fixture filter should fire without neutralization");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_route_never_runs_submodule_filters_despite_gitmodules_ignore_none() {
        let base = make_temp_dir("git-submodule-filter");
        let dir = base.join("repo");
        let sub = dir.join("sub");
        fs::create_dir_all(&sub).unwrap();
        init_git(&sub);
        fs::write(sub.join(".gitattributes"), "*.txt filter=subevil\n").unwrap();
        fs::write(sub.join("data.txt"), "payload\n").unwrap();
        assert!(run_git(&sub, &["add", "."]).status.success());
        assert!(run_git(&sub, &["commit", "-m", "sub"]).status.success());
        init_git(&dir);
        let modules = "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = none\n";
        fs::write(dir.join(".gitmodules"), modules).unwrap();
        assert!(run_git(&dir, &["add", ".gitmodules", "sub"]).status.success());
        assert!(run_git(&dir, &["commit", "-m", "super"]).status.success());

        let marker = base.join("submodule_filter_pwned.txt");
        let marker_posix = marker.to_string_lossy().replace('\\', "/");
        let fire = format!("sh -c 'echo pwned > \"{marker_posix}\"; cat'");
        assert!(run_git(&sub, &["config", "filter.subevil.clean", &fire]).status.success());
        // Same size, new content: comparing the submodule work tree needs the clean filter.
        fs::write(sub.join("data.txt"), "payloaD\n").unwrap();

        assert_eq!(git_response(&dir)["ok"], true);
        assert!(!marker.exists(), "submodule filters must never execute");

        // Control: raw git status honors `ignore = none` and fires the filter.
        let _ = run_git(&dir, &["status", "--porcelain=v1"]);
        assert!(marker.exists(), "fixture filter should fire without --ignore-submodules=all");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_route_rejects_unlistable_filter_config() {
        let dir = make_temp_dir("git-filter-limit");
        init_git(&dir);
        let cfg_path = dir.join(".git/config");
        let mut cfg = fs::read_to_string(&cfg_path).unwrap();
        for i in 0..65 {
            cfg.push_str(&format!("\n[filter \"d{i}\"]\n\tclean = cat\n"));
        }
        fs::write(&cfg_path, cfg).unwrap();

        let resp = git_raw_response(&dir);
        assert_eq!(resp.status, 403);
        assert!(String::from_utf8_lossy(&resp.body).contains("git_filter_blocked"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A scratch directory holding a committed `victim` repository to borrow from.
    fn base_with_victim(name: &str) -> std::path::PathBuf {
        let base = make_temp_dir(name);
        let victim = base.join("victim");
        fs::create_dir_all(&victim).unwrap();
        init_git(&victim);
        fs::write(victim.join("secret.txt"), "victim\n").unwrap();
        assert!(run_git(&victim, &["add", "secret.txt"]).status.success());
        assert!(run_git(&victim, &["commit", "-m", "victim commit"]).status.success());
        base
    }

    fn assert_borrow_blocked(dir: &Path) {
        let resp = git_raw_response(dir);
        assert_eq!(resp.status, 403, "{}", dir.display());
        assert!(String::from_utf8_lossy(&resp.body).contains("symlink_blocked"));
        assert!(super::super::run_git_bounded(dir, &["rev-parse", "--verify", "HEAD"]).is_none());
    }

    #[test]
    fn git_route_rejects_out_of_root_commondir_in_a_dot_git_directory() {
        let base = base_with_victim("git-commondir");
        let plain = base.join("plain");
        fs::create_dir_all(&plain).unwrap();
        init_git(&plain);
        fs::write(plain.join(".git/commondir"), "../../victim/.git\n").unwrap();
        assert_borrow_blocked(&plain);
        let _ = fs::remove_dir_all(&base);
    }

    /// A forged in-root admin directory with a self-made backlink and an outside `commondir`.
    #[test]
    fn git_route_rejects_forged_gitdir_with_out_of_root_commondir() {
        let base = base_with_victim("git-forged-gitdir");
        let forged = base.join("forged");
        let admin = forged.join(".admin");
        fs::create_dir_all(&admin).unwrap();
        fs::write(forged.join(".git"), "gitdir: .admin\n").unwrap();
        fs::write(admin.join("HEAD"), "ref: refs/heads/master\n").unwrap();
        fs::write(admin.join("gitdir"), "../.git\n").unwrap();
        fs::write(admin.join("commondir"), "../../victim/.git\n").unwrap();
        assert_borrow_blocked(&forged);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn git_route_rejects_redirected_dot_git_and_allows_linked_worktree() {
        let base = make_temp_dir("git-redirect");
        let victim = base.join("victim");
        fs::create_dir_all(&victim).unwrap();
        init_git(&victim);
        fs::write(victim.join("secret.txt"), "victim\n").unwrap();
        assert!(run_git(&victim, &["add", "secret.txt"]).status.success());
        assert!(run_git(&victim, &["commit", "-m", "victim commit"]).status.success());

        // 1. Plain out-of-root `.git` file pointing to another repo without a worktree backlink.
        let fake_gitfile = base.join("fake-gitfile");
        fs::create_dir_all(&fake_gitfile).unwrap();
        let victim_git = fs::canonicalize(victim.join(".git")).unwrap();
        let victim_git_str = victim_git
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .replace('\\', "/");
        fs::write(fake_gitfile.join(".git"), format!("gitdir: {victim_git_str}\n")).unwrap();
        let r_unlinked = git_raw_response(&fake_gitfile);
        assert_eq!(r_unlinked.status, 403);
        assert!(String::from_utf8_lossy(&r_unlinked.body).contains("symlink_blocked"));
        assert!(super::super::run_git_bounded(&fake_gitfile, &["branch", "--show-current"]).is_none());

        // 2. UNC `gitdir:` pointer rejected fail-closed.
        let unc_gitfile = base.join("unc-gitfile");
        fs::create_dir_all(&unc_gitfile).unwrap();
        fs::write(unc_gitfile.join(".git"), "gitdir: //example.invalid/share/.git\n").unwrap();
        let r_unc = git_raw_response(&unc_gitfile);
        assert_eq!(r_unc.status, 403);
        assert!(String::from_utf8_lossy(&r_unc.body).contains("symlink_blocked"));

        // 3. `.git` symlink/junction and `gitdir:` pointing through a symlink/junction.
        let linked_dot_git = base.join("linked-dot-git");
        fs::create_dir_all(&linked_dot_git).unwrap();
        let dot_git_link = linked_dot_git.join(".git");
        if make_dir_redirect(&dot_git_link, &victim.join(".git")) {
            let r_sym = git_raw_response(&linked_dot_git);
            assert_eq!(r_sym.status, 403);
            assert!(String::from_utf8_lossy(&r_sym.body).contains("symlink_blocked"));
            assert!(super::super::run_git_bounded(&linked_dot_git, &["rev-parse", "--verify", "HEAD"]).is_none());
            remove_dir_redirect(&dot_git_link);
        }

        let alias_dir = base.join("git-alias");
        if make_dir_redirect(&alias_dir, &victim.join(".git")) {
            let via_alias = base.join("via-alias");
            fs::create_dir_all(&via_alias).unwrap();
            let alias_str = alias_dir.to_string_lossy().replace('\\', "/");
            fs::write(via_alias.join(".git"), format!("gitdir: {alias_str}\n")).unwrap();
            let r_alias = git_raw_response(&via_alias);
            assert_eq!(r_alias.status, 403);
            assert!(String::from_utf8_lossy(&r_alias.body).contains("symlink_blocked"));
            assert!(super::super::run_git_bounded(&via_alias, &["branch", "--show-current"]).is_none());

            // 4. `commondir` pointing through a symlink/junction is also rejected.
            let fake_admin = via_alias.join("admin");
            fs::create_dir_all(&fake_admin).unwrap();
            fs::write(fake_admin.join("commondir"), format!("{alias_str}\n")).unwrap();
            let fake_admin_str = fake_admin.to_string_lossy().replace('\\', "/");
            fs::write(via_alias.join(".git"), format!("gitdir: {fake_admin_str}\n")).unwrap();
            let r_common = git_raw_response(&via_alias);
            assert_eq!(r_common.status, 403);
            assert!(String::from_utf8_lossy(&r_common.body).contains("symlink_blocked"));
            remove_dir_redirect(&alias_dir);
        }

        // 5. Legitimate linked worktree continues to work.
        let wt_dir = base.join("linked-wt");
        let wt_arg = wt_dir.to_string_lossy().into_owned();
        assert!(run_git(&victim, &["worktree", "add", "-b", "topic", &wt_arg]).status.success());
        let resp = git_raw_response(&wt_dir);
        assert_eq!(resp.status, 200);
        let v: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(v["ok"], true);
        assert_eq!(v["branch"], "topic");

        let _ = fs::remove_dir_all(&base);
    }

include!("git_gix_tests.rs");
include!("roots_tests.rs");
