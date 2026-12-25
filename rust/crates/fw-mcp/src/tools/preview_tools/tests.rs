use super::*;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;

fn spawn_mock_daemon_with_status(
    expected_path: &'static str,
    status_line: &'static str,
    response_body: String,
) -> LocalApiEndpoint {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let token = "0123456789abcdef0123456789abcdef".to_owned();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut req_bytes = Vec::new();
        let mut buf = [0u8; 4096];
        while !req_bytes.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            req_bytes.extend_from_slice(&buf[..n]);
        }
        let req = String::from_utf8_lossy(&req_bytes);
        assert!(req.contains(expected_path), "unexpected request: {req}");
        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        stream.write_all(resp.as_bytes()).unwrap();
    });
    LocalApiEndpoint { addr, token }
}

fn spawn_mock_daemon(expected_path: &'static str, response_body: &'static str) -> LocalApiEndpoint {
    spawn_mock_daemon_with_status(expected_path, "200 OK", response_body.to_owned())
}

#[test]
fn registers_all_five_preview_and_fetch_tool_schemas() {
    let list = descriptors();
    let names: Vec<&str> = list
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            TOOL_PREVIEW_STATUS,
            TOOL_PREVIEW_OPEN,
            TOOL_PREVIEW_SCREENSHOT,
            TOOL_PREVIEW_SNAPSHOT,
            TOOL_FETCH_URL,
        ]
    );
    for name in &names {
        assert!(is_preview_tool(name), "{name}");
    }
    let snapshot = list
        .iter()
        .find(|d| d["name"] == TOOL_PREVIEW_SNAPSHOT)
        .unwrap();
    assert!(
        snapshot["description"]
            .as_str()
            .unwrap()
            .contains("untrusted external web content")
    );
    assert_eq!(snapshot["inputSchema"]["additionalProperties"], false);
    assert_eq!(snapshot["inputSchema"]["properties"]["max_chars"]["maximum"], 64_000);
    assert_eq!(snapshot["annotations"]["openWorldHint"], true);
    assert_eq!(snapshot["annotations"]["idempotentHint"], false);

    let fetch = list.iter().find(|d| d["name"] == TOOL_FETCH_URL).unwrap();
    assert!(
        fetch["description"]
            .as_str()
            .unwrap()
            .contains("untrusted external web content")
    );
    assert_eq!(fetch["inputSchema"]["required"], json!(["url"]));
    assert_eq!(fetch["inputSchema"]["additionalProperties"], false);
    assert_eq!(fetch["annotations"]["openWorldHint"], true);
    assert_eq!(fetch["annotations"]["idempotentHint"], false);
}

#[test]
fn validates_preview_urls_and_viewport() {
    assert_eq!(
        validate_preview_url("http://127.0.0.1:3000/").as_deref(),
        Ok("http://127.0.0.1:3000/")
    );
    assert_eq!(
        validate_preview_url("HTTPS://example.com/view").as_deref(),
        Ok("https://example.com/view")
    );
    assert_eq!(
        validate_preview_url("https://example.com./").as_deref(),
        Ok("https://example.com./")
    );
    assert_eq!(
        validate_preview_url("https://example.com.:443/path").as_deref(),
        Ok("https://example.com.:443/path")
    );
    assert_eq!(
        validate_preview_url("http://cdn.example.com/it's.js").as_deref(),
        Ok("http://cdn.example.com/it's.js")
    );
    for bad in [
        "",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,hi",
        "https://user:pass@example.com/",
        "http://example.com:0/",
        "https://example.com../",
        "https://./",
        "http://[::1.]:80/",
    ] {
        assert!(validate_preview_url(bad).is_err(), "{bad:?}");
    }
    assert!(parse_viewport_dim(Some(&json!(1280)), "width").is_ok());
    assert!(parse_viewport_dim(Some(&json!(80)), "width").is_err());
    assert!(parse_viewport_dim(Some(&json!(5000)), "height").is_err());
}

#[test]
fn executes_preview_and_fetch_tools_against_loopback() {
    let ep_status = spawn_mock_daemon(
        "GET /v1/preview/status HTTP/1.1",
        r#"{"ok":true,"active":false,"browser_available":true}"#,
    );
    let status = execute_status(&ep_status, None, Duration::from_secs(2));
    assert!(!status.is_error);
    assert_eq!(status.payload["available"], true);
    assert_eq!(status.payload["browser_available"], true);

    let ep_open = spawn_mock_daemon(
        "POST /v1/preview/open HTTP/1.1",
        r#"{"ok":true,"active":true,"url":"http://127.0.0.1:5173/"}"#,
    );
    let opened = execute_open(
        &ep_open,
        &json!({"url":"http://127.0.0.1:5173/"}),
        None,
        Duration::from_secs(2),
    );
    assert!(!opened.is_error);
    assert_eq!(opened.payload["active"], true);

    let ep_shot = spawn_mock_daemon(
        "POST /v1/preview/screenshot HTTP/1.1",
        r#"{"ok":true,"url":"http://127.0.0.1:5173/","path":"preview.png","screenshot_url":"file:///preview.png"}"#,
    );
    let shot = execute_screenshot(&ep_shot, &json!({}), None, Duration::from_secs(2));
    assert!(!shot.is_error);
    assert_eq!(shot.payload["path"], "preview.png");

    let ep_snap = spawn_mock_daemon(
        "POST /v1/preview/snapshot HTTP/1.1",
        r#"{"ok":true,"url":"https://x.com/orbis","final_url":"https://x.com/orbis","title":"Orbis","text":"Hello","truncated":false,"untrusted_external_content":true}"#,
    );
    let snap = execute_snapshot(
        &ep_snap,
        &json!({"url":"https://x.com/orbis","max_chars":4096}),
        None,
        Duration::from_secs(2),
    );
    assert!(!snap.is_error);
    assert_eq!(snap.payload["title"], "Orbis");
    assert_eq!(snap.payload["untrusted_external_content"], true);

    let ep_fetch = spawn_mock_daemon(
        "POST /v1/preview/fetch HTTP/1.1",
        r#"{"ok":true,"url":"https://example.com/","final_url":"https://example.com/","status":200,"content_type":"text/html","title":"Example","text":"Body","truncated":false,"untrusted_external_content":true}"#,
    );
    let fetched = execute_fetch_url(
        &ep_fetch,
        &json!({"url":"https://example.com/"}),
        None,
        Duration::from_secs(2),
    );
    assert!(!fetched.is_error);
    assert_eq!(fetched.payload["status"], 200);
    assert_eq!(fetched.payload["text"], "Body");
}

