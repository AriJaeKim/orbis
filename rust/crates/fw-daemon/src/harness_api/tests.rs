//! End-to-end tests for `POST /v1/harness/prompt`: a mock OpenAI-compatible loopback
//! server behind the real [`LoopbackServer`], [`LoopbackHttpTransport`] and [`EventBus`].
use super::*;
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
        let (status, providers) = (json!({}), json!({}));
        while !halt.load(Ordering::Acquire) {
            let snap = Snapshot {
                status: &status,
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

#[test]
fn strict_schema_rejects_bad_bodies_without_echoing_them() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let key = fake_key();
    let cases: Vec<(Vec<u8>, u16, &str)> = vec![
        (b"{not json".to_vec(), 400, "invalid_json"),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": key, "url": "x"}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m"})).unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "elsewhere", "model": "m", "prompt": key}))
                .unwrap(),
            400,
            "unknown_target",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "-x", "prompt": "hi"}))
                .unwrap(),
            400,
            "invalid_model",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m", "prompt": "  "})).unwrap(),
            400,
            "empty_prompt",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": 9.0}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "max_tokens": 0}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": -0.5}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "temperature": 2.5}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(&json!({"target": "bonsai", "model": "m", "prompt": "hi\u{0}"}))
                .unwrap(),
            400,
            "invalid_request",
        ),
        (
            serde_json::to_vec(
                &json!({"target": "bonsai", "model": "m", "prompt": "hi", "system": "s\u{0}"}),
            )
            .unwrap(),
            400,
            "invalid_request",
        ),
    ];
    for (body, status, code) in cases {
        let reply = exchange(&daemon, &request(&body, Some(TOKEN)));
        assert_eq!(reply.status, status, "{code}");
        assert_eq!(reply.body["error"]["code"], code);
        let text = reply.body.to_string();
        assert!(!text.contains(&key) && !text.contains("hi"), "{text}");
    }
    assert!(upstream.requests.lock().unwrap().is_empty());
    // Rejected bodies never took a slot, started a worker or emitted an event.
    assert!(harness_events(&daemon).is_empty());
    assert_eq!(daemon.service.usage_totals().prompts_failed, 0);
    assert_eq!(daemon.service.in_flight(), 0);
}

#[test]
fn served_model_and_finish_reason_redact_mid_string_credentials() {
    let upstream = spawn_upstream(Upstream::Reply {
        status: 200,
        body: json!({
            "model": format!("bonsai Bearer {OPAQUE}"),
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "pong"},
                "finish_reason": format!("stop Basic \"{OPAQUE}\""),
            }],
            "usage": {},
        })
        .to_string(),
    });
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["model"], format!("bonsai Bearer {REDACTED}"));
    assert_eq!(
        reply.body["finish_reason"],
        format!("stop Basic {REDACTED}")
    );
    assert!(!reply.body.to_string().contains(OPAQUE), "{}", reply.body);
}

