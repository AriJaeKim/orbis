use super::*;

fn validated(name: &str, args: Value) -> Map<String, Value> {
    let args = args.as_object().unwrap();
    validate_call(name, args).unwrap();
    args.clone()
}

#[test]
fn targeted_interrupt_preserves_the_accepted_prompt_and_legacy_empty_request() {
    let name = "thread_interrupt";
    assert_eq!(interrupt_body(&validated(name, json!({"id":"t"}))), None);
    for prompt in ["p:1.foo-bar_2".into(), "a".repeat(128)] {
        let args = validated(name, json!({"id":"t","expected_prompt_id":prompt}));
        assert_eq!(interrupt_body(&args), Some(json!({"expected_prompt_id":prompt})));
    }
    for invalid in [
        json!(null), json!(""), json!("."), json!(".."), json!("p%3A1"),
        json!("a/b"), json!("a\nb"), json!("a".repeat(129)), json!(1),
    ] {
        let args = json!({"id":"t","expected_prompt_id":invalid});
        assert!(validate_call(name, args.as_object().unwrap()).is_err(), "{args}");
    }
}

#[test]
fn summary_child_links_are_explicit_and_repeatable() {
    let name = "thread_list";
    let token = "a".repeat(80);
    let mut args = json!({"view":"summary","include_children":true});
    assert_eq!(list_route(&validated(name, args.clone())), "/v1/threads?view=summary&include_children=1");
    args["cursor"] = json!(token);
    assert_eq!(list_route(&validated(name, args)), format!("/v1/threads?view=summary&cursor={token}&include_children=1"));
    let omit = json!({"view":"summary","include_children":false});
    assert_eq!(list_route(&validated(name, omit)), "/v1/threads?view=summary");
    for invalid in [
        json!({"view":"full","include_children":true}), json!({"view":"full","include_children":false}),
        json!({"view":"summary","include_children":"1"}),
    ] {
        assert!(validate_call(name, invalid.as_object().unwrap()).is_err());
    }
}

#[test]
fn summary_round_trips_next_cursor_and_keeps_the_snapshot_filters() {
    let token = format!("0000000000000002{}", "ab".repeat(32));
    let mut args = json!({"project":"a.b","limit":2,"archived":false,"view":"summary"});
    let first = "/v1/threads?project=a.b&limit=2&archived=false&view=summary";
    assert_eq!(list_route(&validated("thread_list", args.clone())), first);
    let page = json!({"schema_version":1,"threads":[{"id":"a"},{"id":"b"}],
        "next_cursor":token,"has_more":true});
    let result = output(Ok(page.clone()));
    assert_eq!(result.payload, page);
    args["cursor"] = result.payload["next_cursor"].clone();
    assert_eq!(
        list_route(&validated("thread_list", args)),
        format!("{first}&cursor={token}")
    );
}

#[test]
fn the_bare_list_pages_with_its_own_cursor() {
    let token = format!("0000000000000064{}", "ab".repeat(32));
    let page = json!({"schema_version":1,"threads":[{"id":"a"}],"next_cursor":token,"has_more":true});
    let next = output(Ok(page)).payload["next_cursor"].clone();
    for (args, path) in [
        (json!({"cursor":next}), format!("/v1/threads?cursor={token}")),
        (
            json!({"cursor":next,"limit":2,"project":"a.b"}),
            format!("/v1/threads?project=a.b&limit=2&cursor={token}"),
        ),
        (
            json!({"cursor":next,"include_children":true}),
            format!("/v1/threads?cursor={token}&include_children=1"),
        ),
        (json!({"include_children":true}), "/v1/threads?include_children=1".into()),
    ] {
        assert_eq!(list_route(&validated("thread_list", args)), path);
    }
}

#[test]
fn full_list_preserves_legacy_routes_and_accepts_explicit_full() {
    for (args, path) in [
        (json!({}), "/v1/threads"),
        (json!({"view":"full"}), "/v1/threads?view=full"),
        (
            json!({"limit":1000,"archived":true}),
            "/v1/threads?limit=1000&archived=true",
        ),
    ] {
        assert_eq!(list_route(&validated("thread_list", args)), path);
    }
}

