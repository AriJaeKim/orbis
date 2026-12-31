//! Unit and loopback integration tests for `fw-hooks`'s `rag_inject` UserPromptSubmit module.

use fw_hooks::rag_inject::{
    evaluate_event, is_trivial_prompt, load_config, load_local_api, parse_config_value,
    parse_loopback_host, run_io, validate_loopback_endpoint, LocalApiEndpoint, CONTEXT_HEADER,
    HOOK_EVENT_USER_PROMPT_SUBMIT, MAX_TIMEOUT_MS, MIN_PROMPT_CHARS, MODULE_NAME, RAG_PROBE_PATH,
    RAG_THREADS_SEARCH_PATH,
};
use serde_json::{json, Value};
use std::fs;
use std::io::{Cursor, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

static TEMP_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "fw_hooks_rag_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("daemon")).expect("create daemon dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write fixture");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn synthetic_bearer_token() -> String {
    format!("fw_hook_loopback_bearer_{:016x}", 0xfedc_ba98_7654_3210u64)
}

fn spawn_mock_daemon<F>(
    expected_requests: usize,
    delay: Duration,
    handler: F,
) -> (u16, Arc<AtomicUsize>, thread::JoinHandle<()>)
where
    F: Fn(&str, &str) -> (u16, Value) + Send + Sync + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind mock daemon");
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(AtomicUsize::new(0));
    let seen_clone = Arc::clone(&seen);
    let handler = Arc::new(handler);
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            seen_clone.fetch_add(1, Ordering::SeqCst);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut header_end = None;
            let mut content_len = 0usize;
            while let Ok(n) = stream.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        header_end = Some(end);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines().skip(1) {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_len {
                        break;
                    }
                }
            }
            if !delay.is_zero() {
                thread::sleep(delay);
            }
            let Some(end) = header_end else {
                continue;
            };
            let head_str = String::from_utf8_lossy(&raw[..end - 4]).into_owned();
            let first_line = head_str.lines().next().unwrap_or("");
            let route = first_line.split_whitespace().nth(1).unwrap_or("");
            let auth = head_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("authorization").then(|| v.trim())
                })
                .unwrap_or("");
            let (status, payload) = handler(route, auth);
            let encoded = serde_json::to_vec(&payload).expect("encode");
            let head = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                encoded.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&encoded);
        }
    });
    (port, seen, handle)
}

#[test]
fn trivial_and_short_prompts_are_skipped_without_network_io() {
    for trivial in [
        "",
        "   ",
        ".",
        "yes",
        "ok",
        "okay",
        "thanks!",
        "continue",
        "short msg",
        "123456789012345",
        "... ??? !!! ---",
        "/compact",
        "/status",
        "looks good to me!",
        "Sounds good to me.",
        "please continue",
    ] {
        assert!(
            is_trivial_prompt(trivial, MIN_PROMPT_CHARS),
            "expected trivial skip for {trivial:?}"
        );
    }

    for substantive in [
        "Where is the thread RAG ranking implemented?",
        "Fix loopback bearer auth validation in fw-daemon",
        "Compare hybrid FTS5 and embedding search scores",
    ] {
        assert!(
            !is_trivial_prompt(substantive, MIN_PROMPT_CHARS),
            "expected substantive prompt to pass: {substantive:?}"
        );
    }

    // Confirm zero network hits when evaluating a trivial prompt even with a live daemon.
    let tmp = TempDir::new("trivial_no_io");
    let token = synthetic_bearer_token();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    listener.set_nonblocking(true).expect("nonblocking");
    let port = listener.local_addr().unwrap().port();
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );
    let cfg = parse_config_value(
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy()
                }
            }
        }),
        None,
    );
    assert!(cfg.enabled);
    for prompt in [".", "yes", "ok", "looks good to me!"] {
        let out = evaluate_event(
            &json!({
                "hook_event_name": HOOK_EVENT_USER_PROMPT_SUBMIT,
                "prompt": prompt
            }),
            &cfg,
        );
        assert!(out.is_none(), "trivial prompt {prompt:?} must inject nothing");
    }
    assert!(
        listener.accept().is_err(),
        "trivial prompts must never open a socket to fw-daemon"
    );
}

