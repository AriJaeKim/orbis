use fw_daemon::{
    http::BearerToken,
    phone_pwa::{
        ATTACHMENTS_PATH, AttachmentStore, BindError, MANIFEST_PATH, PhonePwaConfig,
        PhonePwaServer, validate_peer_addr, validate_remote_bind, validate_remote_bind_addr,
    },
    runtime::{Options, PhonePwaRuntimeConfig, run_with_options},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const TEST_TOKEN: &str = "abcdef0123456789abcdef0123456789";

struct TempDir(PathBuf);
impl TempDir {
    fn new(prefix: &str) -> Self {
        let mut raw = [0u8; 16];
        getrandom::fill(&mut raw).unwrap();
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).unwrap();
        let dir = base.join(format!("{prefix}-{}", hex::encode(raw)));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn phone_settings_fallback_only_mounts_when_general_lacks_the_builtin_card() {
    use fw_daemon::web_host_routes::{WebHostConfig, respond_web_ui_index};

    let dir = TempDir::new("phone-settings");
    let index = dir.0.join("index.html");
    let builtin = r#"<div id="fwPhoneSettingsGroup">Phone Settings</div>"#;
    for (content, expected) in [
        (builtin, builtin),
        ("", include_str!("../src/phone_settings.html")),
    ] {
        let general = |body: &str| format!(r#"<div id="settingsPageGeneral">{body}</div>"#);
        fs::write(&index, general(content)).unwrap();
        let config = WebHostConfig::new().with_web_ui_index_path(&index);
        let response = respond_web_ui_index(None, Some(&config));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, general(expected).as_bytes());
    }
}

struct RunningServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl RunningServer {
    fn start(store: AttachmentStore, config: PhonePwaConfig) -> Self {
        let token = BearerToken::new(TEST_TOKEN).unwrap();
        let server = PhonePwaServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            config,
            token,
            store,
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                if !server.serve_one().unwrap() {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

struct RawHttpResponse {
    status_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RawHttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

fn send_raw(addr: SocketAddr, bytes: &[u8]) -> RawHttpResponse {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream.write_all(bytes).unwrap();
    let mut out = Vec::new();
    stream.read_to_end(&mut out).unwrap();
    parse_response(&out)
}

fn parse_response(raw: &[u8]) -> RawHttpResponse {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .expect("valid HTTP response head");
    let head = std::str::from_utf8(&raw[..sep]).unwrap();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap().to_owned();
    let headers = lines
        .map(|line| {
            let (k, v) = line.split_once(": ").unwrap();
            (k.to_owned(), v.to_owned())
        })
        .collect();
    RawHttpResponse {
        status_line,
        headers,
        body: raw[sep + 4..].to_vec(),
    }
}

fn create_dir_redirect(link: &Path, target: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("cmd")
            .creation_flags(0x08000000)
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "mklink /J failed: {status}");
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
    }
}

fn remove_dir_redirect(link: &Path) {
    #[cfg(windows)]
    let _ = fs::remove_dir(link);
    #[cfg(unix)]
    let _ = fs::remove_file(link);
}

#[test]
fn http_manifest_requires_auth_and_serves_valid_phone_pwa_manifest() {
    let root = TempDir::new("fw-pwa-it-manifest");
    let store = AttachmentStore::new(root.0.join("attachments"), 4096).unwrap();
    let srv = RunningServer::start(store, PhonePwaConfig::default());

    // Missing auth -> 401 with Bearer challenge.
    let unauth = send_raw(
        srv.addr,
        format!("GET {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
    );
    assert_eq!(unauth.status_line, "HTTP/1.1 401 Unauthorized");
    assert_eq!(unauth.header("www-authenticate"), Some("Bearer"));
    assert_eq!(unauth.header("x-content-type-options"), Some("nosniff"));

    // Authenticated GET -> 200 with valid phone-first PWA manifest.
    let ok = send_raw(
        srv.addr,
        format!(
            "GET {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(ok.status_line, "HTTP/1.1 200 OK");
    assert_eq!(
        ok.header("content-type"),
        Some("application/manifest+json; charset=utf-8")
    );
    assert_eq!(ok.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(ok.header("cache-control"), Some("no-store"));

    let manifest: Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(manifest["name"], "Fleet Watch");
    assert_eq!(manifest["display"], "standalone");
    assert_eq!(manifest["theme_color"], "#07080A");
    assert_eq!(manifest["background_color"], "#07080A");
    assert_eq!(manifest["start_url"], "/app/");
    let text = String::from_utf8(ok.body).unwrap();
    assert!(!text.contains("C:") && !text.contains("/Users/") && !text.contains(TEST_TOKEN));
}

#[test]
fn http_attachment_post_and_get_round_trip_including_chunked_writes() {
    let root = TempDir::new("fw-pwa-it-attachments");
    let store = AttachmentStore::new(root.0.join("attachments"), 8192).unwrap();
    let srv = RunningServer::start(store, PhonePwaConfig::default());

    let payload = b"binary-\x00\x01\x02-fleet-watch-attachment-payload";
    let expected_sha = hex::encode(Sha256::digest(payload));

    // Send POST across two separate TCP writes (headers first, then delayed body) to verify
    // bounded body framing works cleanly without hanging or truncating.
    let mut stream = TcpStream::connect(srv.addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let header_bytes = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nX-Attachment-Id: build_log-01\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    );
    stream.write_all(header_bytes.as_bytes()).unwrap();
    thread::sleep(Duration::from_millis(20));
    stream.write_all(payload).unwrap();
    let mut raw_post = Vec::new();
    stream.read_to_end(&mut raw_post).unwrap();
    let post = parse_response(&raw_post);

    assert_eq!(post.status_line, "HTTP/1.1 201 Created");
    assert_eq!(
        post.header("location"),
        Some("/v1/attachments/build_log-01")
    );
    let receipt: Value = serde_json::from_slice(&post.body).unwrap();
    assert_eq!(receipt["attachment"]["id"], "build_log-01");
    assert_eq!(receipt["attachment"]["size_bytes"], payload.len());
    assert_eq!(receipt["attachment"]["sha256"], expected_sha);

    // Download over HTTP and check exact payload + security headers.
    let get = send_raw(
        srv.addr,
        format!(
            "GET /v1/attachments/build_log-01 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(get.status_line, "HTTP/1.1 200 OK");
    assert_eq!(get.body, payload);
    assert_eq!(
        get.header("content-disposition"),
        Some("attachment; filename=\"build_log-01\"")
    );
    assert_eq!(get.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(get.header("content-type"), Some("application/octet-stream"));
    assert_eq!(
        get.header("x-attachment-sha256"),
        Some(expected_sha.as_str())
    );

    // HEAD returns identical Content-Length and empty body.
    let head = send_raw(
        srv.addr,
        format!(
            "HEAD /v1/attachments/build_log-01 HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(head.status_line, "HTTP/1.1 200 OK");
    assert!(head.body.is_empty());
    assert_eq!(
        head.header("content-length"),
        Some(payload.len().to_string().as_str())
    );
}

#[test]
fn http_attachment_larger_than_header_buffer_round_trips_cleanly() {
    let root = TempDir::new("fw-pwa-it-large");
    let store = AttachmentStore::new(root.0.join("attachments"), 32 * 1024).unwrap();
    let srv = RunningServer::start(store, PhonePwaConfig::default());

    // 12 KiB exceeds MAX_REQUEST_BYTES (8 KiB) to exercise multi-phase bounded reading.
    let payload: Vec<u8> = (0..(12 * 1024)).map(|i| (i % 251) as u8).collect();
    let expected_sha = hex::encode(Sha256::digest(&payload));

    let mut req = format!(
        "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    req.extend_from_slice(&payload);

    let post = send_raw(srv.addr, &req);
    assert_eq!(post.status_line, "HTTP/1.1 201 Created");
    let receipt: Value = serde_json::from_slice(&post.body).unwrap();
    let download_path = receipt["attachment"]["download_path"].as_str().unwrap();
    assert_eq!(receipt["attachment"]["size_bytes"], payload.len());
    assert_eq!(receipt["attachment"]["sha256"], expected_sha);

    let get = send_raw(
        srv.addr,
        format!(
            "GET {download_path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(get.status_line, "HTTP/1.1 200 OK");
    assert_eq!(get.body, payload);
    assert_eq!(
        get.header("x-attachment-sha256"),
        Some(expected_sha.as_str())
    );
}

#[test]
fn http_rejects_traversal_symlink_escape_missing_auth_and_oversized_upload() {
    let root = TempDir::new("fw-pwa-it-security");
    let attachments_dir = root.0.join("attachments");
    let outside_dir = root.0.join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let outside_file = outside_dir.join("secret.txt");
    fs::write(&outside_file, b"DO_NOT_LEAK").unwrap();

    let store = AttachmentStore::new(&attachments_dir, 128).unwrap();
    let srv = RunningServer::start(store, PhonePwaConfig::default());

    // Plant an NTFS junction (Windows) or symlink (Unix) inside attachments root.
    let escape_link = attachments_dir.join("escaped_target");
    create_dir_redirect(&escape_link, &outside_dir);

    // 1. Unauthenticated POST with body is rejected immediately with 401 and writes nothing.
    let unauth_post = send_raw(
        srv.addr,
        format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Attachment-Id: nope\r\nContent-Length: 4\r\n\r\ntest"
        )
        .as_bytes(),
    );
    assert_eq!(unauth_post.status_line, "HTTP/1.1 401 Unauthorized");
    assert!(!attachments_dir.join("nope").exists());

    // 2. Path traversal attempts are rejected with 400.
    for path in [
        "/v1/attachments/..",
        "/v1/attachments/../outside/secret.txt",
        "/v1/attachments/%2e%2e%2fsecret",
        "/v1/attachments/bad.ext",
    ] {
        let resp = send_raw(
            srv.addr,
            format!(
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
            )
            .as_bytes(),
        );
        assert_eq!(resp.status_line, "HTTP/1.1 400 Bad Request", "{path}");
    }

    // 3. Symlink/junction escape under a valid ID is blocked with 403.
    let escape_resp = send_raw(
        srv.addr,
        format!(
            "GET /v1/attachments/escaped_target HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(escape_resp.status_line, "HTTP/1.1 403 Forbidden");
    assert!(!String::from_utf8_lossy(&escape_resp.body).contains("DO_NOT_LEAK"));

    // 4. Oversized Content-Length is rejected immediately with 413 without buffering payload.
    let big_resp = send_raw(
        srv.addr,
        format!(
            "POST {ATTACHMENTS_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TEST_TOKEN}\r\nContent-Length: 9999999\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(big_resp.status_line, "HTTP/1.1 413 Content Too Large");

    remove_dir_redirect(&escape_link);
}

#[test]
fn bind_address_and_peer_safety_integration_checks() {
    let pinned = IpAddr::V4(Ipv4Addr::new(100, 64, 12, 34));
    let other_cgnat = IpAddr::V4(Ipv4Addr::new(100, 64, 12, 35));

    assert_eq!(
        validate_remote_bind_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 7777)), false, None),
        Ok(())
    );
    assert_eq!(
        validate_remote_bind_addr(SocketAddr::from((Ipv6Addr::LOCALHOST, 7777)), false, None),
        Ok(())
    );
    assert_eq!(
        validate_remote_bind(pinned, false, Some(pinned)),
        Err(BindError::RemoteModeDisabled)
    );
    // Remote mode without pinned IP fails closed.
    assert_eq!(
        validate_remote_bind(pinned, true, None),
        Err(BindError::RemoteBindIpNotPinned)
    );
    // Mismatched CGNAT IP fails closed.
    assert_eq!(
        validate_remote_bind(other_cgnat, true, Some(pinned)),
        Err(BindError::RemoteBindIpMismatch)
    );
    // Exact operator-pinned Tailscale CGNAT IP succeeds.
    assert_eq!(validate_remote_bind(pinned, true, Some(pinned)), Ok(()));
    assert_eq!(
        validate_remote_bind(IpAddr::V4(Ipv4Addr::UNSPECIFIED), true, Some(pinned)),
        Err(BindError::WildcardNotAllowed)
    );
    assert_eq!(
        validate_remote_bind(
            IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
            true,
            Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10))),
        ),
        Err(BindError::AddressNotAllowed)
    );

    // Peer address policy: loopback always allowed, CGNAT only in remote mode, LAN/public rejected.
    assert_eq!(
        validate_peer_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, 40000)), false),
        Ok(())
    );
    assert_eq!(
        validate_peer_addr(SocketAddr::new(other_cgnat, 40001), false),
        Err(BindError::RemoteModeDisabled)
    );
    assert_eq!(
        validate_peer_addr(SocketAddr::new(other_cgnat, 40001), true),
        Ok(())
    );
    assert_eq!(
        validate_peer_addr(
            SocketAddr::from((Ipv4Addr::new(192, 168, 1, 99), 40002)),
            true,
        ),
        Err(BindError::AddressNotAllowed)
    );
    assert_eq!(
        validate_peer_addr(SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 40003)), true),
        Err(BindError::AddressNotAllowed)
    );
}

#[test]
fn runtime_phone_pwa_is_disabled_by_default_and_serves_when_opted_in() {
    // 1. Default daemon runtime leaves Phone PWA disabled: no phone_pwa_port, no attachments dir.
    let disabled_dir = TempDir::new("fw-pwa-rt-disabled");
    let dir = disabled_dir.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let runner = thread::spawn(move || {
        run_with_options(
            &dir,
            Duration::from_millis(25),
            &flag,
            || Ok(serde_json::json!({"weekly_pct": 12})),
            &Options::default(),
        )
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !disabled_dir.0.join("local-api.json").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for local-api.json"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let ep: Value =
        serde_json::from_slice(&fs::read(disabled_dir.0.join("local-api.json")).unwrap()).unwrap();
    assert!(
        ep.get("phone_pwa_port").is_none(),
        "default runtime must not publish phone_pwa_port: {ep}"
    );
    assert!(!disabled_dir.0.join("attachments").exists());
    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap().unwrap();

    // 2. Opt-in runtime starts PhonePwaServer on loopback using the daemon's private token.
    let enabled_dir = TempDir::new("fw-pwa-rt-enabled");
    let dir = enabled_dir.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let options = Options {
        phone_pwa: PhonePwaRuntimeConfig {
            phone_pwa_enabled: true,
            ..PhonePwaRuntimeConfig::default()
        },
        ..Options::default()
    };
    let runner = thread::spawn(move || {
        run_with_options(
            &dir,
            Duration::from_millis(25),
            &flag,
            || Ok(serde_json::json!({"weekly_pct": 34})),
            &options,
        )
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !enabled_dir.0.join("local-api.json").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for local-api.json"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let ep: Value =
        serde_json::from_slice(&fs::read(enabled_dir.0.join("local-api.json")).unwrap()).unwrap();
    let pwa_port = ep["phone_pwa_port"]
        .as_u64()
        .expect("phone_pwa_port published") as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    let pwa_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, pwa_port));

    // Unauthenticated manifest request -> 401.
    let unauth = send_raw(
        pwa_addr,
        format!("GET {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{pwa_port}\r\n\r\n").as_bytes(),
    );
    assert_eq!(unauth.status_line, "HTTP/1.1 401 Unauthorized");

    // Authenticated manifest request -> 200.
    let ok = send_raw(
        pwa_addr,
        format!(
            "GET {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1:{pwa_port}\r\nAuthorization: Bearer {token}\r\n\r\n"
        )
        .as_bytes(),
    );
    assert_eq!(ok.status_line, "HTTP/1.1 200 OK");
    let manifest: Value = serde_json::from_slice(&ok.body).unwrap();
    assert_eq!(manifest["name"], "Fleet Watch");

    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap().unwrap();
    assert!(TcpStream::connect(pwa_addr).is_err());
}

#[test]
fn idle_phone_pwa_connection_does_not_block_daemon_line_api() {
    let enabled_dir = TempDir::new("fw-pwa-rt-idle-nonblocking");
    let dir = enabled_dir.0.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let options = Options {
        phone_pwa: PhonePwaRuntimeConfig {
            phone_pwa_enabled: true,
            ..PhonePwaRuntimeConfig::default()
        },
        ..Options::default()
    };
    let runner = thread::spawn(move || {
        run_with_options(
            &dir,
            Duration::from_millis(25),
            &flag,
            || Ok(serde_json::json!({"weekly_pct": 42})),
            &options,
        )
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !enabled_dir.0.join("local-api.json").exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for local-api.json"
        );
        thread::sleep(Duration::from_millis(10));
    }

    let ep: Value =
        serde_json::from_slice(&fs::read(enabled_dir.0.join("local-api.json")).unwrap()).unwrap();
    let api_port = ep["port"].as_u64().expect("line api port published") as u16;
    let pwa_port = ep["phone_pwa_port"]
        .as_u64()
        .expect("phone_pwa_port published") as u16;
    let token = ep["token"].as_str().unwrap().to_owned();
    let api_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, api_port));
    let pwa_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, pwa_port));

    // Hold an idle TCP connection open to the Phone PWA listener so its worker thread
    // is actively waiting in read_bounded_request.
    let _idle_pwa = TcpStream::connect(pwa_addr).expect("connect idle phone pwa client");
    thread::sleep(Duration::from_millis(50));

    // The daemon's main loop and line API must still answer within 180 ms.
    let started = std::time::Instant::now();
    let mut line_stream = TcpStream::connect(api_addr).expect("connect daemon line api");
    line_stream
        .set_read_timeout(Some(Duration::from_millis(180)))
        .unwrap();
    line_stream
        .set_write_timeout(Some(Duration::from_millis(180)))
        .unwrap();
    line_stream
        .write_all(format!("{{\"status\":\"{token}\"}}\n").as_bytes())
        .unwrap();
    let mut raw = Vec::new();
    line_stream.read_to_end(&mut raw).unwrap();
    let elapsed = started.elapsed();

    assert!(
        elapsed < Duration::from_millis(180),
        "daemon line API took {elapsed:?} while idle Phone PWA client was connected"
    );
    let reply: Value = serde_json::from_slice(&raw).expect("valid line API JSON reply");
    assert_eq!(reply["status"]["weekly_pct"], 42);

    // Shutdown must complete promptly even while the idle Phone PWA socket is still open.
    let stop_started = std::time::Instant::now();
    stop.store(true, Ordering::Relaxed);
    runner.join().unwrap().unwrap();
    assert!(
        stop_started.elapsed() < Duration::from_secs(2),
        "daemon shutdown stalled on idle Phone PWA connection: {:?}",
        stop_started.elapsed()
    );
    drop(_idle_pwa);
    assert!(TcpStream::connect(pwa_addr).is_err());
}
