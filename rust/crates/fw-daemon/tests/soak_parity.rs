#![forbid(unsafe_code)]

use chrono::Utc;
use fw_daemon::{
    auto_policy::AutoPolicyStore,
    http::{BearerToken, SCHEMA_VERSION, Snapshot, route_with_web_host, route_with_web_host_and_auto_stores},
    live_status,
    native_harness::{
        DEFAULT_QWEN4_LOCAL_MODEL, LoopbackHttpConfig, LoopbackHttpTransport,
        NativeHarnessRunner,
    },
    runtime::{Options, run_with_options},
    service,
    web_host_routes::{HarnessPromptExecutor, LoopbackPromptEndpoint, WebHostConfig},
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// Canonical v1 HTTP schema version expected across daemon endpoints.
const EXPECTED_SCHEMA_VERSION: u64 = SCHEMA_VERSION as u64;
/// Poll cadence used by the in-process daemon during soak-parity verification.
const DAEMON_POLL_INTERVAL_MS: u64 = 50;
/// Maximum time to wait for a newly launched daemon to publish its live status.
const DAEMON_READY_TIMEOUT_SECS: u64 = 5;
/// Grace period when stopping a spawned daemon binary during test teardown.
const DAEMON_STOP_TIMEOUT_SECS: u64 = 2;
/// Maximum time a daemon CLI invocation (`--start`, `--stop`) may take.
const DAEMON_CLI_TIMEOUT_SECS: u64 = 10;
/// Per-request loopback HTTP read timeout.
const HTTP_READ_TIMEOUT_SECS: u64 = 5;
/// Timeout for loopback OpenAI-compatible mock inference requests.
const LOOPBACK_INFERENCE_TIMEOUT_SECS: u64 = 5;
/// Number of idle round-trip samples collected per endpoint for latency bounds.
const IDLE_LATENCY_SAMPLE_COUNT: usize = 10;
/// Upper bound on p95 idle loopback response latency in milliseconds.
const MAX_IDLE_P95_LATENCY_MS: u64 = 250;
/// Upper bound on any single idle loopback response latency in milliseconds.
const MAX_IDLE_SINGLE_RESPONSE_MS: u64 = 1_000;
/// Bytes per KiB for OS memory unit conversion.
const BYTES_PER_KIB: u64 = 1_024;
/// Bytes per MiB for OS memory unit conversion and reporting.
const BYTES_PER_MIB: u64 = 1_024 * 1_024;
/// Upper bound on idle `fw-daemon` resident memory footprint in MiB (generous for debug builds).
const MAX_DAEMON_RSS_MIB: u64 = 128;
/// Upper bound on idle `fw-daemon` resident memory footprint in bytes.
const MAX_DAEMON_RSS_BYTES: u64 = MAX_DAEMON_RSS_MIB * BYTES_PER_MIB;
/// Delay between readiness polling iterations in milliseconds.
const READY_POLL_SLEEP_MS: u64 = 10;
/// Valid test Bearer token length (>= MIN_TOKEN_LEN = 32).
const TEST_BEARER_TOKEN: &str = "soak-parity-verifier-bearer-token-0123456789";

struct TempState {
    root: PathBuf,
    daemon_dir: PathBuf,
    stop_binary_on_drop: bool,
}

impl TempState {
    fn new(prefix: &str, stop_binary_on_drop: bool) -> Self {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).expect("OS RNG for temp state dir");
        let base = std::env::temp_dir();
        #[cfg(target_os = "macos")]
        let base = fs::canonicalize(base).expect("canonical temp dir");
        let root = base.join(format!("{prefix}-{}", hex::encode(id)));
        let daemon_dir = root.join("daemon");
        fs::create_dir_all(&daemon_dir).expect("create temp daemon dir");
        Self {
            root,
            daemon_dir,
            stop_binary_on_drop,
        }
    }
}

