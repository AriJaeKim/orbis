use super::*;
use crate::preview_routes::fetch::{RawHttpResponse, fetch_public_url};
use crate::storage::tests::temp_root;
use crate::subprocess_runner::tests::{
    assert_port_closed_promptly, helper_plan, wait_for_ready_port,
};
use std::collections::HashMap;
use std::sync::Mutex;

/// A stand-in browser that starts a child process holding a socket open.
fn fake_browser(mode: &str, ready_file: &Path) -> Command {
    let plan = helper_plan(mode, "");
    let mut command = Command::new(plan.program);
    command
        .args(plan.args)
        // Literal `HELPER_ENV` and `GRANDCHILD_READY_ENV`: the size gate must read them.
        .env("FW_TEST_SUBPROC_MODE", mode)
        .env("FW_TEST_GRANDCHILD_READY", ready_file)
        .current_dir(ready_file.parent().unwrap())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

#[test]
fn preview_timeout_kills_browser_tree() {
    const TIMEOUT: Duration = Duration::from_secs(5);
    let root = temp_root("fw-preview-tree-timeout");
    let ready_file = root.join("ready.txt");
    let mut command = fake_browser("spawn_grandchild_and_hang", &ready_file);
    let (outcome, survivors) = run_browser_tree(&mut command, TIMEOUT);

    assert_eq!(outcome, Err(PreviewCaptureError::Timeout));
    assert_eq!(survivors, Survivors::None);
    let port = wait_for_ready_port(&ready_file, Duration::ZERO);
    assert_port_closed_promptly(port, Duration::ZERO);
    std::fs::remove_dir_all(&root).expect("no process may still use the run directory");
}

#[test]
fn preview_exit_kills_browser_children_left_behind() {
    let root = temp_root("fw-preview-tree-exit");
    let ready_file = root.join("ready.txt");
    let mut command = fake_browser("spawn_grandchild_and_exit", &ready_file);
    let (outcome, survivors) = run_browser_tree(&mut command, SCREENSHOT_TIMEOUT);

    assert_eq!(outcome, Ok(()));
    assert_eq!(survivors, Survivors::None);
    let port = wait_for_ready_port(&ready_file, Duration::ZERO);
    assert_port_closed_promptly(port, Duration::ZERO);
    std::fs::remove_dir_all(&root).expect("no process may still use the run directory");
}

struct FakeBrowserBackend {
    available: bool,
    png_result: Result<Vec<u8>, PreviewCaptureError>,
}

impl FakeBrowserBackend {
    fn ok() -> Self {
        Self {
            available: true,
            png_result: Ok(b"\x89PNG\r\n\x1a\npreview-shot".to_vec()),
        }
    }
}

impl PreviewCaptureBackend for FakeBrowserBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        self.available.then(|| BrowserBinary {
            name: "edge",
            path: PathBuf::from("msedge"),
        })
    }

    fn capture_png(
        &self,
        _url: &str,
        _width: u32,
        _height: u32,
    ) -> Result<Vec<u8>, PreviewCaptureError> {
        self.png_result.clone()
    }
}

struct FakeSnapshotBackend {
    result: Result<SnapshotCapture, SnapshotError>,
}

impl PreviewSnapshotBackend for FakeSnapshotBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        Some(BrowserBinary {
            name: "chrome-headless-shell",
            path: PathBuf::from("chrome-headless-shell"),
        })
    }

    fn capture_dom(
        &self,
        _url: &url::Url,
        _width: u32,
        _height: u32,
        _timeout: Duration,
    ) -> Result<SnapshotCapture, SnapshotError> {
        self.result.clone()
    }
}

struct FakeFetchTransport {
    responses: HashMap<String, Result<RawHttpResponse, FetchError>>,
    seen: Mutex<Vec<String>>,
}

impl FakeFetchTransport {
    fn new(entries: Vec<(&str, Result<RawHttpResponse, FetchError>)>) -> Self {
        let responses = entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        Self {
            responses,
            seen: Mutex::new(Vec::new()),
        }
    }
}

impl FetchTransport for FakeFetchTransport {
    fn fetch_once(
        &self,
        url: &url::Url,
        _deadline: Instant,
        _read_body: bool,
    ) -> Result<RawHttpResponse, FetchError> {
        self.seen.lock().unwrap().push(url.to_string());
        self.responses
            .get(url.as_str())
            .cloned()
            .unwrap_or(Err(FetchError::TransportFailed))
    }
}