#[test]
fn head_harness_errors_carry_no_body() {
    let upstream = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    for auth in [Some(TOKEN), None] {
        let auth = auth.map_or(String::new(), |t| format!("Authorization: Bearer {t}\r\n"));
        let raw = format!("HEAD {HARNESS_PROMPT_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n");
        let mut stream = TcpStream::connect(daemon.addr).unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream.write_all(raw.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        let text = String::from_utf8(out).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").expect("complete response");
        assert!(head.starts_with("HTTP/1.1 4"), "{head}");
        assert!(body.is_empty(), "HEAD carried a body: {body:?}");
    }
    assert!(harness_events(&daemon).is_empty());
}

#[test]
fn prompt_round_trip_redacts_reports_usage_and_emits_sse() {
    let key = fake_key();
    let upstream = spawn_upstream(completion(
        &format!("pong {key} end"),
        json!({"prompt_tokens": 18, "completion_tokens": 7, "total_tokens": 25}),
    ));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200, "{}", reply.body);
    let body = &reply.body;
    assert_eq!(body["schema_version"], 1);
    assert_eq!(body["target"], "bonsai");
    assert_eq!(body["model"], "bonsai-2.5-27b");
    assert_eq!(body["finish_reason"], "stop");
    assert_eq!(
        body["usage"],
        json!({"prompt_tokens": 18, "completion_tokens": 7, "total_tokens": 25})
    );
    assert!(body["elapsed_ms"].is_u64());
    let request_id = body["request_id"].as_str().unwrap().to_owned();
    assert!(
        request_id.starts_with("hp-") && request_id.len() == 19,
        "{request_id}"
    );
    let content = body["content"].as_str().unwrap();
    assert_eq!(content, format!("pong {REDACTED} end"));
    let text = body.to_string();
    for leaked in [key.as_str(), PROMPT_TEXT, SYSTEM_TEXT, TOKEN] {
        assert!(!text.contains(leaked), "response leaked {leaked}: {text}");
    }

    // The upstream saw a real OpenAI-compatible request and no daemon bearer token.
    let seen = upstream.requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let (head, sent) = &seen[0];
    assert!(
        head.starts_with("POST /v1/chat/completions HTTP/1.1"),
        "{head}"
    );
    assert!(!head.contains(TOKEN), "daemon token forwarded upstream");
    let sent: Value = serde_json::from_slice(sent).unwrap();
    assert_eq!(sent["model"], "bonsai-2.5-27b");
    assert_eq!(sent["max_tokens"], 32);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][1]["content"], PROMPT_TEXT);

    let events = harness_events(&daemon);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0],
        LiveEvent::HarnessPromptStarted {
            request_id: request_id.clone(),
            target: "bonsai".into(),
            model: "bonsai-2.5-27b".into(),
        }
    );
    match &events[1] {
        LiveEvent::HarnessPromptFinished {
            request_id: id,
            outcome,
            prompt_tokens,
            completion_tokens,
            total_tokens,
            upstream_status,
            ..
        } => {
            assert_eq!(id, &request_id);
            assert_eq!(outcome, "ok");
            assert_eq!(
                (*prompt_tokens, *completion_tokens, *total_tokens),
                (Some(18), Some(7), Some(25))
            );
            assert_eq!(*upstream_status, None);
        }
        other => panic!("expected finished event, got {other:?}"),
    }
    assert_eq!(events[1].event_name(), "harness_prompt_finished");
    let wire = serde_json::to_string(&events).unwrap();
    for leaked in [key.as_str(), PROMPT_TEXT, SYSTEM_TEXT, "pong"] {
        assert!(!wire.contains(leaked), "event leaked {leaked}: {wire}");
    }
}