impl Drop for TempState {
    fn drop(&mut self) {
        if self.stop_binary_on_drop {
            let _ = service::stop(&self.daemon_dir, Duration::from_secs(DAEMON_STOP_TIMEOUT_SECS));
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn daemon_binary() -> PathBuf {
    std::env::var_os("FW_TEST_DAEMON_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_fw-daemon")))
}

fn run_daemon_cli(dir: &Path, action: &str) -> (Option<i32>, Value) {
    let mut cmd = Command::new(daemon_binary());
    cmd.args([action, "--json", "--state-dir"]).arg(dir);
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let _ = tx.send(cmd.output());
    });
    let output = rx
        .recv_timeout(Duration::from_secs(DAEMON_CLI_TIMEOUT_SECS))
        .expect("fw-daemon CLI timed out")
        .expect("spawn fw-daemon CLI");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 CLI output");
    let value: Value = serde_json::from_str(stdout.trim()).expect("valid JSON CLI output");
    (output.status.code(), value)
}

fn wait_until(mut predicate: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(DAEMON_READY_TIMEOUT_SECS);
    while !predicate() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fw-daemon readiness after {DAEMON_READY_TIMEOUT_SECS}s"
        );
        thread::sleep(Duration::from_millis(READY_POLL_SLEEP_MS));
    }
}

fn http_exchange(
    port: u16,
    method: &str,
    path: &str,
    extra_headers: &str,
    body: &[u8],
) -> (u16, Value, Duration) {
    let started = Instant::now();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback daemon");
    stream
        .set_read_timeout(Some(Duration::from_secs(HTTP_READ_TIMEOUT_SECS)))
        .expect("set read timeout");
    let mut raw = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra_headers}");
    if matches!(method, "POST" | "PUT" | "PATCH") {
        raw.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    raw.push_str("\r\n");
    let mut bytes = raw.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).expect("write HTTP request");

    let mut out = Vec::new();
    stream.read_to_end(&mut out).expect("read HTTP response");
    let elapsed = started.elapsed();
    let text = String::from_utf8(out).expect("UTF-8 HTTP response");
    let (head, body_str) = text.split_once("\r\n\r\n").expect("valid HTTP framing");
    let status = head
        .lines()
        .next()
        .expect("HTTP status line")
        .split_whitespace()
        .nth(1)
        .expect("HTTP status code")
        .parse::<u16>()
        .expect("numeric HTTP status code");
    let json_body: Value = serde_json::from_str(body_str).expect("JSON HTTP response body");
    (status, json_body, elapsed)
}

fn assert_schema_version(path: &str, body: &Value) {
    assert_eq!(
        body["schema_version"].as_u64(),
        Some(EXPECTED_SCHEMA_VERSION),
        "endpoint {path} must return schema_version={EXPECTED_SCHEMA_VERSION}, got: {body}"
    );
}

fn spawn_mock_openai_loopback_server(
    reply_text: &str,
    model_name: &str,
) -> (u16, mpsc::Receiver<String>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock loopback server");
    let port = listener.local_addr().expect("mock server addr").port();
    let reply = reply_text.to_owned();
    let model = model_name.to_owned();
    let (tx, rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept loopback inference request");
        stream
            .set_read_timeout(Some(Duration::from_secs(HTTP_READ_TIMEOUT_SECS)))
            .expect("set mock read timeout");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut header_end = None;
        let mut content_length = 0usize;
        loop {
            let n = stream.read(&mut chunk).expect("read mock request");
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let head_str = String::from_utf8_lossy(&buf[..pos]);
                for line in head_str.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_length = v.trim().parse::<usize>().unwrap_or(0);
                    }
                }
                header_end = Some(pos + 4);
            }
            if let Some(start) = header_end
                && buf.len() >= start + content_length
            {
                break;
            }
        }
        let captured = header_end
            .map(|start| String::from_utf8_lossy(&buf[start..]).into_owned())
            .unwrap_or_default();
        let _ = tx.send(captured);

        let payload = serde_json::to_vec(&json!({
            "id": "chatcmpl-soak-parity",
            "object": "chat.completion",
            "model": model,
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": reply },
                "finish_reason": "stop"
            }]
        }))
        .expect("serialize mock completion");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        stream
            .write_all(response.as_bytes())
            .expect("write mock headers");
        stream.write_all(&payload).expect("write mock body");
    });
    (port, rx, handle)
}

