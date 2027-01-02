//! End-to-end tests for `POST /v1/harness/prompt`: a mock OpenAI-compatible loopback
//! server behind the real [`LoopbackServer`], [`LoopbackHttpTransport`] and [`EventBus`].
use super::*;
mod context_policy_lifecycle;
mod receipts;
use crate::{
    http::{BearerToken, LoopbackServer, Snapshot},
    sse::{EventSubscription, RecvOutcome},
};
use std::{
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    sync::atomic::AtomicBool,
    thread,
};

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const PROMPT_TEXT: &str = "PROMPT-MARKER say pong";
const SYSTEM_TEXT: &str = "SYSTEM-MARKER be brief";
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HEAD_END: &[u8] = b"\r\n\r\n";

#[test]
fn schedule_dispatch_harness_distinguishes_connect_from_response_failure() {
    for (message, retry) in [
        ("failed to connect to localhost: connection refused", true),
        ("failed to read HTTP response: connection reset", false),
        ("failed to write HTTP request: broken pipe", false),
    ] {
        let err = NativeHarnessError::TransportIo(message.into());
        let failure = classify(&err, Duration::ZERO, Duration::from_secs(1));
        assert_eq!(failure.status, 502);
        let prompt = crate::web_host_routes::PromptError::Backend(failure.code.into());
        assert_eq!(crate::web_host_routes::schedule_can_fail_over(&prompt), retry);
    }
}

/// A fake key that trips the redactor; split so the OSS privacy guard never sees a
/// contiguous credential-shaped literal in source.
fn fake_key() -> String {
    concat!("sk-", "proj-", "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789").to_owned()
}

/// One request the mock upstream received: head text and body bytes.
type Recorded = (String, Vec<u8>);

/// What the mock upstream does with each accepted connection.
#[derive(Clone)]
enum Upstream {
    /// Answer with this chat completion JSON body and HTTP status.
    Reply { status: u16, body: String },
    /// Read the request, then stay silent until the client gives up.
    Hang,
}

struct MockUpstream {
    base_url: String,
    requests: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for MockUpstream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn read_http_message(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let mut received = Vec::new();
    let mut buf = [0u8; 4096];
    let mut header_end = None;
    let mut content_len = 0;
    loop {
        if let Some(end) = header_end
            && received.len() >= end + content_len
        {
            break;
        }
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        received.extend_from_slice(&buf[..n]);
        if header_end.is_none()
            && let Some(pos) = received.windows(HEAD_END.len()).position(|w| w == HEAD_END)
        {
            header_end = Some(pos + HEAD_END.len());
            let head = String::from_utf8_lossy(&received[..pos]);
            content_len = head
                .lines()
                .filter_map(|l| l.split_once(':'))
                .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
                .and_then(|(_, v)| v.trim().parse().ok())
                .unwrap_or(0);
        }
    }
    let end = header_end.unwrap_or(received.len());
    let head = String::from_utf8_lossy(&received[..end]).into_owned();
    (head, received[end.min(received.len())..].to_vec())
}

fn spawn_upstream(mode: Upstream) -> MockUpstream {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind mock upstream");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (log, halt) = (Arc::clone(&requests), Arc::clone(&stop));
    thread::spawn(move || {
        while !halt.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let message = read_http_message(&mut stream);
            log.lock().unwrap().push(message);
            match &mode {
                Upstream::Reply { status, body } => {
                    let raw = format!(
                        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(raw.as_bytes());
                }
                Upstream::Hang => {
                    let halt = Arc::clone(&halt);
                    thread::spawn(move || {
                        while !halt.load(Ordering::Acquire) {
                            thread::sleep(Duration::from_millis(20));
                        }
                        drop(stream);
                    });
                }
            }
        }
    });
    MockUpstream {
        base_url: format!("http://127.0.0.1:{port}"),
        requests,
        stop,
    }
}

fn completion(content: &str, usage: Value) -> Upstream {
    Upstream::Reply {
        status: 200,
        body: json!({
            "id": "chatcmpl-mock",
            "object": "chat.completion",
            "model": "bonsai-2.5-27b",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": content},
                "finish_reason": "stop"
            }],
            "usage": usage,
        })
        .to_string(),
    }
}

