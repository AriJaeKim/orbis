//! Deterministic loopback CDP WebSocket tests for `preview_routes::snapshot_cdp`.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::UrlBlock,
    preview_routes::{
        snapshot::{MAX_SNAPSHOT_DOM_BYTES, SnapshotError},
        snapshot_cdp::{ProxyErrorLookup, capture_via_cdp, parse_devtools_port},
        snapshot_proxy::{PROXY_ERROR_HEADER, ProxyErrorKind},
        snapshot_ws::ws_accept_key,
    },
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};
use url::Url;

struct MockProxyLookup {
    nonce: &'static str,
    connect_errors: HashMap<String, ProxyErrorKind>,
}

impl MockProxyLookup {
    fn new(nonce: &'static str) -> Self {
        Self { nonce, connect_errors: HashMap::new() }
    }

    fn with_connect_error(mut self, url: &str, kind: ProxyErrorKind) -> Self {
        self.connect_errors.insert(url.to_owned(), kind);
        self
    }
}

impl ProxyErrorLookup for MockProxyLookup {
    fn error_nonce(&self) -> &str { self.nonce }
    fn connect_error_for_url(&self, raw_url: &str) -> Option<ProxyErrorKind> {
        self.connect_errors.get(raw_url).copied()
    }
}

fn read_http_head(stream: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut tmp).unwrap();
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn send_ws_server_text(stream: &mut TcpStream, text: &str) {
    let payload = text.as_bytes();
    let mut frame = Vec::with_capacity(payload.len() + 10);
    frame.push(0x81);
    if payload.len() < 126 {
        frame.push(payload.len() as u8);
    } else if payload.len() <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    if let Err(err) = stream.write_all(&frame).and_then(|()| stream.flush()) {
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
            ),
            "unexpected mock CDP write error: {err}"
        );
    }
}

fn read_ws_client_text(stream: &mut TcpStream) -> Option<Value> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr).ok()?;
    let opcode = hdr[0] & 0x0f;
    let masked = (hdr[1] & 0x80) != 0;
    let len7 = (hdr[1] & 0x7f) as u64;
    let len = if len7 < 126 {
        len7 as usize
    } else if len7 == 126 {
        let mut ext = [0u8; 2];
        stream.read_exact(&mut ext).ok()?;
        u16::from_be_bytes(ext) as usize
    } else {
        let mut ext = [0u8; 8];
        stream.read_exact(&mut ext).ok()?;
        u64::from_be_bytes(ext) as usize
    };
    let mut mask = [0u8; 4];
    if masked {
        stream.read_exact(&mut mask).ok()?;
    }
    let mut data = vec![0u8; len];
    if len > 0 {
        stream.read_exact(&mut data).ok()?;
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
    }
    if opcode == 0x8 {
        return None;
    }
    serde_json::from_slice(&data).ok()
}

#[derive(Default)]
struct MockCdpScenario {
    browser_context_id: Option<&'static str>,
    deny_downloads_error: bool,
    nav_events: Vec<Value>,
    nav_error_text: Option<&'static str>,
    final_frame_url: &'static str,
    unreachable_url: Option<&'static str>,
    eval_href: &'static str,
    eval_html: String,
    eval_truncated: bool,
}

