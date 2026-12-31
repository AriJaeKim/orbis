use super::{
    config::token_economics_path,
    paths::default_skills_dirs_from_home,
    *,
};
use crate::{
    harness_api::HarnessConfig,
    http::BearerToken,
    schedules::ScheduleConfig,
    storage::{lock, tests::temp_root},
    t3_quota::T3QuotaConfig,
    worktrees::WorktreeConfig,
};
use serde_json::{Value, json};
use std::{
    ffi::OsStr,
    fs,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const CONFIG_FILE: &str = "config.json";

mod bundled_ui;
mod coach_tick;
mod configuration;
mod delegate_runner;
mod schedules;
mod staging;
mod web_host;
mod worktrees;

const HTTP_EXCHANGE_READ_CHUNK_BYTES: usize = 1024;
const HTTP_HEADER_TERMINATOR: &[u8] = b"\r\n\r\n";

/// Returns `true` once `raw` contains complete HTTP/1.1 response headers and (for
/// non-`HEAD` responses declaring `Content-Length`) at least that many body bytes.
fn has_complete_http_response(raw: &[u8], is_head: bool) -> bool {
    let Some(sep) = raw
        .windows(HTTP_HEADER_TERMINATOR.len())
        .position(|window| window == HTTP_HEADER_TERMINATOR)
    else {
        return false;
    };
    if is_head {
        return true;
    }
    let head = String::from_utf8_lossy(&raw[..sep]);
    let content_length = head.lines().skip(1).find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.trim().eq_ignore_ascii_case("content-length") {
            value.trim().parse::<usize>().ok()
        } else {
            None
        }
    });
    let body = &raw[sep + HTTP_HEADER_TERMINATOR.len()..];
    match content_length {
        Some(expected) => body.len() >= expected,
        None => true,
    }
}

/// Reads one HTTP/1.1 response to EOF, tolerating a peer reset only after a complete
/// HTTP response has already been received.
fn read_http_response_bytes(stream: &mut std::net::TcpStream, is_head: bool) -> Vec<u8> {
    use std::io::Read as _;
    let mut raw = Vec::new();
    let mut buf = [0u8; HTTP_EXCHANGE_READ_CHUNK_BYTES];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                ) && has_complete_http_response(&raw, is_head) =>
            {
                break;
            }
            Err(e) => panic!("HTTP response read failed after {} bytes: {e}", raw.len()),
        }
    }
    raw
}

/// One HTTP/1.1 exchange against the live listener; returns (status, JSON body).
fn http_exchange(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &str,
) -> (u16, Value) {
    use std::io::Write as _;
    let mut stream = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    // Send one complete request so the timed exchange does not wait for tiny TCP segments.
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).unwrap();
    let raw = read_http_response_bytes(&mut stream, method.eq_ignore_ascii_case("HEAD"));
    let text = String::from_utf8_lossy(&raw);
    let status = text
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap();
    let json = text
        .split_once("\r\n\r\n")
        .and_then(|(_, b)| serde_json::from_str(b).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

#[test]
fn complete_http_response_detection_distinguishes_truncated_from_complete() {
    assert!(!has_complete_http_response(b"HTTP/1.1 401 Unauth", false));
    assert!(!has_complete_http_response(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 10\r\n\r\n{\"a\":",
        false
    ));
    assert!(has_complete_http_response(
        b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 9\r\n\r\n{\"a\":123}",
        false
    ));
    assert!(has_complete_http_response(
        b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n",
        true
    ));
    assert!(has_complete_http_response(
        b"HTTP/1.1 304 Not Modified\r\nETag: \"abc\"\r\n\r\n",
        false
    ));
}

/// How long a live-daemon test waits for the daemon before it gives up.
const LIVE_DAEMON_DEADLINE: Duration = Duration::from_secs(30);
/// Pause between two looks at a live daemon's state.
const LIVE_DAEMON_POLL: Duration = Duration::from_millis(20);

/// Runs the real daemon loop in `dir` with `options` (which must turn the HTTP API
/// on), waits for the published listener, hands its port and bearer token to
/// `exercise`, then stops the loop and checks that it finished cleanly.
fn with_live_daemon<T>(dir: &Path, options: Options, exercise: impl FnOnce(u16, &str) -> T) -> T {
    let descriptor = if options.shared_state {
        "local-api.staging.json"
    } else {
        "local-api.json"
    };
    let stop = Arc::new(AtomicBool::new(false));
    let handle = {
        let (dir, stop) = (dir.to_path_buf(), Arc::clone(&stop));
        thread::spawn(move || {
            run_with_options(
                &dir,
                Duration::from_secs(1),
                &stop,
                || Ok(json!({})),
                &options,
            )
        })
    };
    let deadline = Instant::now() + LIVE_DAEMON_DEADLINE;
    let endpoint = loop {
        let parsed = std::fs::read(dir.join(descriptor))
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .filter(|v| v["http_port"].is_u64() && v["token"].is_string());
        if let Some(v) = parsed {
            break v;
        }
        assert!(
            !handle.is_finished(),
            "daemon exited before publishing the API"
        );
        assert!(Instant::now() < deadline, "local-api.json never published");
        thread::sleep(LIVE_DAEMON_POLL);
    };
    let port = u16::try_from(endpoint["http_port"].as_u64().unwrap()).unwrap();
    let result = exercise(port, endpoint["token"].as_str().unwrap());
    stop.store(true, Ordering::Relaxed);
    assert_eq!(handle.join().unwrap().unwrap(), RunOutcome::Finished);
    result
}

fn raw_http_request(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: Option<&[u8]>,
) -> (u16, String, String) {
    use std::io::Write;
    use std::net::TcpStream;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
    if let Some(tok) = token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if let Some(bytes) = body {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            bytes.len()
        ));
    }
    req.push_str("Connection: close\r\n\r\n");
    let mut payload = req.into_bytes();
    if let Some(bytes) = body {
        payload.extend_from_slice(bytes);
    }
    stream.write_all(&payload).unwrap();
    let resp = read_http_response_bytes(&mut stream, method.eq_ignore_ascii_case("HEAD"));
    let text = String::from_utf8(resp).unwrap();
    let (head, resp_body) = text.split_once("\r\n\r\n").unwrap();
    let status = head
        .lines()
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse::<u16>()
        .unwrap();
    (status, head.to_owned(), resp_body.to_owned())
}

fn raw_http_get(port: u16, path: &str, token: Option<&str>) -> (u16, String, String) {
    raw_http_request(port, "GET", path, token, None)
}