fn config_for(base_url: &str, timeout: Duration) -> HarnessConfig {
    HarnessConfig {
        enabled: true,
        targets: BTreeMap::from([
            (
                "bonsai".to_owned(),
                HarnessTarget {
                    kind: HarnessTargetKind::BonsaiLocal,
                    base_url: base_url.to_owned(),
                    model: None,
                },
            ),
            (
                "lmstudio".to_owned(),
                HarnessTarget {
                    kind: HarnessTargetKind::OpenAiCompatibleLocal,
                    base_url: base_url.to_owned(),
                    model: None,
                },
            ),
        ]),
        request_timeout: timeout,
        max_concurrent: DEFAULT_MAX_CONCURRENT_PROMPTS,
    }
}

/// A real daemon loopback server with the harness attached, polled on its own thread.
struct Daemon {
    addr: std::net::SocketAddr,
    service: Arc<HarnessService>,
    /// Subscribed before the server starts, so every harness event is captured.
    events: Mutex<EventSubscription>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn spawn_daemon(config: HarnessConfig, token: Option<&str>, attach: bool) -> Daemon {
    let server = LoopbackServer::bind(0, token.map(|t| BearerToken::new(t).unwrap())).unwrap();
    let dir = crate::storage::tests::TempDir::new("harness-server");
    let server = server.with_toggle_store(crate::toggles::ToggleStore::new(dir.path()));
    let bus = server.event_bus().clone();
    let events = Mutex::new(bus.subscribe(None).unwrap());
    let service = Arc::new(HarnessService::from_config(config).with_events(bus));
    let server = if attach {
        server.with_harness(Arc::clone(&service))
    } else {
        server
    };
    let addr = server.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let halt = Arc::clone(&stop);
    let handle = thread::spawn(move || {
        let _dir = dir;
        let (status, providers) = (json!({}), json!({}));
        while !halt.load(Ordering::Acquire) {
            let snap = Snapshot {
                status: &status.clone().into(),
                providers: &providers,
            };
            if !server.serve_one(&snap).unwrap_or(false) {
                thread::sleep(Duration::from_millis(5));
            }
        }
    });
    Daemon {
        addr,
        service,
        events,
        stop,
        handle: Some(handle),
    }
}

struct Reply {
    status: u16,
    head: String,
    body: Value,
}

fn exchange(daemon: &Daemon, raw: &[u8]) -> Reply {
    let mut stream = TcpStream::connect(daemon.addr).unwrap();
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.write_all(raw).unwrap();
    let mut out = Vec::new();
    let _ = stream.read_to_end(&mut out);
    let text = String::from_utf8(out).expect("utf-8 response");
    let (head, body) = text.split_once("\r\n\r\n").expect("complete response");
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Reply {
        status,
        head: head.to_owned(),
        body: serde_json::from_str(body).unwrap_or(Value::Null),
    }
}

fn request(body: &[u8], auth: Option<&str>) -> Vec<u8> {
    let auth = auth.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
    let mut raw = format!(
        "POST {HARNESS_PROMPT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{auth}\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body);
    raw
}

fn prompt_body(target: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "target": target,
        "model": "bonsai-2.5-27b",
        "prompt": PROMPT_TEXT,
        "system": SYSTEM_TEXT,
        "max_tokens": 32,
        "temperature": 0.2,
    }))
    .unwrap()
}

fn harness_events(daemon: &Daemon) -> Vec<LiveEvent> {
    let mut sub = daemon.events.lock().unwrap();
    let mut out = Vec::new();
    while let Some(RecvOutcome::Event(e)) = sub.try_recv() {
        out.push(e.event);
    }
    out.into_iter()
        .filter(|e| {
            matches!(
                e,
                LiveEvent::HarnessPromptStarted { .. } | LiveEvent::HarnessPromptFinished { .. }
            )
        })
        .collect()
}

