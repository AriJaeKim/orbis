//! Hardening regression tests for `snapshot_proxy`, `html_extract`, and `fetch`.
#![forbid(unsafe_code)]

use crate::{
    browser_url_policy::{UrlBlock, parse_public_url},
    preview_routes::{
        fetch::{DeadlineTcpStream, FetchError, read_http_response},
        html_extract::{extract_html_title_and_text, extract_readable_content, redact_extracted_text},
        snapshot_proxy::{ProxyResolveError, ProxyTargetResolver, SnapshotProxy},
    },
};
use std::{
    io::{Cursor, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use url::Url;

fn send_raw_proxy_request(port: u16, request: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

struct MockPublicRedirectResolver {
    allowed_host: &'static str,
    mock_upstream: SocketAddr,
}

impl ProxyTargetResolver for MockPublicRedirectResolver {
    fn resolve_url(
        &self,
        raw_url: &str,
        _deadline: Instant,
    ) -> Result<(Url, Vec<SocketAddr>), ProxyResolveError> {
        let url = parse_public_url(raw_url).map_err(ProxyResolveError::Blocked)?;
        if url.host_str() == Some(self.allowed_host) {
            return Ok((url, vec![self.mock_upstream]));
        }
        Err(ProxyResolveError::DnsFailed)
    }
}

#[test]
fn snapshot_proxy_blocks_loopback_mapped_v6_metadata_cgnat_and_connect() {
    let get_http = |host: &str, path: &str| {
        format!("GET http://{host}{path} HTTP/1.1\r\nHost: {host}\r\n\r\n")
    };
    let cases: Vec<(String, &str, UrlBlock)> = vec![
        (
            get_http("127.0.0.1:39180", "/v1/health"),
            "preview_url_private_blocked",
            UrlBlock::PrivateAddress,
        ),
        (
            get_http("[::ffff:127.0.0.1]", "/"),
            "preview_url_private_blocked",
            UrlBlock::PrivateAddress,
        ),
        (
            get_http("169.254.169.254", "/latest/meta-data/"),
            "preview_url_metadata_blocked",
            UrlBlock::Metadata,
        ),
        (
            get_http("100.64.0.1", "/"),
            "preview_url_private_blocked",
            UrlBlock::PrivateAddress,
        ),
        (
            "CONNECT 127.0.0.1:39180 HTTP/1.1\r\nHost: 127.0.0.1:39180\r\n\r\n".to_owned(),
            "preview_url_private_blocked",
            UrlBlock::PrivateAddress,
        ),
        (
            "CONNECT [::ffff:127.0.0.1]:443 HTTP/1.1\r\nHost: [::ffff:127.0.0.1]:443\r\n\r\n"
                .to_owned(),
            "preview_url_private_blocked",
            UrlBlock::PrivateAddress,
        ),
    ];

    for (req, expected_code, expected_block) in &cases {
        let proxy = SnapshotProxy::start(Instant::now() + Duration::from_secs(5)).unwrap();
        let resp = send_raw_proxy_request(proxy.port(), req);
        let summary = proxy.shutdown();
        assert!(
            resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "expected 403 for {req:?}, got {resp:?}"
        );
        assert!(
            resp.contains(expected_code),
            "expected {expected_code} for {req:?}, got {resp:?}"
        );
        assert_eq!(summary.blocked_navigation, Some(*expected_block), "{req:?}");
    }
}

#[test]
fn snapshot_proxy_blocks_http_302_redirect_to_loopback() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut sock, _) = upstream.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf);
        let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:39180/v1/health\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let _ = sock.write_all(resp.as_bytes());
    });

    let resolver = Arc::new(MockPublicRedirectResolver {
        allowed_host: "evil-redirect.example",
        mock_upstream: upstream_addr,
    });
    let proxy =
        SnapshotProxy::start_with_resolver(Instant::now() + Duration::from_secs(5), resolver)
            .unwrap();
    let resp = send_raw_proxy_request(
        proxy.port(),
        "GET http://evil-redirect.example/go HTTP/1.1\r\nHost: evil-redirect.example\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n\r\n",
    );
    let summary = proxy.shutdown();
    server.join().unwrap();

    assert!(resp.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{resp:?}");
    assert!(resp.contains("preview_url_private_blocked"), "{resp:?}");
    assert_eq!(summary.blocked_navigation, Some(UrlBlock::PrivateAddress));
}

#[test]
fn snapshot_proxy_tracks_public_final_url_and_blocks_subresource_without_failing_navigation() {
    let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
    let upstream_addr = upstream.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (mut sock, _) = upstream.accept().unwrap();
        let mut buf = [0u8; 1024];
        let _ = sock.read(&mut buf);
        let body = "<html><title>Public</title><body>ok</body></html>";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = sock.write_all(resp.as_bytes());
    });

    let resolver = Arc::new(MockPublicRedirectResolver {
        allowed_host: "docs.example",
        mock_upstream: upstream_addr,
    });
    let proxy =
        SnapshotProxy::start_with_resolver(Instant::now() + Duration::from_secs(5), resolver)
            .unwrap();

    // Legitimate top-level navigation succeeds and updates last_public_url.
    let ok_resp = send_raw_proxy_request(
        proxy.port(),
        "GET http://docs.example/guide HTTP/1.1\r\nHost: docs.example\r\nSec-Fetch-Mode: navigate\r\nSec-Fetch-Dest: document\r\n\r\n",
    );
    assert!(ok_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{ok_resp:?}");

    // Blocked image subresource still returns 403 but does not poison blocked_navigation.
    let sub_resp = send_raw_proxy_request(
        proxy.port(),
        "GET http://127.0.0.1:39180/pixel.png HTTP/1.1\r\nHost: 127.0.0.1:39180\r\nSec-Fetch-Mode: no-cors\r\nSec-Fetch-Dest: image\r\n\r\n",
    );
    assert!(
        sub_resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
        "{sub_resp:?}"
    );

    let summary = proxy.shutdown();
    server.join().unwrap();
    assert_eq!(summary.blocked_navigation, None);
    assert_eq!(
        summary.last_public_url.as_deref(),
        Some("http://docs.example/guide")
    );
}