fn spawn_mock_cdp_server(scenario: MockCdpScenario) -> (u16, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap();
    let cdp_port = port.port();
    let handle = thread::spawn(move || {
        // 1. Handle /json/list (include a background_page before the real page target).
        let (mut http_sock, _) = listener.accept().unwrap();
        let req = read_http_head(&mut http_sock);
        assert!(req.starts_with("GET /json/list HTTP/1.1"), "{req}");
        let mut page_target = json!({
            "id": "PAGE1",
            "type": "page",
            "url": "about:blank",
            "webSocketDebuggerUrl": format!("ws://127.0.0.1:{cdp_port}/devtools/page/PAGE1")
        });
        if let Some(ctx_id) = scenario.browser_context_id {
            page_target["browserContextId"] = json!(ctx_id);
        }
        let targets = json!([
            {
                "id": "BG1",
                "type": "background_page",
                "url": "chrome-extension://abc/bg.html",
                "webSocketDebuggerUrl": format!("ws://127.0.0.1:{cdp_port}/devtools/page/BG1")
            },
            page_target
        ])
        .to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            targets.len(),
            targets
        );
        http_sock.write_all(resp.as_bytes()).unwrap();
        drop(http_sock);

        // 2. Handle WebSocket upgrade + CDP session.
        let (mut ws, _) = listener.accept().unwrap();
        let ws_req = read_http_head(&mut ws);
        assert!(ws_req.starts_with("GET /devtools/page/PAGE1 HTTP/1.1"), "{ws_req}");
        let key = ws_req
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.eq_ignore_ascii_case("sec-websocket-key")
                    .then(|| v.trim().to_owned())
            })
            .expect("Sec-WebSocket-Key");
        let accept = ws_accept_key(&key);
        let upgrade_resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        ws.write_all(upgrade_resp.as_bytes()).unwrap();

        let mut navigated = false;
        let mut cmds = Vec::new();
        while let Some(msg) = read_ws_client_text(&mut ws) {
            cmds.push(msg.clone());
            let id = msg["id"].as_u64().unwrap();
            let method = msg["method"].as_str().unwrap();
            match method {
                "Page.enable" | "Network.enable" | "Page.handleJavaScriptDialog" => {
                    send_ws_server_text(&mut ws, &json!({"id": id, "result": {}}).to_string());
                }
                "Browser.setDownloadBehavior" => {
                    let reply = if scenario.deny_downloads_error {
                        json!({"id": id, "error": {"code": -32000, "message": "download deny failed"}})
                    } else {
                        json!({"id": id, "result": {}})
                    };
                    send_ws_server_text(&mut ws, &reply.to_string());
                }
                "Page.getFrameTree" => {
                    let frame = if !navigated {
                        json!({"id": "FRAME_MAIN", "url": "about:blank"})
                    } else if let Some(unreach) = scenario.unreachable_url {
                        json!({
                            "id": "FRAME_MAIN",
                            "url": scenario.final_frame_url,
                            "unreachableUrl": unreach
                        })
                    } else {
                        json!({"id": "FRAME_MAIN", "url": scenario.final_frame_url})
                    };
                    send_ws_server_text(
                        &mut ws,
                        &json!({"id": id, "result": {"frameTree": {"frame": frame}}}).to_string(),
                    );
                }
                "Page.navigate" => {
                    navigated = true;
                    let mut result = json!({"frameId": "FRAME_MAIN", "loaderId": "L1"});
                    if let Some(et) = scenario.nav_error_text {
                        result["errorText"] = json!(et);
                    }
                    for ev in &scenario.nav_events {
                        send_ws_server_text(&mut ws, &ev.to_string());
                    }
                    send_ws_server_text(&mut ws, &json!({"id": id, "result": result}).to_string());
                    if scenario.nav_error_text.is_none() {
                        send_ws_server_text(
                            &mut ws,
                            &json!({"method": "Page.loadEventFired", "params": {"timestamp": 1.0}})
                                .to_string(),
                        );
                    }
                }
                "Runtime.evaluate" => {
                    send_ws_server_text(
                        &mut ws,
                        &json!({
                            "id": id,
                            "result": {
                                "result": {
                                    "type": "object",
                                    "value": {
                                        "href": scenario.eval_href,
                                        "html": scenario.eval_html,
                                        "truncated": scenario.eval_truncated
                                    }
                                }
                            }
                        })
                        .to_string(),
                    );
                }
                _ => break,
            }
        }
        cmds
    });
    (cdp_port, handle)
}