#[test]
fn config_is_off_by_default_and_fails_closed() {
    assert!(!HarnessConfig::default().enabled);
    for off in [
        json!({}),
        json!({"native_harness": {}}),
        json!({"native_harness": {"enabled": "true"}}),
        json!({"native_harness": {"enabled": 1}}),
        json!({"native_harness": {"enabled": false, "targets": 7}}),
    ] {
        assert_eq!(
            HarnessConfig::from_config(&off).unwrap(),
            HarnessConfig::default()
        );
    }
    let on = HarnessConfig::from_config(&json!({"native_harness": {"enabled": true}})).unwrap();
    assert!(on.enabled);
    assert_eq!(
        on.targets.get(DEFAULT_HARNESS_TARGET),
        Some(&HarnessTarget::bonsai_default())
    );
    assert_eq!(DEFAULT_BONSAI_BASE_URL, "http://127.0.0.1:8089");
    let custom = HarnessConfig::from_config(&json!({"native_harness": {
        "enabled": true, "request_timeout_s": 30, "max_concurrent": 4,
        "targets": {"ollama": {"kind": "ollama_local", "base_url": "http://localhost:11434"}}
    }}))
    .unwrap();
    assert_eq!(custom.request_timeout, Duration::from_secs(30));
    assert_eq!(custom.max_concurrent, 4);
    assert_eq!(
        custom.targets["ollama"].kind,
        HarnessTargetKind::OpenAiCompatibleLocal
    );
    let remote = concat!("http://192.", "168.1.50:8089");
    let creds = concat!("http://user:", "pw@127.0.0.1:8089");
    for bad in [
        json!({"enabled": true, "request_timeout_s": 0}),
        json!({"enabled": true, "request_timeout_s": 601}),
        json!({"enabled": true, "max_concurrent": 0}),
        json!({"enabled": true, "max_concurrent": 17}),
        json!({"enabled": true, "targets": {}}),
        json!({"enabled": true, "targets": []}),
        json!({"enabled": true, "targets": {"Bad Name": {"kind": "bonsai_local"}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "open_ai_api_key"}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "nope"}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "ollama_local"}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "bonsai_local", "extra": 1}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "bonsai_local", "base_url": remote}}}),
        json!({"enabled": true, "targets": {"x": {"kind": "bonsai_local",
            "base_url": "https://127.0.0.1:8089"}}}),
    ] {
        assert!(
            HarnessConfig::from_config(&json!({ "native_harness": bad })).is_err(),
            "{bad}"
        );
    }
    let err = HarnessConfig::from_config(&json!({"native_harness": {"enabled": true,
        "targets": {"x": {"kind": "bonsai_local", "base_url": creds}}}}))
    .unwrap_err()
    .to_string();
    assert!(!err.contains("pw@"), "config errors never echo URLs: {err}");
}

#[test]
fn config_load_reads_skill_dir_and_missing_file_is_off() {
    let skill = crate::storage::tests::temp_root("fw-harness-config");
    assert_eq!(
        HarnessConfig::load(&skill).unwrap(),
        HarnessConfig::default()
    );
    std::fs::write(
        skill.join("config.json"),
        br#"{"native_harness": {"enabled": true, "request_timeout_s": 9}}"#,
    )
    .unwrap();
    let loaded = HarnessConfig::load(&skill).unwrap();
    assert!(loaded.enabled);
    assert_eq!(loaded.request_timeout, Duration::from_secs(9));
    let _ = std::fs::remove_dir_all(&skill);
}

#[test]
fn redact_text_scrubs_only_secret_words() {
    let key = fake_key();
    let text = format!("use {key} now\nBearer {key} and http://u:{key}@127.0.0.1:1/x done");
    let out = redact_text(&text);
    assert!(!out.contains(&key), "{out}");
    assert!(out.starts_with("use "), "{out}");
    assert!(out.ends_with(" done"), "{out}");
    assert!(out.contains(REDACTED), "{out}");
    assert_eq!(redact_text("plain pong\n"), "plain pong\n");
}