#[test]
fn opt_in_config_defaults_off_and_clamps_timeout_to_500ms() {
    let tmp = TempDir::new("config");

    // No config file -> disabled.
    assert!(!load_config(None, Some(&tmp.path)).enabled);

    // Root enabled: false -> disabled even if module enabled: true.
    let hooks_cfg = tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": false,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "timeout_ms": 5000
                }
            }
        })
        .to_string(),
    );
    assert!(!load_config(Some(&hooks_cfg), None).enabled);

    // Both enabled: true -> active, timeout clamped to MAX_TIMEOUT_MS (500ms).
    tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "timeout_ms": 9999,
                    "max_bytes": 1024
                }
            }
        })
        .to_string(),
    );
    let cfg = load_config(Some(&hooks_cfg), None);
    assert!(cfg.enabled);
    assert_eq!(cfg.timeout_ms, MAX_TIMEOUT_MS);
    assert_eq!(cfg.max_bytes, 1024);

    // Skill-dir fallback config.json also works when hooks-config.json is absent.
    let tmp2 = TempDir::new("skill_cfg");
    tmp2.write(
        "config.json",
        &json!({
            MODULE_NAME: {
                "enabled": true,
                "timeout_ms": 350
            }
        })
        .to_string(),
    );
    let cfg2 = load_config(None, Some(&tmp2.path));
    assert!(cfg2.enabled);
    assert_eq!(cfg2.timeout_ms, 350);
}

#[test]
fn loopback_only_enforcement_rejects_non_loopback_endpoints() {
    assert_eq!(
        parse_loopback_host("127.0.0.1"),
        Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        parse_loopback_host("localhost"),
        Ok(IpAddr::V4(Ipv4Addr::LOCALHOST))
    );
    assert_eq!(
        parse_loopback_host("[::1]"),
        Ok(IpAddr::V6(Ipv6Addr::LOCALHOST))
    );
    assert_eq!(
        validate_loopback_endpoint("http://127.0.0.1:41234"),
        Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, 41234)))
    );

    for bad_host in ["203.0.113.8", "0.0.0.0", "::", "example.com"] {
        assert!(parse_loopback_host(bad_host).is_err());
    }
    for bad_url in [
        "http://203.0.113.8:8080",
        "http://example.com:8080",
        "https://127.0.0.1:8080",
        "http://127.0.0.1:0",
    ] {
        assert!(validate_loopback_endpoint(bad_url).is_err());
    }

    let tmp = TempDir::new("bad_loopback");
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port": 41234,
            "endpoint": "http://203.0.113.8:41234",
            "token": synthetic_bearer_token()
        })
        .to_string(),
    );
    assert!(load_local_api(&tmp.path).is_none());
}

