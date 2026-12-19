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
        json!({"include_children":true}), json!({"view":"full","include_children":false}),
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
        json!({"cursor":token}),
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
        let result = read_page("/v1/threads/t", &args, |route| {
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
    let result = read_page("/v1/threads/t", &args, |path| {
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
    let result = read_page("/v1/threads/t", &args, |path| {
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
        let result = read_page("/v1/threads/t", &args, |path| {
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