/// `redact_secrets_only` scrubs the same credentials as `redact_text` but keeps home paths;
/// `redact_text` (exports, events) still rewrites them.
#[test]
fn redact_secrets_only_keeps_home_paths_and_redact_text_does_not() {
    let key = fake_key();
    let user = ["sam", "ple"].concat();
    let path = format!("C:/Users/{user}/Documents/a.png");
    let unix = format!("/home/{user}/b.rs");
    let text = format!("{path} {unix} {key} Bearer {key} password={key}");
    let local = redact_secrets_only(&text);
    assert!(local.starts_with(&format!("{path} {unix} ")), "{local}");
    assert!(!local.contains(&key), "{local}");
    let export = redact_text(&text);
    assert!(!export.contains(&user) && export.contains("%USERPROFILE%"), "{export}");
    assert!(!export.contains(&key), "{export}");
}

/// An opaque credential with no known prefix, so only context (a scheme or an
/// assignment) can mark it as secret.
const OPAQUE: &str = "0123456789abcdefOPAQUE";

#[test]
fn redact_text_scrubs_multi_word_and_quoted_credentials() {
    let pem = [
        "-----BEGIN ",
        "RSA PRIVATE ",
        "KEY-----\nMIIEowIBAAKCAQEA",
        OPAQUE,
        "\n-----END RSA PRIVATE ",
        "KEY-----",
    ]
    .concat();
    let cases = [
        format!("here it is:\n{pem}\nbye"),
        format!("set api_key = {OPAQUE} then run"),
        format!("password : {OPAQUE}"),
        format!("use Bearer \"{OPAQUE}\" please"),
        format!("use Basic '{OPAQUE}' please"),
        format!("{{\"auth\":\"Bearer \\\"{OPAQUE}\\\"\"}}"),
        format!("then Bearer {OPAQUE} again"),
    ];
    for text in &cases {
        let out = redact_text(text);
        assert!(!out.contains(OPAQUE), "{text:?} -> {out:?}");
        assert!(out.contains(REDACTED), "{text:?} -> {out:?}");
    }
    let out = redact_text(&cases[0]);
    assert!(
        out.starts_with("here it is:") && out.ends_with("bye"),
        "{out}"
    );
    let out = redact_text(&cases[3]);
    assert!(
        out.starts_with("use Bearer ") && out.ends_with(" please"),
        "{out}"
    );
}

#[test]
fn rejects_missing_and_wrong_bearer_before_reading_body() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let body = prompt_body("bonsai");
    for auth in [None, Some("ffffffffffffffffffffffffffffffff")] {
        // Send only the head: a 401 must arrive without the daemon waiting for the body.
        let raw = request(&body, auth);
        let head_only = &raw[..raw.len() - body.len()];
        let started = Instant::now();
        let reply = exchange(&daemon, head_only);
        assert_eq!(reply.status, 401, "{auth:?}");
        assert_eq!(reply.body["error"]["code"], "unauthorized");
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "401 waited for a body that was never sent"
        );
    }
    // Oversized bodies are refused from Content-Length alone, after auth.
    let big = vec![b' '; MAX_HARNESS_BODY_BYTES + 1];
    let raw = request(&big, Some(TOKEN));
    let reply = exchange(&daemon, &raw[..raw.len() - big.len()]);
    assert_eq!(reply.status, 413);
    assert_eq!(reply.body["error"]["code"], "payload_too_large");
    assert!(upstream.requests.lock().unwrap().is_empty());
    assert!(harness_events(&daemon).is_empty());
}

#[test]
fn harness_requires_a_token_and_an_attached_service() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let config = config_for(&upstream.base_url, IO_TIMEOUT);
    let no_token = spawn_daemon(config.clone(), None, true);
    let reply = exchange(&no_token, &request(&prompt_body("bonsai"), None));
    assert_eq!(reply.status, 503);
    assert_eq!(reply.body["error"]["code"], "harness_requires_auth");
    let detached = spawn_daemon(config, Some(TOKEN), false);
    let reply = exchange(&detached, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 503);
    assert_eq!(reply.body["error"]["code"], "harness_disabled");
    let get = format!(
        "GET {HARNESS_PROMPT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    let reply = exchange(&detached, get.as_bytes());
    assert_eq!(reply.status, 405);
    assert!(reply.head.contains("Allow: POST"), "{}", reply.head);
    assert!(upstream.requests.lock().unwrap().is_empty());
}