#[test]
fn html_extract_preserves_benign_lines_and_handles_omitted_head_body_and_svg_title() {
    let tok = ["sk-", "ant-", "api03-AbCdEf1234567890XyZ"].concat();
    let sample = format!(
        "RUST_LOG=debug\nCI=true\n{{\"service\":\"orbis\",\"ok\":true}}\nhttps://news.example/sk-hynix-to-build-new-fab\nsecret={tok}"
    );
    let redacted = redact_extracted_text(&sample);
    assert!(redacted.contains("RUST_LOG=debug"), "{redacted}");
    assert!(redacted.contains("CI=true"), "{redacted}");
    assert!(
        redacted.contains(r#"{"service":"orbis","ok":true}"#),
        "{redacted}"
    );
    assert!(
        redacted.contains("https://news.example/sk-hynix-to-build-new-fab"),
        "{redacted}"
    );
    assert!(!redacted.contains(&tok), "{redacted}");
    assert!(redacted.contains("<redacted>"), "{redacted}");

    // HTML5 omitted </head> and <body> must still extract body flow content.
    let omitted = "<!doctype html><head><title>Short Doc</title><meta charset=\"utf-8\"><h1>Headline</h1><p>Paragraph text.</p>";
    let (title, text) = extract_html_title_and_text(omitted);
    assert_eq!(title.as_deref(), Some("Short Doc"));
    assert!(text.contains("Headline"), "{text}");
    assert!(text.contains("Paragraph text."), "{text}");

    // <svg><title> must not hijack the document <title>.
    let svg_html = "<!doctype html><html><body><svg><title>Icon</title></svg><title>Real Page</title><p>Content</p></body></html>";
    let doc = extract_readable_content(svg_html.as_bytes(), Some("text/html"), 4096, false);
    assert_eq!(doc.title.as_deref(), Some("Real Page"));
    assert_eq!(doc.text, "Content");
}

#[test]
fn fetch_incremental_chunked_stops_at_zero_chunk_rejects_malformed_and_handles_128_headers_and_short_cl()
{
    // 1. Live socket stays open after 0\r\n + trailer terminator; reader must stop immediately.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::sync_channel(1);
    let server = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let payload = "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nHello\r\n6\r\n world\r\n0\r\nX-Trailer: ok\r\n\r\n";
        sock.write_all(payload.as_bytes()).unwrap();
        sock.flush().unwrap();
        // Hold socket open until the client proves it returned without waiting for EOF.
        let _ = done_rx.recv_timeout(Duration::from_secs(3));
    });
    let raw_stream = TcpStream::connect(addr).unwrap();
    let mut wrapped = DeadlineTcpStream::new(raw_stream, Instant::now() + Duration::from_secs(2));
    let started = Instant::now();
    let resp = read_http_response(&mut wrapped, Instant::now() + Duration::from_secs(2), true)
        .expect("chunked response must finish without peer EOF");
    assert!(started.elapsed() < Duration::from_millis(1200));
    assert_eq!(resp.body, b"Hello world");
    assert!(!resp.body_truncated);
    let _ = done_tx.send(());
    server.join().unwrap();

    // 2. Malformed chunk header returns FetchError::InvalidResponse.
    let mut bad_chunked = Cursor::new(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\nNOTHEX\r\nhello\r\n0\r\n\r\n"
            .as_slice(),
    );
    assert_eq!(
        read_http_response(&mut bad_chunked, Instant::now() + Duration::from_secs(2), true)
            .unwrap_err(),
        FetchError::InvalidResponse
    );

    // 3. Up to 128 headers parse cleanly (above previous 64-header limit).
    let mut many_headers = String::from("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n");
    for i in 0..95 {
        many_headers.push_str(&format!("X-H-{i}: v{i}\r\n"));
    }
    many_headers.push_str("Content-Length: 2\r\n\r\nok");
    let mut cursor = Cursor::new(many_headers.into_bytes());
    let parsed = read_http_response(&mut cursor, Instant::now() + Duration::from_secs(2), true)
        .expect("97 headers must parse within 128-header cap");
    assert_eq!(parsed.body, b"ok");
    assert!(!parsed.body_truncated);

    // 4. Premature EOF before Content-Length marks body_truncated = true.
    let mut short_cl = Cursor::new(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 20\r\n\r\nshort".as_slice(),
    );
    let short_resp =
        read_http_response(&mut short_cl, Instant::now() + Duration::from_secs(2), true).unwrap();
    assert_eq!(short_resp.body, b"short");
    assert!(short_resp.body_truncated);
}