#[test]
fn html_preview_route_requires_auth_and_validates_raw_documents() {
    use crate::http::{BearerToken, Snapshot, route_at};

    let token = "html-preview-test-token-1234567890";
    let bearer = BearerToken::new(token).unwrap();
    let empty = json!({});
    let snapshot = Snapshot {
        status: &empty.clone().into(),
        providers: &empty,
    };
    let request = |body: &[u8], declared_len, auth| {
        let authorization = if auth {
            format!("Authorization: Bearer {token}\r\n")
        } else {
            String::new()
        };
        let mut raw = format!(
            "POST {PREVIEW_HTML_VALIDATE_PATH} HTTP/1.1\r\nHost: localhost\r\n{authorization}Content-Length: {declared_len}\r\n\r\n"
        )
        .into_bytes();
        raw.extend_from_slice(body);
        route_at(&raw, &snapshot, Some(&bearer), Utc::now())
    };
    let html = b"<!doctype html><html><p>preview</p></html>";
    assert_eq!(request(html, html.len(), false).status, 401);
    assert_eq!(request(html, html.len(), true).status, 200);

    for input in [
        b"API_KEY=placeholder".as_slice(),
        b"-----BEGIN PRIVATE KEY-----",
        br#"{"format":"json"}"#,
        b"\x89PNG\r\n\x1a\n",
        b"<html>\xff</html>",
    ] {
        let response = request(input, input.len(), true);
        assert_eq!(response.status, 400);
        let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"], "invalid_html_document");
    }

    let trap = b"<html><style>main{min-height:100dvh}</style></html>";
    let response = request(trap, trap.len(), true);
    assert_eq!(response.status, 400);
    let body: serde_json::Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(body["error"], "viewport_height_not_allowed");

    let oversized = crate::html_render_safety::MAX_PAGE_BYTES as usize + 1;
    assert_eq!(request(b"", oversized, true).status, 413);
}