#[test]
fn substantive_prompt_injects_bounded_redacted_tail_context_via_binary() {
    let tmp = TempDir::new("live_inject");
    let token = synthetic_bearer_token();
    let expected_auth = format!("Bearer {token}");
    let leaked_secret = concat!("sk-", "synthetic_hook_secret_0123456789abcdef");
    let leaked_home = concat!("/Users/", "example", "/repo/src/rag.rs");

    let secret_owned = leaked_secret.to_owned();
    let home_owned = leaked_home.to_owned();
    let auth_owned = expected_auth.clone();
    // Only the document changes between the two substantive prompts.
    let doc_lines = AtomicUsize::new(95);
    let (port, seen, handle) = spawn_mock_daemon(4, Duration::ZERO, move |route, auth| {
        assert_eq!(auth, auth_owned);
        if route == RAG_THREADS_SEARCH_PATH {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "hits": [
                        {
                            "thread_title": "RAG Pipeline Spec",
                            "role": "assistant",
                            "snippet": format!("Attach tail context only; never leak {secret_owned} from {home_owned}.")
                        }
                    ]
                }),
            )
        } else if route.starts_with(RAG_PROBE_PATH) {
            (
                200,
                json!({
                    "available": true,
                    "hits": [
                        {
                            "path": home_owned,
                            "source": "repo",
                            "kind": "rust",
                            "lines": doc_lines.fetch_add(1, Ordering::SeqCst)
                        }
                    ]
                }),
            )
        } else {
            (404, json!({"error": "not_found"}))
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );
    let hooks_cfg = tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "timeout_ms": 450,
                    "max_bytes": 512,
                    "limit": 4
                }
            }
        })
        .to_string(),
    );

    let invoke = |input: &Value| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fw-hook-shim"))
            .args(["--module", MODULE_NAME, "--config"])
            .arg(&hooks_cfg)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fw-hook-shim");
        let payload = serde_json::to_vec(input).unwrap();
        child.stdin.take().unwrap().write_all(&payload).unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).expect("valid JSON envelope")
    };

    let mut input = crate::antigravity_prompt();
    let parsed = invoke(&input);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    input["invocationNum"] = json!(4);
    assert_eq!(invoke(&input), json!({}));
    assert_eq!(seen.load(Ordering::SeqCst), 2, "repeat must skip retrieval");
    let state = std::fs::read_to_string(tmp.path.join("daemon/prompt-inject-dedup.json")).unwrap();
    for field in ["lastUserInput", "conversationId"] {
        assert!(!state.contains(input[field].as_str().unwrap()));
    }
    input["lastUserInput"] = json!("Find the RAG pipeline specification for the deployment");
    let next = invoke(&input);
    let delta = next["injectSteps"][0]["systemMessage"]["systemMessage"].as_str().unwrap();
    assert!(delta.contains("96 lines"));
    assert!(!delta.contains("[thread]"));
    assert_eq!(seen.load(Ordering::SeqCst), 4);
    handle.join().expect("mock daemon join");

    assert!(parsed.get("hookSpecificOutput").is_none());
    let ctx = parsed["injectSteps"][0]["systemMessage"]["systemMessage"]
        .as_str()
        .expect("native system message");
    assert!(ctx.starts_with(CONTEXT_HEADER));
    assert!(ctx.contains("[thread] RAG Pipeline Spec (assistant):"));
    assert!(ctx.contains("[doc]"));
    assert!(ctx.len() <= 512, "context exceeded max_bytes: {}", ctx.len());
    assert!(!ctx.contains(leaked_secret), "secret leaked in hook context");
    assert!(!ctx.contains(leaked_home), "home path leaked in hook context");
}

#[test]
fn session_injects_only_novel_hits_until_their_individual_ttl_expires() {
    let tmp = TempDir::new("delta");
    let turn = AtomicUsize::new(0);
    let (port, _, handle) = spawn_mock_daemon(6, Duration::ZERO, move |_, _| {
        let third = if turn.fetch_add(1, Ordering::SeqCst) < 2 {
            "gamma"
        } else {
            "delta"
        };
        (
            200,
            json!({"hits":[{"snippet":"alpha"},{"snippet":"beta"},{"snippet":third}]}),
        )
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port":port,"token":synthetic_bearer_token()
        })
        .to_string(),
    );
    let cfg = parse_config_value(
        &json!({"rag_inject":{"enabled":true,"scope":"threads"}}),
        Some(&tmp.path),
    );
    assert_eq!(cfg.dedup_ttl, Duration::from_secs(1800));
    let inject = |sid: &str| {
        let event = json!({"session_id":sid,"prompt":"Find prior context for the regression"});
        evaluate_event(&event, &cfg).map(|e| {
            e["hookSpecificOutput"]["additionalContext"]
                .as_str()
                .unwrap()
                .to_owned()
        })
    };
    let first = inject("one").unwrap();
    assert_eq!(first, format!("{CONTEXT_HEADER}\n- [thread] thread: alpha\n- [thread] thread: beta\n- [thread] thread: gamma"));
    tmp.write("daemon/status.json", r#"{"pace_line":"initial usage"}"#);
    assert!(fw_hooks::usage_hook::compute(&tmp.path, "one").contains("initial usage"));
    assert_eq!(inject("one"), None);
    assert_eq!(
        inject("one").unwrap(),
        format!("{CONTEXT_HEADER}\n- [thread] thread: delta")
    );

    let path = tmp.path.join("daemon/hook_seen.json");
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("alpha"));
    let mut state: Value = serde_json::from_str(&raw).unwrap();
    let me = &mut state["sessions"]["one"];
    assert!(me["off"].is_number());
    let ring = me[MODULE_NAME].as_array_mut().unwrap();
    assert_eq!(ring.len(), 4);
    assert_eq!(
        ring[0][0],
        fw_hooks::inject::line_hash("- [thread] thread: alpha")
    );
    for entry in ring {
        entry[1] = json!(entry[1].as_f64().unwrap() - 1801.0);
    }
    fs::write(&path, state.to_string()).unwrap();
    let refreshed = first.replace("gamma", "delta");
    assert_eq!(inject("one").unwrap(), refreshed);
    assert_eq!(inject("two").unwrap(), refreshed);
    fs::write(&path, "{broken").unwrap();
    assert_eq!(inject("one").unwrap(), refreshed);
    assert_eq!(fs::read_to_string(path).unwrap(), "{broken");
    handle.join().unwrap();
}