/// Head-only gates must answer from the head without waiting for a body the client
/// withholds; bound well under the daemon's I/O deadline.
const HEAD_ONLY_REPLY_BOUND: Duration = Duration::from_millis(400);

/// One head-only case: daemon, withheld body, bearer, expected status and error code.
type HeadOnlyCase<'a> = (&'a Daemon, &'a [u8], Option<&'a str>, u16, &'a str);

#[test]
fn head_only_gates_answer_without_waiting_for_a_withheld_body() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let config = config_for(&upstream.base_url, IO_TIMEOUT);
    let no_token = spawn_daemon(config.clone(), None, true);
    let detached = spawn_daemon(config.clone(), Some(TOKEN), false);
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    let body = prompt_body("bonsai");
    let big = vec![b' '; MAX_HARNESS_BODY_BYTES + 1];
    let huge = vec![b' '; crate::http::MAX_BODY_BYTES + 1];
    let cases: [HeadOnlyCase; 6] = [
        (&no_token, &body, None, 503, "harness_requires_auth"),
        (&no_token, &big, None, 503, "harness_requires_auth"),
        (&detached, &body, Some(TOKEN), 503, "harness_disabled"),
        (&daemon, &huge, None, 401, "unauthorized"),
        (&daemon, &big, Some(TOKEN), 413, "payload_too_large"),
        (&daemon, &huge, Some(TOKEN), 413, "payload_too_large"),
    ];
    for (target, sent, auth, status, code) in cases {
        let raw = request(sent, auth);
        let started = Instant::now();
        let reply = exchange(target, &raw[..raw.len() - sent.len()]);
        assert_eq!(
            (reply.status, reply.body["error"]["code"].as_str()),
            (status, Some(code))
        );
        assert!(
            started.elapsed() < HEAD_ONLY_REPLY_BOUND,
            "{code} waited for a withheld body"
        );
    }
    assert!(upstream.requests.lock().unwrap().is_empty());
    assert!(harness_events(&daemon).is_empty());
}

#[test]
fn head_only_gates_hold_when_head_and_body_arrive_in_one_write() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let config = config_for(&upstream.base_url, IO_TIMEOUT);
    let no_token = spawn_daemon(config.clone(), None, true);
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    // A small body lands in the same read as the head; a large one leaves bytes unread.
    let padded = serde_json::to_vec(&json!({
        "target": "bonsai", "model": "bonsai-2.5-27b",
        "prompt": "x".repeat(MAX_HARNESS_BODY_BYTES / 2),
    }))
    .unwrap();
    for body in [prompt_body("bonsai"), padded] {
        let reply = exchange(&no_token, &request(&body, None));
        assert_eq!(reply.status, 503);
        assert_eq!(reply.body["error"]["code"], "harness_requires_auth");
        for auth in [None, Some("ffffffffffffffffffffffffffffffff")] {
            let reply = exchange(&daemon, &request(&body, auth));
            assert_eq!(reply.status, 401, "{auth:?}");
            assert_eq!(reply.body["error"]["code"], "unauthorized");
        }
    }
    let big = vec![b' '; MAX_HARNESS_BODY_BYTES + 1];
    let reply = exchange(&daemon, &request(&big, Some(TOKEN)));
    assert_eq!(reply.status, 413);
    assert_eq!(reply.body["error"]["code"], "payload_too_large");
    assert!(upstream.requests.lock().unwrap().is_empty());
    assert!(harness_events(&daemon).is_empty());
}

