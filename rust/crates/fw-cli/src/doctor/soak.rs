#[cfg(target_os = "linux")]
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::config_check::skill_root;
use super::sync_stream;
use super::types::{Check, CheckState, DoctorInputs, DoctorOutcome};
use super::{
    DOCTOR_SCHEMA_VERSION, SOAK_CHECK_SCHEMA, SOAK_HTTP_CONNECT_TIMEOUT_SECS,
    SOAK_HTTP_READ_TIMEOUT_SECS, outcome_of,
};
use crate::path_safety;
use crate::redact;
use crate::status::MAX_SOURCE_BYTES;

const SOAK_LOCAL_API_MAX_BYTES: usize = 64 * 1024;
const SOAK_HTTP_MAX_RESPONSE_BYTES: usize = 256 * 1024;
pub(super) const SOAK_LATENCY_SAMPLE_COUNT: usize = 5;
const SOAK_MAX_IDLE_P95_LATENCY_MS: u64 = 250;
const SOAK_MAX_IDLE_SINGLE_RESPONSE_MS: u64 = 1_000;
const SOAK_BYTES_PER_KIB: u64 = 1_024;
const SOAK_BYTES_PER_MIB: u64 = 1_024 * 1_024;
const SOAK_MAX_DAEMON_RSS_MIB: u64 = 128;
const SOAK_MAX_DAEMON_RSS_BYTES: u64 = SOAK_MAX_DAEMON_RSS_MIB * SOAK_BYTES_PER_MIB;

fn loopback_http_probe(
    port: u16,
    method: &str,
    path: &str,
    bearer_token: Option<&str>,
    body: &[u8],
) -> Result<(u16, Value, Duration), &'static str> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let started = Instant::now();
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(SOAK_HTTP_CONNECT_TIMEOUT_SECS))
            .map_err(|_| "daemon_http_connect_failed")?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(SOAK_HTTP_READ_TIMEOUT_SECS)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(SOAK_HTTP_READ_TIMEOUT_SECS)));

    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Cli);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n{trace_headers}"
    );
    if let Some(tok) = bearer_token {
        req.push_str(&format!("Authorization: Bearer {tok}\r\n"));
    }
    if matches!(method, "POST" | "PUT" | "PATCH") {
        req.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    stream
        .write_all(&bytes)
        .map_err(|_| "daemon_http_write_failed")?;

    let mut raw = Vec::new();
    stream
        .take(SOAK_HTTP_MAX_RESPONSE_BYTES as u64)
        .read_to_end(&mut raw)
        .map_err(|_| "daemon_http_read_failed")?;
    let elapsed = started.elapsed();

    let text = String::from_utf8(raw).map_err(|_| "daemon_http_non_utf8")?;
    let (head, body_str) = text
        .split_once("\r\n\r\n")
        .ok_or("daemon_http_invalid_framing")?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or("daemon_http_invalid_status")?;
    let parsed: Value = serde_json::from_str(body_str).map_err(|_| "daemon_http_invalid_json")?;
    trace.set_success(status < 400);
    Ok((status, parsed, elapsed))
}

fn has_valid_schema_version(body: &Value) -> bool {
    body.get("schema_version")
        .and_then(Value::as_u64)
        .is_some_and(|v| v == u64::from(DOCTOR_SCHEMA_VERSION))
}

/// Nearest-rank percentile, the same definition the daemon's telemetry uses.
pub(super) fn soak_percentile_ms(sorted_ms: &[u64], numerator: usize, denominator: usize) -> u64 {
    if sorted_ms.is_empty() {
        return 0;
    }
    let rank = (sorted_ms.len() * numerator).div_ceil(denominator).max(1);
    sorted_ms[rank - 1]
}

#[cfg(target_os = "windows")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = fw_core::child_env::command(
        fw_core::windows_host::system_tool("tasklist.exe").ok()?,
        fw_core::child_env::Child::Tool,
    )
    .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
    .output()
    .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let row = text.lines().find(|l| !l.trim().is_empty())?;
    let mem_field = row.trim().rsplit("\",\"").next()?.trim_matches('"');
    let digits: String = mem_field.chars().filter(char::is_ascii_digit).collect();
    let kib = digits.parse::<u64>().ok()?;
    Some(kib.saturating_mul(SOAK_BYTES_PER_KIB))
}

#[cfg(target_os = "linux")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let status = fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kib = rest.split_whitespace().next()?.parse::<u64>().ok()?;
            return Some(kib.saturating_mul(SOAK_BYTES_PER_KIB));
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn read_process_rss_bytes(pid: u32) -> Option<u64> {
    let output = fw_core::child_env::command("ps", fw_core::child_env::Child::Tool)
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
    Some(kib.saturating_mul(SOAK_BYTES_PER_KIB))
}