#[cfg(target_os = "windows")]
fn measure_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout);
    let row = line.lines().find(|l| !l.trim().is_empty())?;
    // CSV format: "image.exe","1234","Console","1","12,345 K" (thousands comma inside quotes)
    let mem_field = row.trim().rsplit("\",\"").next()?.trim_matches('"');
    let digits: String = mem_field.chars().filter(char::is_ascii_digit).collect();
    let kib = digits.parse::<u64>().ok()?;
    Some(kib.saturating_mul(BYTES_PER_KIB))
}

#[cfg(target_os = "linux")]
fn measure_process_rss_bytes(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kib.saturating_mul(BYTES_PER_KIB));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn measure_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let kib = String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u64>()
        .ok()?;
    Some(kib.saturating_mul(BYTES_PER_KIB))
}

/// Nearest-rank percentile, the same definition the daemon's telemetry uses.
fn percentile_ms(sorted_ms: &[u64], numerator: usize, denominator: usize) -> u64 {
    if sorted_ms.is_empty() {
        return 0;
    }
    let rank = (sorted_ms.len() * numerator).div_ceil(denominator).max(1);
    sorted_ms[rank - 1]
}

#[test]
fn soak_parity_core_v1_endpoints_and_worktrees_auth_gate() {
    let state = TempState::new("fw-soak-parity-http", false);
    fs::write(
        state.root.join("config.json"),
        serde_json::to_vec(&json!({
            "daemon_http": { "enabled": true },
            "daemon_schedules": { "enabled": true },
            "daemon_web_host": { "enabled": true }
        }))
        .expect("serialize test config"),
    )
    .expect("write config.json");

    let options = Options::for_daemon_dir(&state.daemon_dir).expect("load daemon options");
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::clone(&stop);
    let daemon_dir = state.daemon_dir.clone();
    let handle = thread::spawn(move || {
        run_with_options(
            &daemon_dir,
            Duration::from_millis(DAEMON_POLL_INTERVAL_MS),
            &stop_flag,
            || {
                Ok(json!({
                    "providers": {
                        "claude": { "enabled": true }
                    }
                }))
            },
            &options,
        )
    });

    wait_until(|| live_status(&state.daemon_dir).is_ok());

    let local_api: Value = serde_json::from_slice(
        &fs::read(state.daemon_dir.join("local-api.json")).expect("read local-api.json"),
    )
    .expect("parse local-api.json");
    let port = local_api["http_port"].as_u64().expect("http_port") as u16;
    let token = local_api["token"].as_str().expect("bearer token");
    let bearer = format!("Authorization: Bearer {token}\r\n");

    // 1. /v1/health stays unauthenticated and returns schema_version=1.
    let (status, health, _) = http_exchange(port, "GET", "/v1/health", "", b"");
    assert_eq!(status, 200, "GET /v1/health: {health}");
    assert_schema_version("/v1/health", &health);
    assert_eq!(health["ok"], true);
    assert_eq!(health["service"], "fw-daemon");

    // 2. /v1/status requires auth and returns schema_version=1.
    let (unauth_status, unauth_body, _) = http_exchange(port, "GET", "/v1/status", "", b"");
    assert_eq!(unauth_status, 401, "unauth /v1/status: {unauth_body}");
    assert_schema_version("/v1/status (unauth)", &unauth_body);

    let (status, status_body, _) = http_exchange(port, "GET", "/v1/status", &bearer, b"");
    assert_eq!(status, 200, "GET /v1/status: {status_body}");
    assert_schema_version("/v1/status", &status_body);
    assert!(status_body["status"].is_object());

    // 3. /v1/threads requires auth and returns schema_version=1.
    let (unauth_status, unauth_body, _) = http_exchange(port, "GET", "/v1/threads", "", b"");
    assert_eq!(unauth_status, 401, "unauth /v1/threads: {unauth_body}");
    assert_schema_version("/v1/threads (unauth)", &unauth_body);

    let (status, threads_body, _) = http_exchange(port, "GET", "/v1/threads", &bearer, b"");
    assert_eq!(status, 200, "GET /v1/threads: {threads_body}");
    assert_schema_version("/v1/threads", &threads_body);
    assert!(threads_body["threads"].is_array());

    // 4. /v1/schedules requires auth and returns schema_version=1.
    let (unauth_status, unauth_body, _) = http_exchange(port, "GET", "/v1/schedules", "", b"");
    assert_eq!(unauth_status, 401, "unauth /v1/schedules: {unauth_body}");
    assert_schema_version("/v1/schedules (unauth)", &unauth_body);

    let (status, schedules_body, _) = http_exchange(port, "GET", "/v1/schedules", &bearer, b"");
    assert_eq!(status, 200, "GET /v1/schedules: {schedules_body}");
    assert_schema_version("/v1/schedules", &schedules_body);
    assert!(schedules_body["schedules"].is_array());
    assert!(schedules_body["counts"].is_object());

    // 5. /v1/rag/policy requires auth and returns schema_version=1.
    let (unauth_status, unauth_body, _) = http_exchange(port, "GET", "/v1/rag/policy", "", b"");
    assert_eq!(unauth_status, 401, "unauth /v1/rag/policy: {unauth_body}");
    assert_schema_version("/v1/rag/policy (unauth)", &unauth_body);

    let (status, rag_body, _) = http_exchange(port, "GET", "/v1/rag/policy", &bearer, b"");
    assert_eq!(status, 200, "GET /v1/rag/policy: {rag_body}");
    assert_schema_version("/v1/rag/policy", &rag_body);
    assert_eq!(
        rag_body["policy"]["schema_version"].as_u64(),
        Some(EXPECTED_SCHEMA_VERSION)
    );

    // 6. /v1/worktrees is strictly auth-gated before method or body handling.
    let (unauth_post_status, unauth_post_body, _) =
        http_exchange(port, "POST", "/v1/worktrees", "", br"{}");
    assert_eq!(unauth_post_status, 401);
    assert_schema_version("POST /v1/worktrees (unauth)", &unauth_post_body);
    assert_eq!(unauth_post_body["error"]["code"], "unauthorized");

    let (unauth_get_status, unauth_get_body, _) =
        http_exchange(port, "GET", "/v1/worktrees", "", b"");
    assert_eq!(unauth_get_status, 401);
    assert_schema_version("GET /v1/worktrees (unauth)", &unauth_get_body);
    assert_eq!(unauth_get_body["error"]["code"], "unauthorized");

    let (auth_get_status, auth_get_body, _) =
        http_exchange(port, "GET", "/v1/worktrees", &bearer, b"");
    assert_eq!(auth_get_status, 503);
    assert_schema_version("GET /v1/worktrees (auth)", &auth_get_body);
    assert_eq!(auth_get_body["error"]["code"], "worktrees_unavailable");

    let (auth_post_status, auth_post_body, _) =
        http_exchange(port, "POST", "/v1/worktrees", &bearer, br"{}");
    assert_eq!(auth_post_status, 503);
    assert_schema_version("POST /v1/worktrees (auth, disabled)", &auth_post_body);
    assert_eq!(auth_post_body["error"]["code"], "worktrees_unavailable");

    stop.store(true, Ordering::Relaxed);
    handle
        .join()
        .expect("daemon thread join")
        .expect("daemon exited cleanly");
}