#[test]
fn validates_preview_urls_strictly() {
    for (input, expected) in [
        ("http://127.0.0.1:3000/app", "http://127.0.0.1:3000/app"),
        (
            "https://example.com/demo?a=1&b=2#top",
            "https://example.com/demo?a=1&b=2#top",
        ),
        ("HTTPS://example.com:8443/", "https://example.com:8443/"),
        ("http://[::1]:5173/", "http://[::1]:5173/"),
    ] {
        assert_eq!(validate_preview_url(input).as_deref(), Ok(expected));
    }

    for bad in [
        "",
        "   ",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<h1>hi</h1>",
        "chrome://settings",
        "ftp://example.com/file",
        "https://user:pass@example.com/",
        "http://example.com:0/",
        "http://example.com/a b",
        "http://example.com/a\"b",
        "http://example.com\\evil",
        "http://..bad/",
    ] {
        assert!(validate_preview_url(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn validates_viewport_and_text_bounds() {
    assert_eq!(validate_viewport_dim(None), Ok(None));
    assert_eq!(validate_viewport_dim(Some(1280)), Ok(Some(1280)));
    assert_eq!(validate_viewport_dim(Some(159)), Err("invalid_viewport"));
    assert_eq!(validate_viewport_dim(Some(3841)), Err("invalid_viewport"));

    assert_eq!(validate_max_chars(None), Ok(DEFAULT_MAX_CHARS));
    assert_eq!(validate_max_chars(Some(1024)), Ok(1024));
    assert_eq!(validate_max_chars(Some(64_000)), Ok(64_000));
    assert_eq!(validate_max_chars(Some(10)), Err("invalid_max_chars"));
    assert_eq!(validate_max_chars(Some(64_001)), Err("invalid_max_chars"));

    assert_eq!(
        validate_timeout_ms(None, 15_000),
        Ok(Duration::from_millis(15_000))
    );
    assert_eq!(
        validate_timeout_ms(Some(500), 15_000),
        Err("invalid_timeout_ms")
    );
    assert_eq!(
        validate_timeout_ms(Some(60_000), 15_000),
        Err("invalid_timeout_ms")
    );
}

#[test]
fn open_status_and_screenshot_session_lifecycle() {
    let store = PreviewSessionStore::new();
    let backend = FakeBrowserBackend::ok();
    let now = Utc::now();

    let initial = respond_status_with_backend(None, &store, &backend);
    assert_eq!(initial.status, 200);
    assert_eq!(initial.header("connection"), Some("close"));
    let initial_json: serde_json::Value = serde_json::from_slice(&initial.body).unwrap();
    assert_eq!(initial_json["active"], false);
    assert_eq!(initial_json["browser_available"], true);
    assert_eq!(initial_json["browser_name"], "edge");

    let dir = std::env::temp_dir().join(format!(
        "fw_preview_shot_{}_{}",
        std::process::id(),
        Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let missing = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
    assert_eq!(missing.status, 400);

    let opened = respond_open(
        None,
        br#"{"url":"http://127.0.0.1:5173/","width":1440,"height":900}"#,
        &store,
        now,
    );
    assert_eq!(opened.status, 200);
    let opened_json: serde_json::Value = serde_json::from_slice(&opened.body).unwrap();
    assert_eq!(opened_json["active"], true);
    assert_eq!(opened_json["url"], "http://127.0.0.1:5173/");
    assert_eq!(opened_json["viewport"]["width"], 1440);
    assert_eq!(opened_json["viewport"]["height"], 900);

    let shot = respond_screenshot_with_backend(None, b"{}", &store, &dir, &backend, now);
    assert_eq!(shot.status, 200);
    let shot_json: serde_json::Value = serde_json::from_slice(&shot.body).unwrap();
    assert_eq!(shot_json["ok"], true);
    assert_eq!(shot_json["mime"], "image/png");
    let saved = PathBuf::from(shot_json["path"].as_str().unwrap());
    assert!(saved.is_file());
    assert!(
        shot_json["screenshot_url"]
            .as_str()
            .unwrap()
            .starts_with("file:///")
    );
    let _ = std::fs::remove_dir_all(&dir);

    let status = respond_status_with_backend(None, &store, &backend);
    let status_json: serde_json::Value = serde_json::from_slice(&status.body).unwrap();
    assert_eq!(status_json["active"], true);
    assert_eq!(status_json["url"], "http://127.0.0.1:5173/");
    assert_eq!(status_json["last_screenshot_path"], shot_json["path"]);
}

#[test]
fn builds_headless_screenshot_and_snapshot_args_cleanly() {
    let args = build_headless_screenshot_args(
        "http://127.0.0.1:5173/",
        1280,
        800,
        Path::new("/tmp/profile"),
        Path::new("/tmp/shot.png"),
    );
    assert!(args.iter().any(|a| a == "--headless=new"));
    assert!(args.iter().any(|a| a == "--window-size=1280,800"));
    assert!(args.iter().any(|a| a.starts_with("--screenshot=")));
    assert_eq!(
        args.last().map(String::as_str),
        Some("http://127.0.0.1:5173/")
    );

    let snap_chrome = build_headless_snapshot_args(
        "chrome",
        1280,
        800,
        Path::new("/tmp/snap-profile"),
        41234,
    );
    assert!(snap_chrome.iter().any(|a| a == "--headless=new"));
    assert!(snap_chrome.iter().any(|a| a == "--incognito"));
    assert!(snap_chrome.iter().any(|a| a == "--disable-background-networking"));
    assert!(snap_chrome.iter().any(|a| a == "--proxy-server=http://127.0.0.1:41234"));
    assert!(snap_chrome.iter().any(|a| a == "--proxy-bypass-list=<-loopback>"));
    assert!(
        snap_chrome
            .iter()
            .any(|a| a == "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1")
    );
    assert!(snap_chrome.iter().any(|a| a == "--disable-quic"));
    assert!(
        snap_chrome
            .iter()
            .any(|a| a == "--webrtc-ip-handling-policy=disable_non_proxied_udp")
    );
    assert!(
        snap_chrome
            .iter()
            .any(|a| a == "--force-webrtc-ip-handling-policy=disable_non_proxied_udp")
    );
    assert!(snap_chrome.iter().any(|a| a == "--remote-debugging-address=127.0.0.1"));
    assert!(snap_chrome.iter().any(|a| a == "--remote-debugging-port=0"));
    assert!(!snap_chrome.iter().any(|a| a == "--dump-dom"));
    assert_eq!(snap_chrome.last().map(String::as_str), Some("about:blank"));

    let snap_shell = build_headless_snapshot_args(
        "chrome-headless-shell",
        1280,
        800,
        Path::new("/tmp/snap-profile"),
        41234,
    );
    assert!(!snap_shell.iter().any(|a| a == "--headless=new"));
    assert!(snap_shell.iter().any(|a| a == "--incognito"));
    assert!(snap_shell.iter().any(|a| a == "--disable-background-networking"));
    assert!(
        snap_shell
            .iter()
            .any(|a| a == "--webrtc-ip-handling-policy=disable_non_proxied_udp")
    );
    assert!(snap_shell.iter().any(|a| a == "--remote-debugging-port=0"));
    assert!(snap_shell.iter().any(|a| a == "--proxy-server=http://127.0.0.1:41234"));
}

#[test]
fn html_extract_strips_scripts_styles_redacts_secrets_and_truncates() {
    let secret_tok = ["sk-", "ant-", "api03-AbCdEf1234567890XyZ"].concat();
    let pem = concat!(
        "-----BEGIN RSA PRIVATE ",
        "KEY-----\nMIIEowIBAAKCAQEAn\n-----END RSA PRIVATE ",
        "KEY-----"
    );
    let html = format!(
        "<!doctype html><html><head><title>  Orbis &amp; Docs  </title>\
         <style>body {{ color: red; }}</style></head>\
         <body><h1>Hello World</h1>\
         <script>const stolen = 'should not appear';</script>\
         <noscript>hidden</noscript><svg><text>svg-hidden</text></svg>\
         <p>Lead text with Authorization: Bearer topsecret999 and {secret_tok}.</p>\
         <p>Key block:\n{pem}\nAfter key.</p></body></html>"
    );

    let doc = extract_readable_content(html.as_bytes(), Some("text/html; charset=utf-8"), 16_000, false);
    assert_eq!(doc.title.as_deref(), Some("Orbis & Docs"));
    assert!(!doc.truncated);
    assert!(doc.text.contains("Hello World"));
    assert!(doc.text.contains("After key."));
    assert!(!doc.text.contains("color: red"));
    assert!(!doc.text.contains("should not appear"));
    assert!(!doc.text.contains("svg-hidden"));
    assert!(!doc.text.contains("topsecret999"));
    assert!(!doc.text.contains(&secret_tok));
    assert!(!doc.text.contains("MIIEowIBAAKCAQEAn"));
    assert!(doc.text.contains("<redacted>"));

    let clipped = extract_readable_content(html.as_bytes(), Some("text/html"), 20, false);
    assert!(clipped.truncated);
    assert_eq!(clipped.text.chars().count(), 20);
}

#[test]
fn fetch_url_blocks_ssrf_and_redirects_to_private_or_metadata_ips() {
    let http_host = |h: &str| format!("http://{h}");
    let transport = FakeFetchTransport::new(vec![
        (
            "https://public.example/redir-metadata",
            Ok(RawHttpResponse {
                status: 302,
                content_type: None,
                location: Some(http_host("169.254.169.254/latest/meta-data/")),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/redir-loopback",
            Ok(RawHttpResponse {
                status: 301,
                content_type: None,
                location: Some(http_host("127.0.0.1:8080/v1/health")),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/redir-rfc1918",
            Ok(RawHttpResponse {
                status: 307,
                content_type: None,
                location: Some(http_host("10.0.0.1/admin")),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/redir-link-local-v6",
            Ok(RawHttpResponse {
                status: 302,
                content_type: None,
                location: Some(http_host("[fe80::1]/")),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/binary",
            Ok(RawHttpResponse {
                status: 200,
                content_type: Some("image/png".into()),
                location: None,
                body: b"\x89PNG\r\n\x1a\n".to_vec(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/json",
            Ok(RawHttpResponse {
                status: 200,
                content_type: Some("application/json".into()),
                location: None,
                body: br#"{"repo":"orbis","stars":42}"#.to_vec(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/loop",
            Ok(RawHttpResponse {
                status: 302,
                content_type: None,
                location: Some("/loop".into()),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/start",
            Ok(RawHttpResponse {
                status: 302,
                content_type: None,
                location: Some("/final".into()),
                body: Vec::new(),
                body_truncated: false,
            }),
        ),
        (
            "https://public.example/final",
            Ok(RawHttpResponse {
                status: 200,
                content_type: Some("text/html; charset=utf-8".into()),
                location: None,
                body: b"<html><head><title>Final Page</title></head><body><p>Clean body</p></body></html>"
                    .to_vec(),
                body_truncated: false,
            }),
        ),
    ]);

    assert_eq!(
        fetch_public_url(
            "https://public.example/redir-metadata",
            16_000,
            Duration::from_secs(5),
            &transport
        ),
        Err(FetchError::Blocked(browser_url_policy::UrlBlock::Metadata))
    );
    assert_eq!(
        fetch_public_url(
            "https://public.example/redir-loopback",
            16_000,
            Duration::from_secs(5),
            &transport
        ),
        Err(FetchError::Blocked(
            browser_url_policy::UrlBlock::PrivateAddress
        ))
    );
    assert_eq!(
        fetch_public_url(
            "https://public.example/redir-rfc1918",
            16_000,
            Duration::from_secs(5),
            &transport
        ),
        Err(FetchError::Blocked(
            browser_url_policy::UrlBlock::PrivateAddress
        ))
    );
    assert_eq!(
        fetch_public_url(
            "https://public.example/redir-link-local-v6",
            16_000,
            Duration::from_secs(5),
            &transport
        ),
        Err(FetchError::Blocked(browser_url_policy::UrlBlock::LinkLocal))
    );

    let ok = respond_fetch_with_transport(
        None,
        br#"{"url":"https://public.example/start"}"#,
        &transport,
    );
    assert_eq!(ok.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["url"], "https://public.example/start");
    assert_eq!(body["final_url"], "https://public.example/final");
    assert_eq!(body["status"], 200);
    assert_eq!(body["title"], "Final Page");
    assert_eq!(body["text"], "Clean body");
    assert_eq!(body["truncated"], false);
    assert_eq!(body["untrusted_external_content"], true);
    assert!(body["content_notice"].as_str().unwrap().contains("Untrusted"));

    // Binary content types return 415; redirect loops return 502; JSON passes through cleanly.
    let bin = respond_fetch_with_transport(
        None,
        br#"{"url":"https://public.example/binary"}"#,
        &transport,
    );
    assert_eq!(bin.status, 415);

    let redir_loop = respond_fetch_with_transport(
        None,
        br#"{"url":"https://public.example/loop"}"#,
        &transport,
    );
    assert_eq!(redir_loop.status, 502);

    let json_resp = respond_fetch_with_transport(
        None,
        br#"{"url":"https://public.example/json"}"#,
        &transport,
    );
    assert_eq!(json_resp.status, 200);
    let json_body: serde_json::Value = serde_json::from_slice(&json_resp.body).unwrap();
    assert_eq!(json_body["text"], r#"{"repo":"orbis","stars":42}"#);
}

#[test]
fn preview_snapshot_validates_public_url_redacts_and_tags_untrusted_content() {
    let store = PreviewSessionStore::new();
    let tok = ["ghp_", "1234567890abcdefghij1234567890"].concat();
    let backend = FakeSnapshotBackend {
        result: Ok(SnapshotCapture {
            final_url: "https://x.com/orbis/status/42".into(),
            dom_html: format!(
                "<html><head><title>Post</title></head><body><article>Rendered tweet {tok}</article></body></html>"
            )
            .into_bytes(),
            truncated: false,
        }),
    };

    // Private/loopback/metadata/link-local URLs are refused before touching the backend.
    let http_host = |h: &str| format!("http://{h}");
    for (url, code) in [
        (http_host("127.0.0.1:8080/v1/health"), "preview_url_private_blocked"),
        (http_host("192.168.1.1/"), "preview_url_private_blocked"),
        (http_host("100.64.0.1/"), "preview_url_private_blocked"),
        (http_host("169.254.169.254/latest/meta-data/"), "preview_url_metadata_blocked"),
        (http_host("[fe80::1]/"), "preview_url_link_local_blocked"),
    ] {
        let resp = respond_snapshot_with_backend(
            None,
            &serde_json::to_vec(&json!({"url": url})).unwrap(),
            &store,
            &backend,
        );
        assert_eq!(resp.status, 400, "{url}");
        let body: serde_json::Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], code, "{url}");
    }

    let ok = respond_snapshot_with_backend(
        None,
        br#"{"url":"https://x.com/orbis/status/42","max_chars":512}"#,
        &store,
        &backend,
    );
    assert_eq!(ok.status, 200);
    let body: serde_json::Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["final_url"], "https://x.com/orbis/status/42");
    assert_eq!(body["title"], "Post");
    assert!(body["text"].as_str().unwrap().contains("Rendered tweet"));
    assert!(!body["text"].as_str().unwrap().contains(&tok));
    assert!(body["text"].as_str().unwrap().contains("<redacted>"));
    assert_eq!(body["untrusted_external_content"], true);
}