fn probe_idle_latency(port: u16, token: &str, metrics: &mut Value) -> Check {
    let mut latencies_ms = Vec::with_capacity(SOAK_LATENCY_SAMPLE_COUNT * 2);
    let mut latency_failed = false;
    for _ in 0..SOAK_LATENCY_SAMPLE_COUNT {
        match loopback_http_probe(port, "GET", "/v1/health", None, b"") {
            Ok((200, _, elapsed)) => {
                latencies_ms.push(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
            }
            _ => {
                latency_failed = true;
                break;
            }
        }
        match loopback_http_probe(port, "GET", "/v1/status", Some(token), b"") {
            Ok((200, _, elapsed)) => {
                latencies_ms.push(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX));
            }
            _ => {
                latency_failed = true;
                break;
            }
        }
    }
    if latency_failed || latencies_ms.is_empty() {
        return Check::new("idle_latency", CheckState::Blocked, "latency_probe_failed");
    }
    latencies_ms.sort_unstable();
    let min_ms = *latencies_ms.first().unwrap_or(&0);
    let p50_ms = soak_percentile_ms(&latencies_ms, 50, 100);
    let p95_ms = soak_percentile_ms(&latencies_ms, 95, 100);
    let max_ms = *latencies_ms.last().unwrap_or(&0);
    metrics["latency_ms"] = json!({
        "samples": latencies_ms.len(),
        "min_ms": min_ms,
        "p50_ms": p50_ms,
        "p95_ms": p95_ms,
        "max_ms": max_ms,
        "max_p95_ms": SOAK_MAX_IDLE_P95_LATENCY_MS,
        "max_single_ms": SOAK_MAX_IDLE_SINGLE_RESPONSE_MS,
    });
    if p95_ms <= SOAK_MAX_IDLE_P95_LATENCY_MS && max_ms <= SOAK_MAX_IDLE_SINGLE_RESPONSE_MS {
        Check::new("idle_latency", CheckState::Ok, "within_bounds")
    } else {
        Check::new("idle_latency", CheckState::Blocked, "latency_bound_exceeded")
            .details(metrics["latency_ms"].clone())
    }
}

fn probe_daemon_rss(
    root: &Path,
    daemon_dir: &Path,
    local_api: &Value,
    metrics: &mut Value,
) -> Check {
    let status_pid = path_safety::read_bytes_safe(
        &daemon_dir.join("status.json"),
        Some(root),
        MAX_SOURCE_BYTES,
    )
    .ok()
    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
    .and_then(|v| v.get("pid").and_then(Value::as_u64))
    .and_then(|p| u32::try_from(p).ok());
    let daemon_pid = local_api
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|p| u32::try_from(p).ok())
        .or(status_pid);

    match daemon_pid.and_then(read_process_rss_bytes) {
        Some(rss_bytes) if rss_bytes > 0 => {
            let rss_mib =
                ((rss_bytes as f64 / SOAK_BYTES_PER_MIB as f64) * 100.0).round() / 100.0;
            metrics["rss_bytes"] = json!(rss_bytes);
            metrics["rss_mib"] = json!(rss_mib);
            if rss_bytes <= SOAK_MAX_DAEMON_RSS_BYTES {
                Check::new("memory_footprint", CheckState::Ok, "within_bounds")
            } else {
                Check::new("memory_footprint", CheckState::Blocked, "rss_bound_exceeded")
                    .details(json!({"rss_mib": rss_mib, "max_rss_mib": SOAK_MAX_DAEMON_RSS_MIB}))
            }
        }
        _ => Check::new("memory_footprint", CheckState::Warn, "rss_unavailable"),
    }
}