#[test]
fn rejects_bad_preview_and_fetch_args_before_network() {
    let dir = std::env::temp_dir();
    let mut bad = Map::new();
    bad.insert("url".into(), json!("file:///etc/passwd"));
    assert!(handle_call(TOOL_PREVIEW_OPEN, &bad, &dir).is_err());
    assert!(handle_call(TOOL_PREVIEW_SNAPSHOT, &bad, &dir).is_err());
    assert!(handle_call(TOOL_FETCH_URL, &bad, &dir).is_err());

    let mut bad_chars = Map::new();
    bad_chars.insert("url".into(), json!("https://example.com/"));
    bad_chars.insert("max_chars".into(), json!(100_000));
    assert!(handle_call(TOOL_FETCH_URL, &bad_chars, &dir).is_err());
    assert!(handle_call(TOOL_PREVIEW_SNAPSHOT, &bad_chars, &dir).is_err());

    let mut missing_url = Map::new();
    missing_url.insert("max_chars".into(), json!(1024));
    assert!(handle_call(TOOL_FETCH_URL, &missing_url, &dir).is_err());

    let mut extra = Map::new();
    extra.insert("bogus".into(), json!(true));
    assert!(handle_call(TOOL_PREVIEW_STATUS, &extra, &dir).is_err());
}

#[test]
fn handles_large_payloads_surfaces_allowlisted_error_codes_and_preserves_untrusted_tags() {
    // 1. Response > 256 KiB (300 KiB JSON) succeeds under the 512 KiB cap.
    let big_text = "あ".repeat(100_000); // 300,000 UTF-8 bytes
    let big_body = json!({
        "ok": true,
        "url": "https://example.com/",
        "final_url": "https://example.com/",
        "status": 200,
        "text": big_text,
        "truncated": false,
        "untrusted_external_content": true,
        "content_notice": "Untrusted external web content."
    })
    .to_string();
    assert!(big_body.len() > 256 * 1024 && big_body.len() < 512 * 1024);
    let ep_big = spawn_mock_daemon_with_status("POST /v1/preview/fetch HTTP/1.1", "200 OK", big_body);
    let fields = vec!["text".to_owned()];
    let out = execute_fetch_url(
        &ep_big,
        &json!({"url":"https://example.com/"}),
        Some(&fields),
        Duration::from_secs(2),
    );
    assert!(!out.is_error);
    // Even with fields=["text"], untrusted_external_content and content_notice stay preserved.
    assert_eq!(out.payload["untrusted_external_content"], true);
    assert_eq!(
        out.payload["content_notice"],
        "Untrusted external web content."
    );
    assert!(out.payload.get("final_url").is_none());

    // 2. Allowlisted daemon error code surfaces cleanly on non-2xx responses.
    let ep_err = spawn_mock_daemon_with_status(
        "POST /v1/preview/fetch HTTP/1.1",
        "400 Bad Request",
        r#"{"schema_version":1,"error":{"code":"preview_url_private_blocked"}}"#.to_owned(),
    );
    let err_out = execute_fetch_url(
        &ep_err,
        &json!({"url":"https://example.com/"}),
        None,
        Duration::from_secs(2),
    );
    assert!(err_out.is_error);
    assert_eq!(err_out.payload["reason"], "preview_url_private_blocked");
    assert_eq!(err_out.payload["http_status"], 400);

    // 3. Unknown non-allowlisted code falls back to generic daemon_http_error.
    let ep_unknown = spawn_mock_daemon_with_status(
        "POST /v1/preview/snapshot HTTP/1.1",
        "502 Bad Gateway",
        r#"{"schema_version":1,"error":{"code":"unexpected_internal_trace"}}"#.to_owned(),
    );
    let unknown_out = execute_snapshot(
        &ep_unknown,
        &json!({"url":"https://example.com/"}),
        None,
        Duration::from_secs(2),
    );
    assert!(unknown_out.is_error);
    assert_eq!(unknown_out.payload["reason"], "daemon_http_error");
    assert_eq!(unknown_out.payload["http_status"], 502);
}