#[test]
fn list_rejects_invalid_view_cursor_and_filters_before_connecting() {
    let token = "a".repeat(80);
    for args in [
        json!({"cursor":"abcd"}),
        json!({"cursor":"0".repeat(80)}),
        json!({"view":"full","cursor":token}),
        json!({"view":"summary&limit=2"}),
        json!({"view":"summary","cursor":""}),
        json!({"view":"summary","cursor":"abcd"}),
        json!({"view":"summary","cursor":"0".repeat(80)}),
        json!({"view":"summary","cursor":"g".repeat(80)}),
        json!({"view":"summary","cursor":"a".repeat(81)}),
        json!({"view":"summary","cursor":format!("{token}&limit=1")}),
        json!({"view":"summary","project":"x&limit=1"}),
        json!({"view":"summary","limit":1001}),
        json!({"view":"summary","archived":1}),
    ] {
        assert!(
            validate_call("thread_list", args.as_object().unwrap()).is_err(),
            "{args}"
        );
    }
}

#[test]
fn history_opt_out_requires_a_bounded_hex_cursor() {
    for args in [
        json!({"id":"t","include_delegates":false}),
        json!({"id":"t","cursor":"","include_delegates":false}),
        json!({"id":"t","cursor":"abc","include_delegates":false}),
        json!({"id":"t","cursor":"ab&preview=1","include_delegates":false}),
        json!({"id":"t","cursor":"aa".repeat(2049),"include_delegates":false}),
        json!({"id":"t","cursor":"abcd","include_delegates":"false"}),
        json!({"id":"t","cursor":"abcd","max_bytes":0}),
    ] {
        assert!(
            validate_call("thread_read", args.as_object().unwrap()).is_err(),
            "{args}"
        );
    }
}

#[test]
fn read_keeps_delegates_by_default_and_on_explicit_true() {
    for (args, path) in [
        (json!({"id":"t"}), "/v1/threads/t?max_bytes=12288"),
        (
            json!({"id":"t","cursor":"aBcd","include_delegates":true}),
            "/v1/threads/t?max_bytes=12288&cursor=aBcd",
        ),
    ] {
        let args = validated("thread_read", args);
        let page = json!({"thread":{"id":"t"},"delegates":[{"id":"child"}]});
        let result = read_page("/v1/threads/t", &args, TOOL_BYTES, |route| {
            assert_eq!(route, path);
            Ok(page.clone())
        });
        assert_eq!(result.unwrap(), page);
    }
}