pub fn run_soak_check(inputs: &DoctorInputs) -> DoctorOutcome {
    let observed_at = inputs.now.to_rfc3339();
    let mut checks = Vec::new();
    let mut metrics = json!({
        "rss_bytes": Value::Null,
        "rss_mib": Value::Null,
        "max_rss_mib": SOAK_MAX_DAEMON_RSS_MIB,
        "latency_ms": Value::Null,
    });

    let root = match skill_root(&inputs.skill_dir) {
        Ok(r) => r,
        Err(code) => {
            checks.push(
                Check::new("skill_dir", CheckState::Blocked, code).fix(
                    "Pass --skill-dir with the Fleet Watch data folder, or set FW_SKILL_DIR.",
                ),
            );
            return build_soak_outcome(checks, metrics, &observed_at);
        }
    };

    let daemon_dir = root.join("daemon");
    let local_api_path = daemon_dir.join("local-api.json");
    let local_api: Value = match path_safety::read_bytes_safe(
        &local_api_path,
        Some(&root),
        SOAK_LOCAL_API_MAX_BYTES,
    )
    .map_err(|_| "local_api_unreadable")
    .and_then(|bytes| serde_json::from_slice(&bytes).map_err(|_| "local_api_invalid_json"))
    {
        Ok(v) => v,
        Err(code) => {
            checks.push(
                Check::new("daemon_http", CheckState::Blocked, code).fix(
                    "Start fw-daemon with daemon_http.enabled=true so local-api.json is published.",
                ),
            );
            return build_soak_outcome(checks, metrics, &observed_at);
        }
    };

    let Some(port) = local_api
        .get("http_port")
        .and_then(Value::as_u64)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|&p| p > 0)
    else {
        checks.push(Check::new(
            "daemon_http",
            CheckState::Blocked,
            "local_api_port_invalid",
        ));
        return build_soak_outcome(checks, metrics, &observed_at);
    };
    let Some(token) = local_api
        .get("token")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
    else {
        checks.push(Check::new(
            "daemon_http",
            CheckState::Blocked,
            "local_api_token_missing",
        ));
        return build_soak_outcome(checks, metrics, &observed_at);
    };

    // 1. /v1/health (unauthenticated)
    match loopback_http_probe(port, "GET", "/v1/health", None, b"") {
        Ok((200, body, _))
            if has_valid_schema_version(&body) && body["ok"] == Value::Bool(true) =>
        {
            checks.push(Check::new("v1_health", CheckState::Ok, "ok"));
        }
        Ok((code, _, _)) => checks.push(
            Check::new("v1_health", CheckState::Blocked, "unexpected_response")
                .details(json!({"http_status": code})),
        ),
        Err(reason) => checks.push(Check::new("v1_health", CheckState::Blocked, reason)),
    }

    checks.push(sync_stream::probe(port, token));
    // 2. Authenticated schema-versioned core v1 endpoints
    for (component, path, allow_unavailable) in [
        ("v1_status", "/v1/status", false),
        ("v1_threads", "/v1/threads", false),
        ("v1_schedules", "/v1/schedules", true),
        ("v1_rag_policy", "/v1/rag/policy", false),
    ] {
        match loopback_http_probe(port, "GET", path, Some(token), b"") {
            Ok((200, body, _)) if has_valid_schema_version(&body) => {
                checks.push(Check::new(component, CheckState::Ok, "ok"));
            }
            Ok((503, body, _)) if allow_unavailable && has_valid_schema_version(&body) => {
                checks.push(Check::new(
                    component,
                    CheckState::Warn,
                    "endpoint_disabled_schema_valid",
                ));
            }
            Ok((code, _, _)) => checks.push(
                Check::new(component, CheckState::Blocked, "unexpected_response")
                    .details(json!({"http_status": code})),
            ),
            Err(reason) => checks.push(Check::new(component, CheckState::Blocked, reason)),
        }
    }

    // 3. /v1/worktrees auth gate (unauthenticated POST must return 401 with schema_version=1)
    match loopback_http_probe(port, "POST", "/v1/worktrees", None, br"{}") {
        Ok((401, body, _))
            if has_valid_schema_version(&body) && body["error"]["code"] == json!("unauthorized") =>
        {
            checks.push(Check::new("v1_worktrees_auth", CheckState::Ok, "auth_gated"));
        }
        Ok((code, _, _)) => checks.push(
            Check::new("v1_worktrees_auth", CheckState::Blocked, "auth_gate_violated")
                .details(json!({"http_status": code})),
        ),
        Err(reason) => checks.push(Check::new("v1_worktrees_auth", CheckState::Blocked, reason)),
    }

    // 4. Idle latency samples across /v1/health and /v1/status
    checks.push(probe_idle_latency(port, token, &mut metrics));

    // 5. Daemon RSS memory footprint bound
    checks.push(probe_daemon_rss(&root, &daemon_dir, &local_api, &mut metrics));

    build_soak_outcome(checks, metrics, &observed_at)
}

fn build_soak_outcome(checks: Vec<Check>, metrics: Value, observed_at: &str) -> DoctorOutcome {
    let outcome = outcome_of(&checks);
    let ok = outcome != "blocked";
    let doc = json!({
        "schema": SOAK_CHECK_SCHEMA,
        "schema_version": DOCTOR_SCHEMA_VERSION,
        "ok": ok,
        "outcome": outcome,
        "checked_at": observed_at,
        "metrics": metrics,
        "checks": checks.iter().map(|c| c.to_json(observed_at)).collect::<Vec<_>>(),
    });
    let mut lines = vec![format!("soak-check: {outcome}")];
    for c in &checks {
        lines.push(format!(
            "  [{}] {}: {}",
            c.state.as_str(),
            c.component,
            redact::scrub(&c.reason, None)
        ));
    }
    DoctorOutcome {
        exit_code: crate::output::doctor_exit(&checks, ok),
        json_output: doc,
        text_output: lines.join("\n"),
    }
}