#[test]
fn soak_parity_api_prompt_casual_chat_skips_rag_and_uses_loopback_fallback() {
    let (mock_port, captured_rx, mock_handle) = spawn_mock_openai_loopback_server(
        "hello from loopback",
        DEFAULT_QWEN4_LOCAL_MODEL,
    );
    let loopback_url = format!("http://127.0.0.1:{mock_port}");

    let runner = Arc::new(NativeHarnessRunner::with_transport(
        LoopbackHttpTransport::new(LoopbackHttpConfig {
            connect_timeout: Duration::from_secs(LOOPBACK_INFERENCE_TIMEOUT_SECS),
            write_timeout: Duration::from_secs(LOOPBACK_INFERENCE_TIMEOUT_SECS),
            read_timeout: Duration::from_secs(LOOPBACK_INFERENCE_TIMEOUT_SECS),
            ..LoopbackHttpConfig::default()
        }),
    ));
    let exec = Arc::new(HarnessPromptExecutor::loopback_only(
        vec![LoopbackPromptEndpoint::new(
            "qwen4",
            loopback_url,
            DEFAULT_QWEN4_LOCAL_MODEL,
        )],
        runner,
    ));
    let web_cfg = WebHostConfig::new().with_prompt_executor(exec);

    let status_doc = json!({
        "providers": {
            "claude": { "enabled": true, "pacing": { "decision": "hold" } },
            "codex": { "enabled": false },
            "gemini": { "enabled": false }
        }
    });
    let providers_doc = json!({
        "claude": { "enabled": true },
        "codex": { "enabled": false },
        "gemini": { "enabled": false }
    });
    let snap = Snapshot {
        status: &status_doc.into(),
        providers: &providers_doc,
    };
    let token = BearerToken::new(TEST_BEARER_TOKEN).expect("valid test bearer token");
    let now = Utc::now();

    let payload = serde_json::to_vec(&json!({
        "prompt": "hi there",
        "provider": "auto",
        // Exercise the casual-chat skip decision with retrieval enabled for this request.
        "rag_auto_inject": true
    }))
    .expect("serialize prompt payload");

    let build_post = |auth_header: &str| {
        let mut req = format!(
            "POST /v1/prompt HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth_header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            payload.len()
        )
        .into_bytes();
        req.extend_from_slice(&payload);
        req
    };

    // Unauthenticated request is rejected with schema-versioned 401.
    let unauth_resp = route_with_web_host(&build_post(""), &snap, &web_cfg, Some(&token), now);
    assert_eq!(unauth_resp.status, 401);
    let unauth_json: Value =
        serde_json::from_slice(&unauth_resp.body).expect("unauth /v1/prompt JSON");
    assert_schema_version("POST /v1/prompt (unauth)", &unauth_json);
    assert_eq!(unauth_json["error"]["code"], "unauthorized");

    // Authenticated casual-chat request skips RAG and routes via loopback fallback.
    let auth_header = format!("Authorization: Bearer {TEST_BEARER_TOKEN}\r\n");
    let state = TempState::new("soak-prompt", false);
    let policy = AutoPolicyStore::new(&state.daemon_dir);
    let submit = || route_with_web_host_and_auto_stores(
        &build_post(&auth_header), &snap, &web_cfg, Some(&policy), None, Some(&token), now,
    );
    let sentinel = state.daemon_dir.join("ESTOP");
    fs::write(&sentinel, []).unwrap();
    let paused = submit();
    assert_eq!(paused.status, 503);
    assert_eq!(serde_json::from_slice::<Value>(&paused.body).unwrap()["error"]["code"], "estop_active");
    assert!(captured_rx.try_recv().is_err());
    fs::remove_file(sentinel).unwrap();
    let ok_resp = submit();
    assert_eq!(ok_resp.status, 200);
    let ok_json: Value = serde_json::from_slice(&ok_resp.body).expect("ok /v1/prompt JSON");
    assert_eq!(ok_json["ok"], true, "{ok_json}");
    assert_eq!(ok_json["provider"], "qwen4", "{ok_json}");
    assert_eq!(ok_json["model"], DEFAULT_QWEN4_LOCAL_MODEL);
    assert_eq!(ok_json["reply"], "hello from loopback");
    assert_eq!(ok_json["auto_classification"]["routed_tier"], "local");
    assert_eq!(ok_json["rag"]["rag_engine"], "none", "{ok_json}");
    assert_eq!(ok_json["rag"]["rag_status"], "skipped", "{ok_json}");
    assert_eq!(ok_json["rag"]["rag_hits"], 0, "{ok_json}");
    assert_eq!(ok_json["rag"]["injected_bytes"], 0, "{ok_json}");

    let forwarded_body = captured_rx
        .recv_timeout(Duration::from_secs(HTTP_READ_TIMEOUT_SECS))
        .expect("captured loopback inference payload");
    assert!(
        forwarded_body.contains("hi there"),
        "expected user prompt in loopback body: {forwarded_body}"
    );
    assert!(
        !forwarded_body.contains("[Retrieved Context"),
        "casual chat must not inject RAG context: {forwarded_body}"
    );

    mock_handle.join().expect("mock loopback server join");
}