#[test]
fn session_only_records_hits_delivered_within_the_wire_budget() {
    let tmp = TempDir::new("wire");
    let (port, _, handle) = spawn_mock_daemon(2, Duration::ZERO, |_, _| {
        (
            200,
            json!({"hits":[{"snippet":"short"},{"snippet":"long ".repeat(40)}]}),
        )
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({
            "http_port":port,"token":synthetic_bearer_token()
        })
        .to_string(),
    );
    let mut cfg = parse_config_value(
        &json!({"rag_inject":{"enabled":true,"scope":"threads","dedup_ttl_s":60,"max_bytes":160}}),
        Some(&tmp.path),
    );
    assert_eq!(cfg.dedup_ttl, Duration::from_secs(60));
    let event = json!({"session_id":"wire","prompt":"Find context for the wire budget"});
    let first = evaluate_event(&event, &cfg).unwrap();
    assert!(first["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains("short"));
    cfg.max_bytes = 1024;
    let next = evaluate_event(&event, &cfg).unwrap();
    let delta = next["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(!delta.contains("short"));
    assert!(delta.contains("long long"));
    handle.join().unwrap();
}

#[test]
fn bounded_output_caps_large_rag_responses() {
    let tmp = TempDir::new("bounded_ctx");
    let token = synthetic_bearer_token();
    let long_hits: Vec<Value> = (0..6)
        .map(|i| {
            json!({
                "thread_title": format!("Long Thread {i}"),
                "role": "assistant",
                "snippet": "B".repeat(300)
            })
        })
        .collect();
    let (port, _seen, handle) = spawn_mock_daemon(1, Duration::ZERO, move |_route, _auth| {
        (200, json!({"schema_version": 1, "ok": true, "hits": long_hits}))
    });
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );
    let hooks_cfg = tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "scope": "threads",
                    "max_bytes": 200,
                    "limit": 6
                }
            }
        })
        .to_string(),
    );

    let input = json!({
        "hook_event_name": HOOK_EVENT_USER_PROMPT_SUBMIT,
        "prompt": "Find prior context about bounded tail injection"
    })
    .to_string();
    let mut out = Vec::new();
    run_io(Some(&hooks_cfg), None, Cursor::new(input.as_bytes()), &mut out);
    handle.join().expect("join");

    let parsed: Value = serde_json::from_slice(&out).expect("valid JSON");
    let ctx = parsed["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(ctx.len() <= 200, "expected <= 200 bytes, got {}", ctx.len());
}

