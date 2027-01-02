    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread::{self, JoinHandle};

    const TEST_TOKEN: &str = "fwtok_0123456789abcdefghijklmnopqrstuvwxyz";
    const TEST_TIMEOUT_MS: u64 = 5_000;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "fw-mcp-delegate-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One request captured by the mock daemon.
    #[derive(Debug)]
    struct Captured {
        request_line: String,
        authorization: Option<String>,
        body: String,
    }

    /// Serve exactly one HTTP request on `listener`, answer with `status`/`body`, return the request.
    fn serve_once(listener: TcpListener, status_line: &'static str, body: String) -> JoinHandle<Captured> {
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_millis(TEST_TIMEOUT_MS)))
                .unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut authorization = None;
            let mut content_length = 0usize;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let line = line.trim_end();
                if line.is_empty() {
                    break;
                }
                let (key, value) = line.split_once(':').unwrap();
                if key.eq_ignore_ascii_case("authorization") {
                    authorization = Some(value.trim().to_owned());
                }
                if key.eq_ignore_ascii_case("content-length") {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut buf = vec![0u8; content_length];
            reader.read_exact(&mut buf).unwrap();
            let mut out = stream;
            write!(
                out,
                "{status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            out.flush().unwrap();
            Captured {
                request_line: request_line.trim_end().to_owned(),
                authorization,
                body: String::from_utf8(buf).unwrap(),
            }
        })
    }

    /// Mock daemon: a temp `daemon_dir` with `http_port`/`http_token` and a one-shot server.
    fn mock_daemon(label: &str, status_line: &'static str, body: Value) -> (TempDir, JoinHandle<Captured>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = TempDir::new(label);
        std::fs::write(dir.0.join(HTTP_PORT_FILE), format!("{port}\n")).unwrap();
        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), format!("{TEST_TOKEN}\n")).unwrap();
        (dir, serve_once(listener, status_line, body.to_string()))
    }

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    fn call(name: &str, raw: Value, dir: &Path) -> ToolOutput {
        handle_call_in(name, &args(raw), dir).unwrap()
    }

    fn assert_no_token(output: &ToolOutput) {
        assert!(!output.payload.to_string().contains(TEST_TOKEN));
    }

    #[test]
    fn dispatch_eval_blind_review_submission_preserves_scope() {
        let input = json!({"prompt":"compare", "task_kind":"blind_review","risk_level":"low",
            "author_provider":"codex","reviewer_family":"gemini","scope_size":"small","touched_paths":["lib.rs"],"text_only":true,
            "touches_ml":true,"prompt_context":"model routing",
            "execution_role":"worker","seat_id":"reviewer-1"});
        let request = parse_request(DELEGATE_TASK, &args(input.clone())).unwrap();
        let body: Value = serde_json::from_str(&request.http_parts().2).unwrap();
        for (key, value) in input.as_object().unwrap() {
            assert_eq!(&body[key], value);
        }
        assert!(parse_request(DELEGATE_TASK, &args(json!({"prompt":"x","risk_level":"bad"}))).is_err());
    }

    #[test]
    fn delegate_task_forwards_loopback_aliases_without_a_model() {
        for provider in ["local", "qwen4", "colab", "qwen4_colab"] {
            let (dir, server) = mock_daemon(provider, "HTTP/1.1 201 Created", json!({
                "delegate": {"id": "del_local", "state": "working"}
            }));
            let out = call(DELEGATE_TASK, json!({"prompt": "Review", "provider": provider}), &dir.0);
            let sent: Value = serde_json::from_str(&server.join().unwrap().body).unwrap();
            assert!(!out.is_error);
            assert_eq!(sent["provider"], provider);
            assert!(sent.get("model").is_none());
        }
    }

    #[test]
    fn delegate_task_posts_defaults_and_redacts() {
        let response = json!({
            "delegate": {"id": "del_1", "state": "working", "provider": "codex"},
            "auth_token": "should-not-leak",
            "note": format!("launched with Authorization: Bearer {TEST_TOKEN}"),
            "echo": TEST_TOKEN
        });
        let (dir, server) = mock_daemon("create", "HTTP/1.1 201 Created", response);
        let out = call(DELEGATE_TASK, json!({"prompt": "Build tests"}), &dir.0);
        let captured = server.join().unwrap();

        assert_eq!(captured.request_line, "POST /v1/delegates HTTP/1.1");
        assert_eq!(captured.authorization.as_deref(), Some(format!("Bearer {TEST_TOKEN}").as_str()));
        let sent: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(
            sent,
            json!({"parent_thread_id": "main-console", "provider": "auto", "prompt": "Build tests"})
        );

        assert!(!out.is_error);
        assert_eq!(out.payload["available"], true);
        assert_eq!(out.payload["tool"], DELEGATE_TASK);
        assert_eq!(out.payload["http_status"], 201);
        assert_eq!(out.payload["result"]["delegate"]["id"], "del_1");
        assert_eq!(out.payload["result"]["auth_token"], REDACTED);
        assert_no_token(&out);
    }

    #[test]
    fn delegate_task_permission_modes_match_daemon_and_reject_invalid_input() {
        let modes = fw_contract::work::PermissionMode::ALL;
        let schema = delegate_task_descriptor();
        assert_eq!(schema["inputSchema"]["properties"]["permission_mode"]["enum"], json!(modes));
        for mode in modes {
            let input = args(json!({"prompt": "edit", "permission_mode": mode}));
            let request = parse_request(DELEGATE_TASK, &input).unwrap();
            let sent: Value = serde_json::from_str(&request.http_parts().2).unwrap();
            assert_eq!(sent["permission_mode"], json!(mode));
        }
        for invalid in [json!("unknown"), json!("AUTO"), json!(" auto"), json!(null), json!(true)] {
            let input = args(json!({"prompt": "edit", "permission_mode": invalid}));
            assert!(parse_request(DELEGATE_TASK, &input).is_err());
        }
    }

    #[test]
    fn delegate_task_forwards_all_fields() {
        let (dir, server) = mock_daemon(
            "create-full",
            "HTTP/1.1 201 Created",
            json!({"delegate": {"id": "del_2", "state": "working"}}),
        );
        let out = call(
            DELEGATE_TASK,
            json!({
                "parent_thread_id": "thr_main",
                "prompt": "Fix it",
                "provider": "codex",
                "model": "gpt-5.3-codex",
                "permission_mode": "auto_accept_edits",
                "worktree": "C:/wt/t1",
                "batch_group_id": "parallel-fixes",
                "batch_size": MIN_DELEGATE_BATCH_SIZE,
                "client_request_id": "req_01.alpha-2"
            }),
            &dir.0,
        );
        let captured = server.join().unwrap();
        let sent: Value = serde_json::from_str(&captured.body).unwrap();
        assert_eq!(
            sent,
            json!({
                "parent_thread_id": "thr_main",
                "provider": "codex",
                "model": "gpt-5.3-codex",
                "prompt": "Fix it",
                "permission_mode": "auto_accept_edits",
                "worktree": "C:/wt/t1",
                "batch_group_id": "parallel-fixes",
                "batch_size": MIN_DELEGATE_BATCH_SIZE,
                "client_request_id": "req_01.alpha-2"
            })
        );
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["id"], "del_2");
    }

    #[test]
    fn a_named_target_node_is_sent_as_one_keyed_read_only_handoff() {
        let input = json!({"prompt": "Read it", "target_node": "pc-b.example.org", "remote_project_id": "shared",
            "provider": "codex", "model": "gpt-6.2-sol", "task_kind": "research"});
        let sent = |input: &Value| -> Value {
            let request = parse_request(DELEGATE_TASK, &args(input.clone())).unwrap();
            serde_json::from_str(&request.http_parts().2).unwrap()
        };
        let body = sent(&input);
        for (key, value) in input.as_object().unwrap() {
            assert_eq!(&body[key], value, "{key}");
        }
        assert_eq!(body["permission_mode"], "read_only");
        let key = body["client_request_id"].as_str().unwrap();
        assert!(is_safe_id(key) && sent(&input)["client_request_id"] != key);
        let mut keyed = input.clone();
        keyed["client_request_id"] = json!("mine");
        assert_eq!(sent(&keyed)["client_request_id"], "mine");
        // A batch shares its arguments, so it can't carry a handoff either.
        let mut batch = input;
        batch["items"] = json!([{"prompt": "a"}, {"prompt": "b"}]);
        assert!(super::super::delegate_batch::validate(&args(batch)).is_err());
        let local = sent(&json!({"prompt": "x", "target_node": "local"}));
        assert!(local["target_node"] == "local" && local.get("client_request_id").is_none());
    }

    #[test]
    fn delegate_batch_requires_paired_bounded_arguments() {
        for invalid in [
            json!({"prompt": "x", "batch_group_id": "group"}),
            json!({"prompt": "x", "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "../group", "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "a".repeat(MAX_ID_BYTES + 1), "batch_size": MIN_DELEGATE_BATCH_SIZE}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": MIN_DELEGATE_BATCH_SIZE - 1}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": MAX_DELEGATE_BATCH_SIZE + 1}),
            json!({"prompt": "x", "batch_group_id": "group", "batch_size": "2"}),
            json!({"prompt": "x", "batch_group_id": null, "batch_size": null}),
        ] {
            assert!(
                parse_request(DELEGATE_TASK, &args(invalid.clone())).is_err(),
                "{invalid}"
            );
        }
        let valid = args(json!({
            "prompt": "x", "batch_group_id": "a".repeat(MAX_ID_BYTES),
            "batch_size": MAX_DELEGATE_BATCH_SIZE,
        }));
        assert!(parse_request(DELEGATE_TASK, &valid).is_ok());
    }

    #[test]
    fn delegate_client_request_id_validates_bounds_and_omits_when_absent() {
        let too_long = "r".repeat(MAX_ID_BYTES + 1);
        for bad in [
            json!(""),
            json!("   "),
            json!("."),
            json!("a..b"),
            json!("../req"),
            json!("req/1"),
            json!("req 1"),
            json!("req\n1"),
            json!(too_long),
            json!(42),
            json!(null),
        ] {
            let input = args(json!({"prompt": "x", "client_request_id": bad}));
            assert!(parse_request(DELEGATE_TASK, &input).is_err(), "{bad}");
        }
        let max_id = "r".repeat(MAX_ID_BYTES);
        let with_id = parse_request(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "client_request_id": max_id})),
        )
        .unwrap();
        let sent: Value = serde_json::from_str(&with_id.http_parts().2).unwrap();
        assert_eq!(sent["client_request_id"], max_id);

        let without_id = parse_request(DELEGATE_TASK, &args(json!({"prompt": "x"}))).unwrap();
        let sent_without: Value = serde_json::from_str(&without_id.http_parts().2).unwrap();
        assert!(sent_without.get("client_request_id").is_none());
    }

    #[test]
    fn task_status_gets_delegate_by_id() {
        let schema = task_status_descriptor();
        assert_eq!(schema["inputSchema"], task_id_schema());
        assert!(schema["inputSchema"]["properties"].get("reason").is_none());
        let dir_reject = TempDir::new("status-no-reason");
        assert!(
            handle_call_in(
                TASK_STATUS,
                &args(json!({"task_id": "del_1", "reason": "not allowed"})),
                &dir_reject.0
            )
            .is_err()
        );
        let (dir, server) = mock_daemon(
            "status",
            "HTTP/1.1 200 OK",
            json!({"delegate": {"id": "del_1", "state": "completed", "summary": "12 tests passed"}}),
        );
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        let captured = server.join().unwrap();
        assert_eq!(captured.request_line, "GET /v1/delegates/del_1 HTTP/1.1");
        assert!(captured.body.is_empty());
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["state"], "completed");
    }

    #[test]
    fn project_rules_reads_only_active_section() {
        let (dir, server) = mock_daemon("rules", "HTTP/1.1 200 OK",
            json!({"active_rules":"enabled","project":{"docs":["private"]}}));
        let out = call(RULES, json!({"project_id":"demo"}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/projects/demo/rules HTTP/1.1");
        assert_eq!(out.payload["result"], "enabled");
    }

    #[test]
    fn task_list_passes_limit_and_defaults_to_twenty() {
        let (dir, server) = mock_daemon(
            "list",
            "HTTP/1.1 200 OK",
            json!({"delegates": [{"id": "del_1"}, {"id": "del_2"}]}),
        );
        let out = call(TASK_LIST, json!({"limit": 5}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/delegates?limit=5 HTTP/1.1");
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegates"].as_array().unwrap().len(), 2);

        let (dir, server) = mock_daemon("list-default", "HTTP/1.1 200 OK", json!({"delegates": []}));
        let out = call(TASK_LIST, json!({}), &dir.0);
        assert_eq!(server.join().unwrap().request_line, "GET /v1/delegates?limit=20 HTTP/1.1");
        assert!(!out.is_error);
    }

    #[test]
    fn task_cancel_posts_to_cancel_route() {
        let (dir, server) = mock_daemon(
            "cancel",
            "HTTP/1.1 200 OK",
            json!({"delegate": {"id": "del_1", "state": "cancelled"}}),
        );
        let out = call(TASK_CANCEL, json!({"task_id": "del_1"}), &dir.0);
        let captured = server.join().unwrap();
        assert_eq!(captured.request_line, "POST /v1/delegates/del_1/cancel HTTP/1.1");
        assert!(captured.body.is_empty());
        assert!(!out.is_error);
        assert_eq!(out.payload["result"]["delegate"]["state"], "cancelled");

        let multiline = "superseded:\n\t- line one\r\n\t- line two";
        let req = parse_request(
            TASK_CANCEL,
            &args(json!({"task_id": "del_1", "reason": multiline})),
        )
        .unwrap();
        let sent: Value = serde_json::from_str(&req.http_parts().2).unwrap();
        assert_eq!(sent["reason"], multiline);

        for bad_reason in ["\n\t  ", "bad\u{0000}nul", "bad\u{0007}bell"] {
            assert!(
                parse_request(
                    TASK_CANCEL,
                    &args(json!({"task_id": "del_1", "reason": bad_reason})),
                )
                .is_err(),
                "{bad_reason:?}"
            );
        }
    }

    #[test]
    fn invalid_ids_and_args_are_rejected_before_any_io() {
        let dir = TempDir::new("invalid");
        let too_long = "a".repeat(MAX_ID_BYTES + 1);
        for bad in ["", "..", ".", "a..b", "../etc", "a/b", "a\\b", "del 1", "del%2f", too_long.as_str()] {
            for tool in [TASK_STATUS, TASK_CANCEL] {
                assert!(
                    handle_call_in(tool, &args(json!({"task_id": bad})), &dir.0).is_err(),
                    "{tool} accepted {bad:?}"
                );
            }
        }
        assert!(handle_call_in(TASK_STATUS, &args(json!({"task_id": 7})), &dir.0).is_err());
        assert!(handle_call_in(TASK_STATUS, &args(json!({})), &dir.0).is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "parent_thread_id": "../x"})),
            &dir.0
        )
        .is_err());
        assert!(handle_call_in(DELEGATE_TASK, &args(json!({"prompt": "   "})), &dir.0).is_err());
        assert!(handle_call_in(DELEGATE_TASK, &args(json!({})), &dir.0).is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "provider": "co dex"})),
            &dir.0
        )
        .is_err());
        assert!(handle_call_in(
            DELEGATE_TASK,
            &args(json!({"prompt": "x", "extra": true})),
            &dir.0
        )
        .is_err());
        for limit in [json!(0), json!(101), json!(-1), json!(2.5), json!("5")] {
            assert!(handle_call_in(TASK_LIST, &args(json!({"limit": limit})), &dir.0).is_err());
        }
        assert!(is_safe_id("del_1.v2-a"));
    }

    #[test]
    fn unreachable_daemon_fails_closed() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let dir = TempDir::new("unreachable");
        std::fs::write(dir.0.join(HTTP_PORT_FILE), port.to_string()).unwrap();
        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), TEST_TOKEN).unwrap();
        let out = call(TASK_LIST, json!({}), &dir.0);
        assert!(out.is_error);
        assert_eq!(out.payload["available"], false);
        assert_eq!(out.payload["reason"], "daemon_unreachable");
        assert_eq!(out.payload["tool"], TASK_LIST);
        assert_no_token(&out);
    }

    #[test]
    fn missing_or_bad_config_fails_closed() {
        let dir = TempDir::new("unconfigured");
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_unconfigured");

        std::fs::write(dir.0.join(HTTP_PORT_FILE), "8080").unwrap();
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert_eq!(out.payload["reason"], "daemon_unconfigured");

        std::fs::write(dir.0.join(HTTP_TOKEN_FILE), "short").unwrap();
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        assert_eq!(out.payload["reason"], "invalid_bearer_token");

        for bad_port in ["0", "65536", "http://evil:80", "-1", ""] {
            std::fs::write(dir.0.join(HTTP_PORT_FILE), bad_port).unwrap();
            let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
            assert!(out.is_error);
            assert_eq!(out.payload["reason"], "invalid_http_port", "port {bad_port:?}");
        }
    }

    #[test]
    fn redirects_auth_and_http_errors_fail_closed() {
        let (dir, server) = mock_daemon(
            "redirect",
            "HTTP/1.1 302 Found",
            json!({"location": "http://example.com/"}),
        );
        let out = call(TASK_STATUS, json!({"task_id": "del_1"}), &dir.0);
        server.join().unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_redirect_refused");
        assert_eq!(out.payload["http_status"], 302);

        let (dir, server) = mock_daemon("auth", "HTTP/1.1 401 Unauthorized", json!({"error": "unauthorized"}));
        let out = call(TASK_LIST, json!({}), &dir.0);
        server.join().unwrap();
        assert_eq!(out.payload["reason"], "daemon_auth_rejected");

        let (dir, server) = mock_daemon(
            "notfound",
            "HTTP/1.1 404 Not Found",
            json!({"error": "not_found", "detail": format!("token={TEST_TOKEN}")}),
        );
        let out = call(TASK_CANCEL, json!({"task_id": "del_9"}), &dir.0);
        server.join().unwrap();
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "daemon_http_error");
        assert_eq!(out.payload["http_status"], 404);
        assert_eq!(out.payload["error"]["error"], "not_found");
        assert_no_token(&out);
    }

    #[test]
    fn oversized_list_is_trimmed_within_cap() {
        let rows: Vec<Value> = (0..100)
            .map(|i| json!({"id": format!("del_{i}"), "prompt": "x".repeat(1_000)}))
            .collect();
        let (dir, server) = mock_daemon("big", "HTTP/1.1 200 OK", json!({"delegates": rows}));
        let out = call(TASK_LIST, json!({"limit": 100}), &dir.0);
        server.join().unwrap();
        assert!(!out.is_error);
        assert_eq!(out.payload["truncated"], true);
        assert!(serialized_len(&out.payload) <= MAX_DELEGATE_MCP_BYTES);
        assert!(!out.payload["result"]["delegates"].as_array().unwrap().is_empty());
    }

    #[test]
    fn daemon_dir_resolution_and_registry() {
        let skill = Path::new("skill-root");
        assert_eq!(resolve_daemon_dir_from(None, skill), skill.join("daemon"));
        assert_eq!(
            resolve_daemon_dir_from(Some(OsString::new()), skill),
            skill.join("daemon")
        );
        assert_eq!(
            resolve_daemon_dir_from(Some(OsString::from("custom-dir")), skill),
            PathBuf::from("custom-dir")
        );
        let names: Vec<String> = descriptors()
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(names, TOOL_NAMES);
        assert!(TOOL_NAMES.iter().all(|n| is_delegate_tool(n)));
        assert!(!is_delegate_tool("rag_search"));
        let endpoint = DaemonEndpoint {
            addr: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 1),
            token: TEST_TOKEN.to_owned(),
        };
        assert!(!format!("{endpoint:?}").contains(TEST_TOKEN));
    }