#[test]
fn soak_parity_daemon_memory_footprint_and_idle_latency_bounds() {
    let state = TempState::new("fw-soak-parity-metrics", true);
    fs::write(
        state.root.join("config.json"),
        serde_json::to_vec(&json!({
            "daemon_http": { "enabled": true }
        }))
        .expect("serialize metrics config"),
    )
    .expect("write config.json");

    let (code, started) = run_daemon_cli(&state.daemon_dir, "--start");
    assert_eq!(code, Some(0), "fw-daemon --start failed: {started}");
    assert_eq!(started["outcome"], "ready");
    let pid = started["daemon"]["pid"]
        .as_u64()
        .expect("daemon pid in --start output") as u32;

    wait_until(|| state.daemon_dir.join("local-api.json").is_file());
    let local_api: Value = serde_json::from_slice(
        &fs::read(state.daemon_dir.join("local-api.json")).expect("read local-api.json"),
    )
    .expect("parse local-api.json");
    let port = local_api["http_port"].as_u64().expect("http_port") as u16;
    let token = local_api["token"].as_str().expect("bearer token");
    let bearer = format!("Authorization: Bearer {token}\r\n");

    let mut latencies_ms = Vec::with_capacity(IDLE_LATENCY_SAMPLE_COUNT * 2);
    for _ in 0..IDLE_LATENCY_SAMPLE_COUNT {
        let (health_code, health_body, health_elapsed) =
            http_exchange(port, "GET", "/v1/health", "", b"");
        assert_eq!(health_code, 200);
        assert_schema_version("/v1/health", &health_body);
        latencies_ms.push(u64::try_from(health_elapsed.as_millis()).unwrap_or(u64::MAX));

        let (status_code, status_body, status_elapsed) =
            http_exchange(port, "GET", "/v1/status", &bearer, b"");
        assert_eq!(status_code, 200);
        assert_schema_version("/v1/status", &status_body);
        latencies_ms.push(u64::try_from(status_elapsed.as_millis()).unwrap_or(u64::MAX));
    }

    latencies_ms.sort_unstable();
    let min_ms = *latencies_ms.first().unwrap_or(&0);
    let p50_ms = percentile_ms(&latencies_ms, 50, 100);
    let p95_ms = percentile_ms(&latencies_ms, 95, 100);
    let max_ms = *latencies_ms.last().unwrap_or(&0);

    let rss_bytes = measure_process_rss_bytes(pid).expect("measure fw-daemon process RSS");
    let rss_mib = rss_bytes as f64 / BYTES_PER_MIB as f64;

    let report = json!({
        "schema": "fleet-watch.soak-parity-report/1",
        "schema_version": EXPECTED_SCHEMA_VERSION,
        "rss_bytes": rss_bytes,
        "rss_mib": (rss_mib * 100.0).round() / 100.0,
        "max_rss_mib": MAX_DAEMON_RSS_MIB,
        "latency_ms": {
            "samples": latencies_ms.len(),
            "min_ms": min_ms,
            "p50_ms": p50_ms,
            "p95_ms": p95_ms,
            "max_ms": max_ms,
            "max_p95_ms": MAX_IDLE_P95_LATENCY_MS,
            "max_single_ms": MAX_IDLE_SINGLE_RESPONSE_MS,
        }
    });
    println!("{report}");

    assert!(
        rss_bytes > 0 && rss_bytes <= MAX_DAEMON_RSS_BYTES,
        "fw-daemon RSS {rss_mib:.2} MiB exceeded bound {MAX_DAEMON_RSS_MIB} MiB (report: {report})"
    );
    assert!(
        p95_ms <= MAX_IDLE_P95_LATENCY_MS,
        "idle p95 latency {p95_ms} ms exceeded bound {MAX_IDLE_P95_LATENCY_MS} ms (report: {report})"
    );
    assert!(
        max_ms <= MAX_IDLE_SINGLE_RESPONSE_MS,
        "idle max latency {max_ms} ms exceeded bound {MAX_IDLE_SINGLE_RESPONSE_MS} ms (report: {report})"
    );

    let (stop_code, _) = run_daemon_cli(&state.daemon_dir, "--stop");
    assert_eq!(stop_code, Some(0), "fw-daemon --stop failed");
}