#[test]
fn usage_totals_accumulate_across_targets_and_failures() {
    let upstream = spawn_upstream(completion(
        "pong",
        json!({"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}),
    ));
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    for target in ["bonsai", "lmstudio"] {
        let reply = exchange(&daemon, &request(&prompt_body(target), Some(TOKEN)));
        assert_eq!(reply.status, 200, "{}", reply.body);
    }
    let totals = daemon.service.usage_totals();
    assert_eq!(totals.prompts_ok, 2);
    assert_eq!(totals.prompt_tokens, 20);
    assert_eq!(totals.completion_tokens, 10);
    assert_eq!(totals.total_tokens, 30);
    assert_eq!(totals.prompts_failed, 0);

    let missing = spawn_upstream(completion("pong", json!({})));
    let daemon = spawn_daemon(config_for(&missing.base_url, IO_TIMEOUT), Some(TOKEN), true);
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.body["usage"],
        json!({"prompt_tokens": null, "completion_tokens": null, "total_tokens": null})
    );
    assert_eq!(daemon.service.usage_totals().total_tokens_unknown, 1);
}

#[test]
fn upstream_http_errors_map_to_fixed_codes_without_provider_text() {
    let key = fake_key();
    let upstream = spawn_upstream(Upstream::Reply {
        status: 500,
        body: json!({"error": {"message": format!("boom {key}")}}).to_string(),
    });
    let daemon = spawn_daemon(
        config_for(&upstream.base_url, IO_TIMEOUT),
        Some(TOKEN),
        true,
    );
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(reply.status, 502);
    assert_eq!(reply.body["error"]["code"], "upstream_http_error");
    assert_eq!(reply.body["error"]["upstream_status"], 500);
    let text = reply.body.to_string();
    assert!(!text.contains(&key) && !text.contains("boom"), "{text}");
    assert_eq!(daemon.service.usage_totals().prompts_failed, 1);
    match harness_events(&daemon).last() {
        Some(LiveEvent::HarnessPromptFinished {
            outcome,
            upstream_status,
            ..
        }) => {
            assert_eq!(outcome, "upstream_http_error");
            assert_eq!(*upstream_status, Some(500));
        }
        other => panic!("expected finished event, got {other:?}"),
    }
}

const SLOT_RELEASE_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const SLOT_RELEASE_POLL_INTERVAL: Duration = Duration::from_millis(10);

// Client EOF can precede the server worker dropping its slot guard.
fn wait_for_zero_active_slots(daemon: &Daemon) {
    let deadline = Instant::now() + SLOT_RELEASE_WAIT_TIMEOUT;
    while daemon.service.in_flight() != 0 && Instant::now() < deadline {
        thread::sleep(SLOT_RELEASE_POLL_INTERVAL);
    }
    assert_eq!(daemon.service.in_flight(), 0);
}

#[test]
fn silent_upstream_times_out_with_504_and_frees_the_slot() {
    let upstream = spawn_upstream(Upstream::Hang);
    let timeout = Duration::from_millis(300);
    let daemon = spawn_daemon(config_for(&upstream.base_url, timeout), Some(TOKEN), true);
    let started = Instant::now();
    let reply = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    let waited = started.elapsed();
    assert_eq!(reply.status, 504, "{}", reply.body);
    assert_eq!(reply.body["error"]["code"], "upstream_timeout");
    assert!(
        reply.body["elapsed_ms"].as_u64().unwrap() >= 250,
        "{}",
        reply.body
    );
    assert!(
        waited < Duration::from_secs(5),
        "timeout not enforced: {waited:?}"
    );
    wait_for_zero_active_slots(&daemon);
    match harness_events(&daemon).last() {
        Some(LiveEvent::HarnessPromptFinished { outcome, .. }) => {
            assert_eq!(outcome, "upstream_timeout");
        }
        other => panic!("expected finished event, got {other:?}"),
    }
}

#[test]
fn slow_prompt_does_not_block_other_routes_and_cap_returns_429() {
    let upstream = spawn_upstream(Upstream::Hang);
    let mut config = config_for(&upstream.base_url, Duration::from_millis(1500));
    config.max_concurrent = 1;
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    let addr = daemon.addr;
    let first = thread::spawn(move || {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        stream
            .write_all(&request(&prompt_body("bonsai"), Some(TOKEN)))
            .unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(2);
    while daemon.service.in_flight() == 0 && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(daemon.service.in_flight(), 1);
    // The poll loop still answers while the prompt runs on its worker thread.
    let started = Instant::now();
    let health = exchange(
        &daemon,
        b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    );
    assert_eq!(health.status, 200);
    assert!(started.elapsed() < Duration::from_millis(1000));
    let busy = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(busy.status, 429);
    assert!(
        busy.head.starts_with("HTTP/1.1 429 Too Many Requests"),
        "{}",
        busy.head
    );
    assert_eq!(busy.body["error"]["code"], "harness_busy");
    assert!(
        first
            .join()
            .unwrap()
            .starts_with("HTTP/1.1 504 Gateway Timeout")
    );
}

#[test]
fn default_concurrency_cap_answers_429_to_the_third_prompt() {
    let upstream = spawn_upstream(Upstream::Hang);
    let config = config_for(&upstream.base_url, Duration::from_millis(1500));
    assert_eq!(config.max_concurrent, DEFAULT_MAX_CONCURRENT_PROMPTS);
    assert_eq!(DEFAULT_MAX_CONCURRENT_PROMPTS, 2);
    let daemon = spawn_daemon(config, Some(TOKEN), true);
    let addr = daemon.addr;
    let held: Vec<_> = (0..DEFAULT_MAX_CONCURRENT_PROMPTS)
        .map(|_| {
            thread::spawn(move || {
                let mut stream = TcpStream::connect(addr).unwrap();
                stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
                stream
                    .write_all(&request(&prompt_body("bonsai"), Some(TOKEN)))
                    .unwrap();
                let mut out = Vec::new();
                let _ = stream.read_to_end(&mut out);
                String::from_utf8_lossy(&out).into_owned()
            })
        })
        .collect();
    let deadline = Instant::now() + Duration::from_secs(2);
    while daemon.service.in_flight() < DEFAULT_MAX_CONCURRENT_PROMPTS && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(daemon.service.in_flight(), DEFAULT_MAX_CONCURRENT_PROMPTS);
    let busy = exchange(&daemon, &request(&prompt_body("bonsai"), Some(TOKEN)));
    assert_eq!(busy.status, 429);
    assert_eq!(busy.body["error"]["code"], "harness_busy");
    for h in held {
        assert!(h.join().unwrap().starts_with("HTTP/1.1 504"));
    }
    wait_for_zero_active_slots(&daemon);
}

#[test]
fn pure_router_serves_harness_inline() {
    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status,
        providers: &providers,
    };
    let token = BearerToken::new(TOKEN).unwrap();
    let raw = request(&prompt_body("bonsai"), Some(TOKEN));
    let response = crate::http::route_with_harness(
        &raw,
        &snap,
        None,
        Some(&service),
        Some(&token),
        chrono::Utc::now(),
    );
    assert_eq!(response.status, 200);
    let unauth = crate::http::route_with_harness(
        &request(&prompt_body("bonsai"), None),
        &snap,
        None,
        Some(&service),
        Some(&token),
        chrono::Utc::now(),
    );
    assert_eq!(unauth.status, 401);
    assert_eq!(service.usage_totals().prompts_ok, 1);
}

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
        status: &status,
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

#[test]
fn thread_follow_up_assembles_earlier_messages_in_role_order_without_duplicating_current() {
    let dir = temp_sessions_dir("role-order");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_ctx".into()),
                title: "UNTRUSTED_TITLE".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_1".into()),
                role: "user".into(),
                content: "first question".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_2".into()),
                role: "assistant".into(),
                content: "first answer".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_ctx",
            crate::threads::NewMessage {
                id: Some("msg_3".into()),
                role: "user".into(),
                content: "second question".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "second question",
        "thread_id": "thr_ctx"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "user", "content": "first question"}),
            json!({"role": "assistant", "content": "first answer"}),
            json!({"role": "user", "content": "second question"}),
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn thread_context_excludes_other_threads_metadata_and_pre_clear_while_honoring_handoff() {
    let dir = temp_sessions_dir("clear-isolation");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    for (id, title) in [
        ("thr_a", "THREAD_A_METADATA_TITLE"),
        ("thr_b", "THREAD_B_METADATA_TITLE"),
    ] {
        store
            .create_thread(
                crate::threads::NewThread {
                    id: Some(id.into()),
                    title: title.into(),
                    provider: "bonsai".into(),
                    model: DEFAULT_BONSAI_MODEL.into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();
    }
    store
        .append_message(
            "thr_b",
            crate::threads::NewMessage {
                id: Some("msg_b1".into()),
                role: "user".into(),
                content: "OTHER_THREAD_SECRET_DO_NOT_LEAK".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a1".into()),
                role: "user".into(),
                content: "PRE_CLEAR_USER_TEXT".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a2".into()),
                role: "assistant".into(),
                content: "PRE_CLEAR_ASSISTANT_TEXT".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .clear_with_handoff("thr_a", "msg_a2", "HANDOFF_SUMMARY: continue task", now)
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a3".into()),
                role: "system".into(),
                content: "IGNORED_SYSTEM_MSG".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_a",
            crate::threads::NewMessage {
                id: Some("msg_a4".into()),
                role: "user".into(),
                content: "POST_CLEAR_FOLLOWUP".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    // Consume the manual bookmark before testing its replacement by an automatic clear.
    let key = crate::threads::ThreadKey::parse("thr_a").unwrap();
    store.restore_bookmark(&key, None, now).unwrap();
    let mut snapshot = store.get_thread("thr_a").unwrap();
    let mut pinned = snapshot.messages.last().unwrap().clone();
    pinned.metadata = Some(json!({"pinned":true}));
    pinned.content = "pinned note".into();
    snapshot.messages.push(pinned);
    let mut completed = snapshot.messages[0].clone();
    completed.id = "msg_completed".into();
    completed.content = "work completed".into();
    snapshot.messages.push(completed);
    let input: PromptBody = serde_json::from_value(json!({
        "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":"next",
        "task":"quick", "effort":"high", "used_tokens":8000
    }))
    .unwrap();
    let policy = crate::context_policy::ContextPolicy {
        auto_clear_enabled: true,
        auto_compact_enabled: true,
        threshold_overrides: serde_json::from_value(json!([{
            "task":"quick", "effort":"high", "model":DEFAULT_BONSAI_MODEL,
            "auto_compact_threshold_tokens":4000,"auto_clear_threshold_tokens":8000
        }]))
        .unwrap(),
        ..Default::default()
    };
    let prepared = assemble_thread_messages(
        &snapshot,
        Some("system".into()),
        input.prompt.clone(),
        DEFAULT_THREAD_CONTEXT_BYTES,
        &input,
        &policy,
        &store,
        chrono::Utc::now(),
    ).unwrap();
    let handoff = prepared.clear.unwrap().summary;
    assert!(handoff.contains("work completed"));
    assert_eq!(
        prepared.messages,
        vec![
            ChatMessage::system("system"),
            ChatMessage { verified_handoff: true, ..ChatMessage::assistant(handoff) },
            ChatMessage { pinned: true, ..ChatMessage::user("pinned note") },
            ChatMessage::user("next")
        ]
    );
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "POST_CLEAR_FOLLOWUP",
        "thread_id": "thr_a"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "assistant", "content": "HANDOFF_SUMMARY: continue task"}),
            json!({"role": "user", "content": "POST_CLEAR_FOLLOWUP"}),
        ]
    );
    let serialized = serde_json::to_string(&msgs).unwrap();
    for forbidden in [
        "OTHER_THREAD_SECRET_DO_NOT_LEAK",
        "PRE_CLEAR_USER_TEXT",
        "PRE_CLEAR_ASSISTANT_TEXT",
        "IGNORED_SYSTEM_MSG",
        "THREAD_A_METADATA_TITLE",
        "THREAD_B_METADATA_TITLE",
    ] {
        assert!(!serialized.contains(forbidden), "leaked {forbidden}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn thread_context_replays_redacted_pins_on_next_turn_after_auto_clear() {
    let dir = temp_sessions_dir("pin-replay");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    store
        .set_context_policy(crate::context_policy::ContextPolicy {
            auto_clear_enabled: true,
            auto_clear_threshold_tokens: Some(9500),
            ..Default::default()
        })
        .unwrap();
    let (_, thread) = store
        .append_project_output(
            "demo",
            "note",
            "keep this note\npassword: hidden-fixture-value",
            Some(json!({"pinned":true})),
        )
        .unwrap();
    store
        .append_project_output("demo", "status", "obsolete update", None)
        .unwrap();
    store
        .append_project_output("demo", "status", "latest work", None)
        .unwrap();
    let upstream = spawn_upstream(completion("pong", json!({})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));
    for (index, used) in [9500, 50].into_iter().enumerate() {
        let sessions =
            SessionService::without_runner(crate::threads::ThreadStore::open(&dir).unwrap());
        let body = json!({
            "target":"bonsai", "model":DEFAULT_BONSAI_MODEL, "prompt":format!("turn {index}"),
            "thread_id":thread.id, "used_tokens":used
        })
        .to_string();
        let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
        assert_eq!(resp.status, 200, "{}", String::from_utf8_lossy(&resp.body));
        let messages = upstream_messages(&upstream, index);
        assert_eq!(messages.len(), 3);
        assert!(
            messages[0]["content"]
                .as_str()
                .unwrap()
                .contains("latest work")
        );
        assert!(
            messages[1]["content"]
                .as_str()
                .unwrap()
                .contains("keep this note")
        );
        assert!(!format!("{messages:?}").contains("hidden-fixture-value"));
        assert_eq!(messages[2]["content"], format!("turn {index}"));
    }
    assert_eq!(store.get_thread(&thread.id).unwrap().clear_events.len(), 1);
}

#[test]
fn thread_context_enforces_hard_byte_budget_on_oversized_history() {
    let dir = temp_sessions_dir("byte-budget");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_big".into()),
                title: "Big".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: None,
            },
            now,
        )
        .unwrap();
    for i in 0..10 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let content = format!("m{i:02}_{}", "x".repeat(196));
        assert_eq!(content.len(), 200);
        store
            .append_message(
                "thr_big",
                crate::threads::NewMessage {
                    id: Some(format!("msg_{i}")),
                    role: role.into(),
                    content,
                    finish_reason: None,
                    partial: false,
                },
                now,
            )
            .unwrap();
    }
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 5})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let budget = 450usize;
    let body = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "final?",
        "thread_id": "thr_big",
        "max_context_bytes": budget
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);

    let msgs = upstream_messages(&upstream, 0);
    let total_bytes: usize = msgs
        .iter()
        .map(|m| m["content"].as_str().unwrap().len())
        .sum();
    assert!(total_bytes <= budget, "total_bytes={total_bytes} > {budget}");
    assert_eq!(msgs.len(), 3);
    assert!(msgs[0]["content"].as_str().unwrap().starts_with("m08_"));
    assert!(msgs[1]["content"].as_str().unwrap().starts_with("m09_"));
    assert_eq!(msgs[2]["content"], "final?");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn standalone_prompt_without_thread_id_unchanged_and_bad_thread_id_fails_closed() {
    let dir = temp_sessions_dir("standalone-and-errors");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    let standalone = post_with_sessions(&service, Some(&sessions), &prompt_body("bonsai"));
    assert_eq!(standalone.status, 200);
    let msgs = upstream_messages(&upstream, 0);
    assert_eq!(
        msgs,
        vec![
            json!({"role": "system", "content": SYSTEM_TEXT}),
            json!({"role": "user", "content": PROMPT_TEXT}),
        ]
    );

    let bad_id = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "../bad"
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), bad_id.as_bytes()).status,
        400
    );

    let missing_id = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "thr_missing"
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), missing_id.as_bytes()).status,
        404
    );

    let zero_budget = json!({
        "target": "bonsai",
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "hi",
        "thread_id": "thr_missing",
        "max_context_bytes": 0
    })
    .to_string();
    assert_eq!(
        post_with_sessions(&service, Some(&sessions), zero_budget.as_bytes()).status,
        400
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn main_console_history_only_loads_when_named_and_default_target_accepts_it() {
    let dir = temp_sessions_dir("main-console-privacy");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    assert_eq!(store.ensure_main_console().unwrap().provider, "auto");
    store
        .append_message(
            crate::threads::MAIN_CONSOLE_THREAD_ID,
            crate::threads::NewMessage {
                id: Some("msg_secret".into()),
                role: "user".into(),
                content: "PRIVATE_MAIN_CONSOLE_TURN".into(),
                finish_reason: None,
                partial: false,
            },
            chrono::Utc::now(),
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);

    let upstream = spawn_upstream(completion("pong", json!({"total_tokens": 3})));
    let service = Arc::new(HarnessService::from_config(config_for(
        &upstream.base_url,
        IO_TIMEOUT,
    )));

    // Stateless caller omitting `thread_id`: no Main Console history leaks in.
    let standalone = post_with_sessions(&service, Some(&sessions), &prompt_body("bonsai"));
    assert_eq!(standalone.status, 200);
    let msgs = upstream_messages(&upstream, 0);
    assert!(!msgs.iter().any(|m| m["content"]
        .as_str()
        .unwrap_or_default()
        .contains("PRIVATE_MAIN_CONSOLE_TURN")));
    assert_eq!(msgs.len(), 2);

    // The native harness takes a concrete target even when the console routes automatically.
    let body = json!({
        "target": DEFAULT_HARNESS_TARGET,
        "model": DEFAULT_BONSAI_MODEL,
        "prompt": "follow up",
        "thread_id": "main-console"
    })
    .to_string();
    let resp = post_with_sessions(&service, Some(&sessions), body.as_bytes());
    assert_eq!(resp.status, 200);
    let msgs = upstream_messages(&upstream, 1);
    assert_eq!(msgs[0]["role"], "system");
    assert!(msgs[0]["content"].as_str().unwrap()
        .contains("FW and Fleet Watch refer to this Fleet Watch workspace."));
    assert_eq!(msgs.last().unwrap()["content"], "follow up");
    assert!(msgs
        .iter()
        .any(|m| m["content"] == "PRIVATE_MAIN_CONSOLE_TURN"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn frozen_context_reserved_before_native_thread_history() {
    let dir = temp_sessions_dir("frozen-budget");
    let store = crate::threads::ThreadStore::open(&dir).unwrap();
    let now = chrono::Utc::now();
    let project = json!({"id":"demo","name":"Demo","rules":[{"enabled":true,"text":"Run checks"}]});
    std::fs::write(dir.join("projects.json"), json!([project]).to_string()).unwrap();
    store
        .create_thread(
            crate::threads::NewThread {
                id: Some("thr_frozen".into()),
                title: "Frozen".into(),
                provider: "bonsai".into(),
                model: DEFAULT_BONSAI_MODEL.into(),
                project_id: Some("demo".into()),
            },
            now,
        )
        .unwrap();
    store
        .append_message(
            "thr_frozen",
            crate::threads::NewMessage {
                id: Some("previous".into()),
                role: "user".into(),
                content: "previous turn".into(),
                finish_reason: None,
                partial: false,
            },
            now,
        )
        .unwrap();
    let sessions = crate::runner::SessionService::without_runner(store);
    let frozen =
        crate::frozen_context::Store::new(crate::project_rules::Source(dir, Default::default()));
    let service = HarnessService::from_config(config_for("http://127.0.0.1:1234", IO_TIMEOUT))
        .with_frozen_context(frozen);
    let prepare = |budget| {
        let body = json!({"target":"bonsai","model":DEFAULT_BONSAI_MODEL,"prompt":"question",
            "system":"caller","thread_id":"thr_frozen","max_context_bytes":budget});
        service.prepare_with_sessions(body.to_string().as_bytes(), Some(&sessions))
    };
    let full = prepare(DEFAULT_THREAD_CONTEXT_BYTES)
        .ok()
        .unwrap()
        .request
        .messages;
    assert_eq!(full[0].role, ChatRole::System);
    assert!(full[0].content.contains("Run checks") && full[0].content.ends_with("caller"));
    assert_eq!(full[1], ChatMessage::user("previous turn"));
    let minimum = full[0].content.len() + "question".len();
    let bounded = prepare(minimum).ok().unwrap().request.messages;
    assert_eq!(
        bounded,
        vec![full[0].clone(), ChatMessage::user("question")]
    );
    assert_eq!(prepare(minimum - 1).err().unwrap().status, 400);
}