#[test]
fn history_opt_out_forwards_the_encoded_cursor_and_returns_messages() {
    let cursor = hex::encode(br#"{"thread_id":"t","clear_generation":"","before_id":"m2"}"#);
    let args = validated(
        "thread_read",
        json!({"id":"t","cursor":cursor,"max_bytes":512,"include_delegates":false}),
    );
    let page =
        json!({"thread":{"id":"t","messages":[{"id":"m1"}]},"has_more":false,"older_cursor":null});
    let result = read_page("/v1/threads/t", &args, TOOL_BYTES, |path| {
        assert_eq!(
            path,
            format!("/v1/threads/t?max_bytes=512&cursor={cursor}&include_delegates=0")
        );
        Ok(page.clone())
    });
    assert_eq!(result.unwrap(), page);
}

fn http_error(status: u16) -> ToolOutput {
    let mut error = tool_error("daemon_http_error");
    error.payload["http_status"] = json!(status);
    error
}

#[test]
fn history_preview_reuses_cursor_without_delegates_flag_or_limit() {
    let args = validated(
        "thread_read",
        json!({"id":"t","cursor":"aBcd","include_delegates":false}),
    );
    let mut paths = Vec::new();
    let result = read_page("/v1/threads/t", &args, TOOL_BYTES, |path| {
        paths.push(path.to_owned());
        if paths.len() == 1 {
            return Err(http_error(413));
        }
        Ok(json!({"preview":true,"older_cursor":"ef01"}))
    });
    assert_eq!(result.unwrap()["older_cursor"], "ef01");
    assert_eq!(
        paths,
        [
            "/v1/threads/t?max_bytes=12288&cursor=aBcd&include_delegates=0",
            "/v1/threads/t?preview=1&cursor=aBcd",
        ]
    );
}

#[test]
fn history_does_not_retry_explicit_limits_or_cursor_errors() {
    for (status, bytes) in [(413, Some(512)), (409, None), (400, None)] {
        let mut args = json!({"id":"t","cursor":"abcd","include_delegates":false});
        if let Some(limit) = bytes {
            args["max_bytes"] = json!(limit);
        }
        let args = validated("thread_read", args);
        let mut requests = 0;
        let result = read_page("/v1/threads/t", &args, TOOL_BYTES, |path| {
            requests += 1;
            assert_eq!(
                path,
                format!(
                    "/v1/threads/t?max_bytes={}&cursor=abcd&include_delegates=0",
                    bytes.unwrap_or(12288)
                )
            );
            Err(http_error(status))
        });
        assert_eq!(requests, 1);
        assert_eq!(result.unwrap_err().payload["http_status"], status);
    }
}

#[test]
fn thread_prompt_dispatch_refuses_limited_caller_permission_modes() {
    let cases = [
        (
            "thread_send",
            json!({"id": "chat-1", "prompt": "run command"}),
        ),
        (
            "thread_launch",
            json!({"title": "Escalation", "provider": "codex", "model": "gpt-6-luna", "prompt": "run command"}),
        ),
        (
            "create_threads",
            json!({"threads": [
                {"title": "Empty", "provider": "codex", "model": "gpt-6-luna"},
                {"title": "With prompt", "provider": "codex", "model": "gpt-6-luna", "prompt": "run command"}
            ]}),
        ),
    ];
    for (tool_name, body) in &cases {
        let args = body.as_object().unwrap();
        for mode in ["read_only", "supervised", "auto_accept_edits", "auto", "unknown"] {
            let out =
                handle_call_with_permission(tool_name, args, Path::new("."), Some(mode), TOOL_BYTES)
                    .expect("limited caller returns structured blocker");
            assert!(out.is_error, "{tool_name} {mode}");
            assert_eq!(out.payload["ok"], false, "{tool_name} {mode}");
            assert_eq!(
                out.payload["reason"], "thread_prompt_requires_full_access",
                "{tool_name} {mode}"
            );
            assert_eq!(
                out.payload["caller_permission_mode"], mode,
                "{tool_name} {mode}"
            );
        }
    }
    assert!(caller_thread_prompt_blocker(None).is_none());
    assert!(caller_thread_prompt_blocker(Some("")).is_none());
    assert!(caller_thread_prompt_blocker(Some("full_access")).is_none());
    assert!(caller_thread_prompt_blocker(Some(" FULL_ACCESS ")).is_none());

    // Metadata-only thread creation without a prompt is not blocked by the prompt guard.
    let missing_dir = Path::new("nonexistent-fw-mcp-thread-permission-dir");
    let no_prompt_launch =
        json!({"title": "Metadata only", "provider": "codex", "model": "gpt-6-luna"});
    let out = handle_call_with_permission(
        "thread_launch",
        no_prompt_launch.as_object().unwrap(),
        missing_dir,
        Some("read_only"),
        TOOL_BYTES,
    )
    .unwrap();
    assert_ne!(out.payload["reason"], "thread_prompt_requires_full_access");

    let no_prompt_batch = json!({"threads": [no_prompt_launch]});
    let out = handle_call_with_permission(
        "create_threads",
        no_prompt_batch.as_object().unwrap(),
        missing_dir,
        Some("read_only"),
        TOOL_BYTES,
    )
    .unwrap();
    assert_ne!(out.payload["reason"], "thread_prompt_requires_full_access");
}

#[test]
fn oversized_summary_repages_on_the_daemon_without_skipping_rows() {
    let cursor = format!("0000000000000001{}", "ab".repeat(32));
    let next = format!("0000000000000002{}", "ab".repeat(32));
    let args = validated("thread_list", json!({"limit":1000,"cursor":cursor}));
    let mut calls = 0;
    let page = list_page(&args, TOOL_BYTES, |path| {
        calls += 1;
        let route = format!("/v1/threads?limit=1000&cursor={cursor}");
        if calls == 1 {
            assert_eq!(path, route);
            return Ok(json!({"threads":["界\"".repeat(60000)], "next_cursor":"would-skip"}));
        }
        assert_eq!(path, format!("{route}&max_bytes=262144"));
        Ok(json!({"threads":[{"id":"one"}],"has_more":true,"next_cursor":next}))
    }).unwrap();
    assert_eq!(calls, 2);
    assert_eq!(page["next_cursor"], next);
    assert_eq!(page["threads"][0]["id"], "one");
}

#[test]
fn oversized_history_including_delegates_uses_preview_at_the_same_cursor() {
    let args = validated("thread_read", json!({"id":"t","max_bytes":786432,"cursor":"abcd"}));
    for status in [200, 413] {
        let mut paths = Vec::new();
        let page = read_page("/v1/threads/t", &args, TOOL_BYTES, |path| {
            paths.push(path.to_string());
            if paths.len() == 1 {
                if status == 413 { return Err(http_error(413)); }
                return Ok(json!({"delegates":["\n".repeat(140000)],"older_cursor":"would-skip"}));
            }
            Ok(json!({"preview":true,"older_cursor":"ef01","thread":{"messages":[{"id":"m"}]}}))
        }).unwrap();
        assert_eq!(paths, ["/v1/threads/t?max_bytes=262144&cursor=abcd", "/v1/threads/t?preview=1&cursor=abcd"]);
        let (text, structured) = crate::compact::bound_tool_answer(page.clone(), page.to_string(), TOOL_BYTES);
        assert_eq!(structured["older_cursor"], "ef01");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), structured);
    }
}