#[test]
fn cdp_sha1_rfc6455_vector_and_devtools_stderr_parser() {
    assert_eq!(
        ws_accept_key("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert_eq!(
        parse_devtools_port(
            "DevTools listening on ws://127.0.0.1:50192/devtools/browser/89307237-277c"
        ),
        Some(50192)
    );
    assert_eq!(parse_devtools_port("DevTools listening on ws://127.0.0.1:0/"), None);
    assert_eq!(parse_devtools_port("unrelated log line"), None);
}

#[test]
fn cdp_captures_exact_redirected_final_url_and_ignores_subresource_or_spoofed_errors() {
    let proxy = MockProxyLookup::new("nonce123");
    let (port, server) = spawn_mock_cdp_server(MockCdpScenario {
        nav_events: vec![
            json!({
                "method": "Network.requestWillBeSent",
                "params": {
                    "requestId": "req-main",
                    "frameId": "FRAME_MAIN",
                    "type": "Document",
                    "request": {"url": "https://public.example/start"}
                }
            }),
            // Blocked subresource (type=Image) must NOT fail the snapshot.
            json!({
                "method": "Network.responseReceived",
                "params": {
                    "requestId": "req-img",
                    "frameId": "FRAME_MAIN",
                    "type": "Image",
                    "response": {
                        "status": 403,
                        "headers": { PROXY_ERROR_HEADER: "nonce123:blocked_private" }
                    }
                }
            }),
            // Spoofed upstream header with wrong nonce on main document must be ignored.
            json!({
                "method": "Network.responseReceived",
                "params": {
                    "requestId": "req-main",
                    "frameId": "FRAME_MAIN",
                    "type": "Document",
                    "response": {
                        "status": 200,
                        "headers": { PROXY_ERROR_HEADER: "wrong-nonce:timeout" }
                    }
                }
            }),
        ],
        final_frame_url: "https://other.example/final?ref=1",
        eval_href: "https://other.example/final?ref=1",
        eval_html: "<html><head><title>Final</title></head><body>Hi</body></html>".into(),
        ..Default::default()
    });

    let target = Url::parse("https://public.example/start").unwrap();
    let cap = capture_via_cdp(port, &target, &proxy, Instant::now() + Duration::from_secs(5))
        .expect("capture succeeds");
    server.join().unwrap();

    assert_eq!(cap.final_url, "https://other.example/final?ref=1");
    assert_eq!(
        String::from_utf8(cap.dom_html).unwrap(),
        "<html><head><title>Final</title></head><body>Hi</body></html>"
    );
    assert!(!cap.truncated);
}

#[test]
fn cdp_maps_proxy_timeout_proxy_403_tunnel_block_redirects_and_chrome_error() {
    // 1. Plain HTTP main-frame 504 with X-Orbis-Proxy-Error: <nonce>:timeout -> SnapshotError::Timeout
    let proxy = MockProxyLookup::new("n1");
    let (p1, s1) = spawn_mock_cdp_server(MockCdpScenario {
        nav_events: vec![
            json!({
                "method": "Network.requestWillBeSent",
                "params": {
                    "requestId": "r1",
                    "frameId": "FRAME_MAIN",
                    "type": "Document",
                    "request": {"url": "http://slow.example/"}
                }
            }),
            json!({
                "method": "Network.responseReceived",
                "params": {
                    "requestId": "r1",
                    "frameId": "FRAME_MAIN",
                    "type": "Document",
                    "response": {
                        "status": 504,
                        "headers": { "x-orbis-proxy-error": "n1:timeout" }
                    }
                }
            }),
        ],
        final_frame_url: "http://slow.example/",
        eval_href: "http://slow.example/",
        eval_html: "<html><body>proxy_timeout</body></html>".into(),
        ..Default::default()
    });
    let err1 = capture_via_cdp(p1, &Url::parse("http://slow.example/").unwrap(), &proxy, Instant::now() + Duration::from_secs(5)).unwrap_err();
    s1.join().unwrap();
    assert_eq!(err1, SnapshotError::Timeout);

    // 2. HTTPS redirect to blocked host via CONNECT -> ERR_TUNNEL_CONNECTION_FAILED -> Blocked(PrivateAddress)
    let proxy2 = MockProxyLookup::new("n2").with_connect_error(
        "https://rebind.example/secret",
        ProxyErrorKind::Blocked(UrlBlock::PrivateAddress),
    );
    let (p2, s2) = spawn_mock_cdp_server(MockCdpScenario {
        nav_events: vec![json!({
            "method": "Network.requestWillBeSent",
            "params": {
                "requestId": "r2",
                "frameId": "FRAME_MAIN",
                "type": "Document",
                "request": {"url": "https://rebind.example/secret"}
            }
        })],
        nav_error_text: Some("net::ERR_TUNNEL_CONNECTION_FAILED"),
        final_frame_url: "chrome-error://chromewebdata/",
        unreachable_url: Some("https://rebind.example/secret"),
        eval_href: "chrome-error://chromewebdata/",
        ..Default::default()
    });
    let err2 = capture_via_cdp(p2, &Url::parse("https://public.example/go").unwrap(), &proxy2, Instant::now() + Duration::from_secs(5)).unwrap_err();
    s2.join().unwrap();
    assert_eq!(err2, SnapshotError::Blocked(UrlBlock::PrivateAddress));

    // 3. ERR_TOO_MANY_REDIRECTS -> SnapshotError::TooManyRedirects
    let (p3, s3) = spawn_mock_cdp_server(MockCdpScenario {
        nav_error_text: Some("net::ERR_TOO_MANY_REDIRECTS"),
        final_frame_url: "chrome-error://chromewebdata/",
        unreachable_url: Some("https://loop.example/"),
        eval_href: "chrome-error://chromewebdata/",
        ..Default::default()
    });
    let err3 = capture_via_cdp(p3, &Url::parse("https://loop.example/").unwrap(), &proxy, Instant::now() + Duration::from_secs(5)).unwrap_err();
    s3.join().unwrap();
    assert_eq!(err3, SnapshotError::TooManyRedirects);

    // 4. chrome-error:// without nav errorText still fails closed as CaptureFailed.
    let (p4, s4) = spawn_mock_cdp_server(MockCdpScenario {
        final_frame_url: "chrome-error://chromewebdata/",
        eval_href: "chrome-error://chromewebdata/",
        eval_html: "<html><body>This site can't be reached</body></html>".into(),
        ..Default::default()
    });
    let err4 = capture_via_cdp(p4, &Url::parse("https://down.example/").unwrap(), &proxy, Instant::now() + Duration::from_secs(5)).unwrap_err();
    s4.join().unwrap();
    assert_eq!(err4, SnapshotError::CaptureFailed);
}

#[test]
fn cdp_bounds_oversized_dom_to_2_mib() {
    let proxy = MockProxyLookup::new("n-big");
    let big_html = format!("<html><body>{}</body></html>", "a".repeat(MAX_SNAPSHOT_DOM_BYTES + 128));
    let (port, server) = spawn_mock_cdp_server(MockCdpScenario {
        final_frame_url: "https://big.example/",
        eval_href: "https://big.example/",
        eval_html: big_html,
        ..Default::default()
    });
    let cap = capture_via_cdp(
        port,
        &Url::parse("https://big.example/").unwrap(),
        &proxy,
        Instant::now() + Duration::from_secs(5),
    )
    .expect("oversized DOM should truncate cleanly");
    server.join().unwrap();
    assert_eq!(cap.dom_html.len(), MAX_SNAPSHOT_DOM_BYTES);
    assert!(cap.truncated);
}

#[test]
fn cdp_denies_downloads_before_navigate_and_fails_closed_on_error() {
    let proxy = MockProxyLookup::new("n-dl");
    let (p1, s1) = spawn_mock_cdp_server(MockCdpScenario {
        browser_context_id: Some("CTX-INC-1"),
        final_frame_url: "https://safe.example/",
        eval_href: "https://safe.example/",
        eval_html: "<html><body>ok</body></html>".into(),
        ..Default::default()
    });
    capture_via_cdp(p1, &Url::parse("https://safe.example/").unwrap(), &proxy, Instant::now() + Duration::from_secs(5))
        .expect("capture succeeds when download deny acknowledged");
    let cmds1 = s1.join().unwrap();
    let dl_idx = cmds1.iter().position(|c| c["method"] == "Browser.setDownloadBehavior").expect("download deny sent");
    let nav_idx = cmds1.iter().position(|c| c["method"] == "Page.navigate").expect("navigate sent");
    assert!(dl_idx < nav_idx, "download deny must precede navigate");
    assert_eq!(cmds1[dl_idx]["params"]["behavior"], "deny");
    assert_eq!(cmds1[dl_idx]["params"]["browserContextId"], "CTX-INC-1");

    let (p2, s2) = spawn_mock_cdp_server(MockCdpScenario {
        deny_downloads_error: true,
        final_frame_url: "https://safe.example/",
        eval_href: "https://safe.example/",
        eval_html: "<html><body>ok</body></html>".into(),
        ..Default::default()
    });
    let err = capture_via_cdp(p2, &Url::parse("https://safe.example/").unwrap(), &proxy, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    let cmds2 = s2.join().unwrap();
    assert_eq!(err, SnapshotError::CaptureFailed);
    assert!(!cmds2.iter().any(|c| c["method"] == "Page.navigate"), "must not navigate when download deny fails");
}