#[test]
fn fails_open_cleanly_when_daemon_offline_slow_or_wrong_event() {
    let tmp = TempDir::new("fail_open");

    // 1. Offline daemon (closed loopback port).
    let closed = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind temp");
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": closed_port, "token": synthetic_bearer_token()}).to_string(),
    );
    let hooks_cfg = tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "timeout_ms": 150
                }
            }
        })
        .to_string(),
    );

    let substantive = json!({
        "hook_event_name": HOOK_EVENT_USER_PROMPT_SUBMIT,
        "prompt": "Investigate why local RAG index returned empty hits"
    })
    .to_string();
    let mut out = Vec::new();
    run_io(
        Some(&hooks_cfg),
        None,
        Cursor::new(substantive.as_bytes()),
        &mut out,
    );
    assert!(out.is_empty(), "offline daemon must fail open with empty stdout");

    // 2. Slow daemon exceeding fast timeout -> fails open cleanly within bounded wall time.
    let (slow_port, _seen, slow_handle) =
        spawn_mock_daemon(1, Duration::from_millis(600), |_route, _auth| {
            (200, json!({"schema_version": 1, "ok": true, "hits": []}))
        });
    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": slow_port, "token": synthetic_bearer_token()}).to_string(),
    );
    let slow_cfg = tmp.write(
        "hooks-config-slow.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "scope": "threads",
                    "timeout_ms": 100
                }
            }
        })
        .to_string(),
    );
    let started = Instant::now();
    let mut slow_out = Vec::new();
    run_io(
        Some(&slow_cfg),
        None,
        Cursor::new(substantive.as_bytes()),
        &mut slow_out,
    );
    let elapsed = started.elapsed();
    assert!(slow_out.is_empty(), "timed-out daemon must fail open");
    assert!(
        elapsed < Duration::from_millis(500),
        "hook must respect fast timeout, elapsed: {elapsed:?}"
    );
    slow_handle.join().expect("slow mock join");

    // 3. Wrong hook event (PreToolUse) and malformed stdin -> fail open with empty stdout.
    let wrong_event = json!({
        "hook_event_name": "PreToolUse",
        "prompt": "Substantive text on a non-UserPromptSubmit event"
    })
    .to_string();
    let mut wrong_out = Vec::new();
    run_io(
        Some(&hooks_cfg),
        None,
        Cursor::new(wrong_event.as_bytes()),
        &mut wrong_out,
    );
    assert!(wrong_out.is_empty());

    let mut bad_json_out = Vec::new();
    run_io(Some(&hooks_cfg), None, Cursor::new(b"{not-json"), &mut bad_json_out);
    assert!(bad_json_out.is_empty());
}

#[test]
fn endpoint_debug_masks_token_and_redacts_role_and_probe_kind() {
    let token = synthetic_bearer_token();
    let ep = LocalApiEndpoint {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 41234)),
        token: token.clone(),
    };
    let debug_str = format!("{ep:?}");
    assert!(
        !debug_str.contains(&token),
        "LocalApiEndpoint Debug leaked bearer token: {debug_str}"
    );
    assert!(
        debug_str.contains("[REDACTED]"),
        "LocalApiEndpoint Debug should mask token: {debug_str}"
    );

    let tmp = TempDir::new("redact_role_kind");
    let leaked_secret = concat!("sk-", "synthetic_role_secret_0123456789abcdef");
    let leaked_home = concat!("/Users/", "example", "/secret/kind");
    let secret_clone = leaked_secret.to_owned();
    let home_clone = leaked_home.to_owned();

    let (port, _seen, handle) = spawn_mock_daemon(2, Duration::ZERO, move |route, _auth| {
        if route == RAG_THREADS_SEARCH_PATH {
            (
                200,
                json!({
                    "schema_version": 1,
                    "ok": true,
                    "hits": [
                        {
                            "thread_title": "Redaction check",
                            "role": format!("assistant {secret_clone}"),
                            "snippet": "clean snippet text"
                        }
                    ]
                }),
            )
        } else {
            (
                200,
                json!({
                    "available": true,
                    "hits": [
                        {
                            "path": "docs/guide.md",
                            "kind": format!("doc {home_clone}"),
                            "lines": 42
                        }
                    ]
                }),
            )
        }
    });

    tmp.write(
        "daemon/local-api.json",
        &json!({"http_port": port, "token": token}).to_string(),
    );
    let hooks_cfg = tmp.write(
        "hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                MODULE_NAME: {
                    "enabled": true,
                    "skill_dir": tmp.path.to_string_lossy(),
                    "timeout_ms": 450,
                    "max_bytes": 1024,
                    "limit": 4
                }
            }
        })
        .to_string(),
    );

    let input = json!({
        "hook_event_name": HOOK_EVENT_USER_PROMPT_SUBMIT,
        "prompt": "Verify redaction of thread role and probe kind fields"
    })
    .to_string();
    let mut out = Vec::new();
    run_io(Some(&hooks_cfg), None, Cursor::new(input.as_bytes()), &mut out);
    handle.join().expect("join");

    let parsed: Value = serde_json::from_slice(&out).expect("valid JSON");
    let ctx = parsed["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("context");
    assert!(!ctx.contains(leaked_secret), "role leaked secret: {ctx}");
    assert!(!ctx.contains(leaked_home), "probe kind leaked path: {ctx}");
}