#[test]
fn pages_are_selected_against_the_configured_answer_cap() {
    let cap = 1024;
    let large = json!({"threads":["x".repeat(2000)],"older_cursor":"would-skip"});
    let args = validated("thread_list", json!({}));
    let mut paths = Vec::new();
    let page = list_page(&args, cap, |path| {
        paths.push(path.to_string());
        Ok(if paths.len() == 1 { large.clone() } else { json!({"threads":[]}) })
    });
    assert_eq!(page.unwrap(), json!({"threads":[]}));
    assert_eq!(paths, ["/v1/threads", "/v1/threads?max_bytes=1024"]);
    let args = validated("thread_read", json!({"id":"t","max_bytes":4096}));
    let mut paths = Vec::new();
    let page = read_page("/v1/threads/t", &args, cap, |path| {
        paths.push(path.to_string());
        Ok(if paths.len() == 1 { large.clone() } else { json!({"preview":true}) })
    });
    assert_eq!(page.unwrap(), json!({"preview":true}));
    assert_eq!(paths, ["/v1/threads/t?max_bytes=1024", "/v1/threads/t?preview=1"]);
}

#[test]
fn oversized_preview_is_shortened_and_keeps_its_cursor() {
    let cap = 1024;
    let args = validated("thread_read", json!({"id":"t"}));
    let read = |preview: Value| {
        let mut calls = 0;
        read_page("/v1/threads/t", &args, cap, |_| {
            calls += 1;
            if calls == 1 { Err(http_error(413)) } else { Ok(preview.clone()) }
        })
    };
    let preview = json!({"preview":true,"content_truncated":false,"older_cursor":"ef01",
        "thread":{"messages":[{"id":"m","content":"界".repeat(768)}]}});
    let page = read(preview).unwrap();
    assert!(page.to_string().len() <= cap);
    assert_eq!(page["older_cursor"], "ef01");
    assert_eq!(page["content_truncated"], true);
    assert!(page["thread"]["messages"][0]["content"].as_str().unwrap().starts_with('界'));
    let (_, structured) = crate::compact::bound_tool_answer(page.clone(), page.to_string(), cap);
    assert_eq!(structured, page);
    let unfittable = read(json!({"older_cursor":"ef01","delegates":["x".repeat(cap)]}));
    assert_eq!(unfittable.unwrap_err().payload["reason"], "thread_preview_too_large");
}

// Every "/tmp/a" grows when redacted, so a page that fits raw can overflow.
fn expanding(bytes: usize, cursor_field: &str) -> Value {
    let mut page = json!({"preview":true,"thread":{"messages":[{"content":""}]}});
    page[cursor_field] = json!("ef01");
    let room = bytes - page.to_string().len();
    let content: String = "/tmp/a ".chars().cycle().take(room).collect();
    page["thread"]["messages"][0]["content"] = json!(content);
    assert_eq!(page.to_string().len(), bytes);
    assert!(redacted(page.clone()).to_string().len() > 1024);
    page
}

fn assert_cursor_survives(page: Value, cursor_field: &str, cap: usize) {
    let sent = output(Ok(page)).payload;
    assert!(sent.to_string().len() <= cap, "{sent}");
    let (_, structured) = crate::compact::bound_tool_answer(sent.clone(), sent.to_string(), cap);
    assert_eq!(structured[cursor_field], "ef01");
}