#[test]
fn model_names_are_allowlisted_and_sse_carries_only_canonical_names() {
    assert!(valid_harness_model("bonsai-2.5-27b"));
    assert!(valid_harness_model("org/model:q4_K.v1"));
    assert!(valid_harness_model(&"m".repeat(MAX_HARNESS_MODEL_LEN)));
    for bad in ["", "a b", "model@v1", "m+1", "naïve"] {
        assert!(!valid_harness_model(bad), "{bad:?}");
    }
    assert!(!valid_harness_model(&"m".repeat(MAX_HARNESS_MODEL_LEN + 1)));

    // Configured canonical names go through the same allowlist.
    let parsed = HarnessConfig::from_config(&json!({"native_harness": {"enabled": true,
        "targets": {"lm": {"kind": "openai_compatible_local",
            "base_url": "http://127.0.0.1:1234", "model": "qwen3-coder-30b"}}}}))
    .unwrap();
    assert_eq!(
        parsed.targets["lm"].canonical_model(),
        Some("qwen3-coder-30b")
    );
    for bad in [
        json!("a b"),
        json!(7),
        json!("m".repeat(MAX_HARNESS_MODEL_LEN + 1)),
    ] {
        let cfg = json!({"native_harness": {"enabled": true,
            "targets": {"x": {"kind": "bonsai_local", "model": bad}}}});
        assert!(HarnessConfig::from_config(&cfg).is_err(), "{bad}");
    }

    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    // Overrides outside the allowlist never reach the upstream or the event stream.
    let long = "m".repeat(MAX_HARNESS_MODEL_LEN + 1);
    for model in ["model@v1", "a b", long.as_str()] {
        let body = serde_json::to_vec(&json!({"target": "bonsai", "model": model, "prompt": "hi"}))
            .unwrap();
        let reply = exchange(&daemon, &request(&body, Some(TOKEN)));
        assert_eq!(reply.status, 400, "{model}");
        assert_eq!(reply.body["error"]["code"], "invalid_model");
    }
    assert!(upstream.requests.lock().unwrap().is_empty());
    assert!(harness_events(&daemon).is_empty());

    // An allowlisted override still runs, but SSE shows the fixed label, not the string.
    let opaque = "opaque-0123456789abcdefABCDEF";
    let body =
        serde_json::to_vec(&json!({"target": "bonsai", "model": opaque, "prompt": "hi"})).unwrap();
    assert_eq!(exchange(&daemon, &request(&body, Some(TOKEN))).status, 200);
    // An unconfigured OpenAI-compatible target has no canonical name: always the label.
    let body = serde_json::to_vec(
        &json!({"target": "lmstudio", "model": DEFAULT_BONSAI_MODEL, "prompt": "hi"}),
    )
    .unwrap();
    assert_eq!(exchange(&daemon, &request(&body, Some(TOKEN))).status, 200);
    let events = harness_events(&daemon);
    assert_eq!(events.len(), 4, "{events:?}");
    for event in &events {
        match event {
            LiveEvent::HarnessPromptStarted { model, .. }
            | LiveEvent::HarnessPromptFinished { model, .. } => {
                assert_eq!(model, MODEL_OVERRIDE_LABEL);
            }
            other => panic!("unexpected event {other:?}"),
        }
    }
    let wire = serde_json::to_string(&events).unwrap();
    assert!(!wire.contains(opaque), "{wire}");

    // The SSE sanitizer also refuses non-allowlisted or secret-shaped model labels.
    for model in [
        fake_key(),
        "a b".to_owned(),
        "x".repeat(MAX_HARNESS_MODEL_LEN + 1),
    ] {
        let event = LiveEvent::HarnessPromptStarted {
            request_id: "hp-1".into(),
            target: "bonsai".into(),
            model,
        }
        .sanitized();
        let LiveEvent::HarnessPromptStarted { model, .. } = event else {
            unreachable!()
        };
        assert_eq!(model, REDACTED);
    }
}

mod thread_context;
mod transport;
mod lifecycle;

fn temp_sessions_dir(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "fw-harness-ctx-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn post_with_sessions(
    service: &Arc<HarnessService>,
    sessions: Option<&crate::runner::SessionService>,
    body: &[u8],
) -> Response {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let raw = request(body, Some(TOKEN));
    crate::http::route_with_harness(
        &raw,
        &snap,
        sessions,
        Some(service),
        Some(&token),
        chrono::Utc::now(),
    )
}

fn upstream_messages(upstream: &MockUpstream, index: usize) -> Vec<serde_json::Value> {
    let reqs = upstream.requests.lock().unwrap();
    let body: serde_json::Value = serde_json::from_slice(&reqs[index].1).unwrap();
    body["messages"].as_array().unwrap().clone()
}