#[test]
fn a_list_page_that_redaction_lengthens_is_repaged_smaller() {
    let args = validated("thread_list", json!({}));
    let mut paths = Vec::new();
    let page = list_page(&args, 1024, |path| {
        paths.push(path.to_string());
        Ok(match paths.len() {
            1 | 2 => expanding(1020, "next_cursor"),
            _ => json!({"threads":[],"next_cursor":"ef01"}),
        })
    })
    .unwrap();
    assert_eq!(paths.len(), 3);
    let limit: usize = paths[2].rsplit('=').next().unwrap().parse().unwrap();
    assert!(limit < 1024, "{paths:?}");
    assert_cursor_survives(page, "next_cursor", 1024);
    let stuck = list_page(&args, 1024, |_| Ok(expanding(1020, "next_cursor")));
    assert_eq!(stuck.unwrap_err().payload["reason"], "thread_list_page_too_large");
}

#[test]
fn a_repage_asks_for_less_than_the_raw_page_so_rows_can_drop() {
    let mut big = json!({"threads":[{"title":"/tmp/a"},{"title":""}],"next_cursor":"ef01"});
    let room = 1016 - big.to_string().len();
    big["threads"][1]["title"] = json!("x".repeat(room));
    assert_eq!(big.to_string().len(), 1016);
    assert_eq!(redacted(big.clone()).to_string().len(), 1025);
    let args = validated("thread_list", json!({}));
    // The daemon drops a row only when asked for less than both rows need.
    let page = list_page(&args, 1024, |path| {
        let limit = path.rsplit_once("max_bytes=").map(|(_, n)| n.parse::<usize>().unwrap());
        Ok(if limit.is_none_or(|n| n >= 1016) {
            big.clone()
        } else {
            json!({"threads":[{"title":"/tmp/a"}],"next_cursor":"ab02"})
        })
    })
    .unwrap();
    assert_eq!(page["threads"].as_array().unwrap().len(), 1);
    assert_eq!(page["next_cursor"], "ab02");
}

#[test]
fn history_and_preview_budget_the_redacted_page() {
    let args = validated("thread_read", json!({"id":"t"}));
    let mut calls = 0;
    let page = read_page("/v1/threads/t", &args, 1024, |_| {
        calls += 1;
        Ok(expanding(1020, "older_cursor"))
    })
    .unwrap();
    assert_eq!(calls, 2, "history falls back to the preview");
    assert_eq!(page["content_truncated"], true);
    assert_cursor_survives(page, "older_cursor", 1024);
}

#[test]
fn bookmark_summary_cap_and_steer_ack_validation_match_daemon_contracts() {
    let bm_schema = tool("thread_bookmark");
    assert_eq!(
        bm_schema["inputSchema"]["properties"]["summary"]["maxLength"],
        32 * 1024
    );
    assert!(
        validate_call(
            "thread_bookmark",
            json!({"id": "t", "action": "save", "summary": "x".repeat(32 * 1024)})
                .as_object()
                .unwrap(),
        )
        .is_ok()
    );
    assert!(
        validate_call(
            "thread_bookmark",
            json!({"id": "t", "action": "save", "summary": "x".repeat(32 * 1024 + 1)})
                .as_object()
                .unwrap(),
        )
        .is_err()
    );

    assert!(
        validate_call(
            "thread_steer",
            json!({"id": "t", "action": "ack", "ack_ids": ["steer_abc123_1"]})
                .as_object()
                .unwrap(),
        )
        .is_ok()
    );
    for invalid_steer in [
        json!({"id": "t", "action": "ack"}),
        json!({"id": "t", "action": "ack", "ack_ids": []}),
        json!({"id": "t", "action": "ack", "ack_ids": ["not_steer_prefix"]}),
        json!({"id": "t", "action": "ack", "ack_ids": ["steer_abc_1"], "drain": true}),
        json!({"id": "t", "action": "ack", "ack_ids": ["steer_abc_1"], "message": "extra"}),
        json!({"id": "t", "action": "get", "ack_ids": ["steer_abc_1"]}),
        json!({"id": "t", "action": "send", "message": "hi", "ack_ids": ["steer_abc_1"]}),
    ] {
        assert!(
            validate_call("thread_steer", invalid_steer.as_object().unwrap()).is_err(),
            "{invalid_steer}"
        );
    }
}
