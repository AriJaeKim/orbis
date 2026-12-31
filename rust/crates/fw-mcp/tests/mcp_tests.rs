//! Comprehensive unit, security, commercial-neutrality, and stdio round-trip tests for `fw-mcp`.

use fw_mcp::pacing::{meter_pace, round_ties_even};
use fw_mcp::protocol::{
    load_sources_config, McpServer, ServerConfig, ERR_INTERNAL, ERR_INVALID_PARAMS,
    ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
};
use fw_mcp::sources::is_windows_device_path;
use fw_mcp::strict_json::{
    parse_strict_bytes, redact_secrets, StrictJsonError, MAX_FILE_JSON_DEPTH,
    MAX_REQUEST_JSON_DEPTH,
};
use regex::Regex;
use serde_json::{json, Value};
use std::fs;
use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

const DEFAULT_TOOL_COUNT: usize = 53;
static TEMP_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let base = {
            let raw = std::env::temp_dir();
            #[cfg(unix)]
            {
                fs::canonicalize(&raw).unwrap_or(raw)
            }
            #[cfg(not(unix))]
            {
                raw
            }
        };
        let dir = base.join(format!(
            "fw_mcp_test_{}_{}_{}",
            std::process::id(),
            label,
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("daemon")).expect("create temp skill dir");
        Self { path: dir }
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.path.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dir");
        }
        fs::write(&p, content).expect("write fixture file");
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

const FIXED_NOW: f64 = 1_795_155_900.0; // 2026-11-20T06:25:00Z

fn write_fresh_usage_fixtures(tmp: &TempDir, now: f64, claude_wk_pct: f64, codex_wk_pct: f64) {
    let day = 86_400.0;
    let claude_meter = json!({
        "source": "statusline",
        "observed_at": now - 60.0,
        "written_at": now - 30.0,
        "rate_limits": {
            "five_hour": {
                "used_percentage": 25.0,
                "resets_at": now + 7200.0
            },
            "seven_day": {
                "used_percentage": claude_wk_pct,
                "resets_at": now + 3.0 * day
            }
        }
    });
    let status = json!({
        "interval_s": 120,
        "updated_at": now - 10.0,
        "snapshot_at": now - 20.0,
        "weekly_pct": claude_wk_pct,
        "weekly_elapsed_pct": 50.0,
        "reset": now + 3.0 * day,
        "level": "OK",
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": now - 60.0,
                "checked_at": now - 20.0
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": now - 40.0,
                "checked_at": now - 20.0,
                "primary": {
                    "window_min": 300,
                    "pct": 15.0,
                    "resets_at_epoch": now + 9000.0,
                    "reset_passed": false
                },
                "secondary": {
                    "window_min": 10080,
                    "pct": codex_wk_pct,
                    "resets_at_epoch": now + 4.0 * day,
                    "reset_passed": false
                }
            }
        },
        "gemini_meter": {
            "ok": true,
            "stale": false,
            "reason": "ok",
            "source": "language_server",
            "as_of": now - 30.0,
            "checked_at": now - 20.0,
            "primary": {
                "window_min": 300,
                "pct": 10.0,
                "resets_at_epoch": now + 10800.0,
                "reset_passed": false
            },
            "secondary": {
                "window_min": 10080,
                "pct": 20.0,
                "resets_at_epoch": now + 5.0 * day,
                "reset_passed": false
            },
            "antigravity_claude": {
                "primary": {
                    "window_min": 300,
                    "pct": 12.0,
                    "resets_at_epoch": now + 10800.0,
                    "reset_passed": false
                },
                "secondary": {
                    "window_min": 10080,
                    "pct": 30.0,
                    "resets_at_epoch": now + 4.0 * day,
                    "reset_passed": false
                }
            }
        }
    });
    tmp.write("daemon/claude_meter.json", &claude_meter.to_string());
    tmp.write("daemon/status.json", &status.to_string());
}

fn write_balance_input(tmp: &TempDir, now: f64, openai_agent_label: &str) {
    let day = 86_400.0;
    let meter = |window: &str, used: f64, provider: &str, left: f64| {
        json!({
            "observed_at": now - 300.0,
            "usage_percent": used,
            "reset_at": now + left,
            "window_minutes": if window == "weekly" { 10080 } else { 300 },
            "provider": provider,
            "account": format!("acct_{provider}"),
            "meter": format!("m_{provider}"),
            "window": window,
            "usage_upper_pct": used + 1.0,
            "window_is_fixed": true,
            "usage_state": "known",
            "freshness": "fresh",
            "task_cost_upper_pct": 1.0
        })
    };
    let doc = json!({
        "v": 1,
        "channel": "/tmp/balance.md",
        "task_id": "t1",
        "owner": "Owner",
        "written_at": now - 60.0,
        "max_age_seconds": 1800,
        "candidates": [
            {
                "agent": "C",
                "provider": "anthropic",
                "plan": "pro",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    meter("five_hour", 20.0, "anthropic", 3600.0),
                    meter("weekly", 40.0, "anthropic", 3.0 * day)
                ]
            },
            {
                "agent": "N",
                "provider": "gemini",
                "plan": "antigravity",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    meter("five_hour", 10.0, "gemini", 3600.0),
                    meter("weekly", 20.0, "gemini", 5.0 * day)
                ]
            },
            {
                "agent": openai_agent_label,
                "provider": "openai",
                "plan": "prolite",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    meter("weekly", 22.0, "openai", 5.0 * day)
                ]
            },
            {
                "agent": "AC",
                "provider": "antigravity_claude",
                "plan": "antigravity",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    meter("five_hour", 10.0, "antigravity_claude", 3600.0),
                    meter("weekly", 30.0, "antigravity_claude", 4.0 * day)
                ]
            }
        ]
    });
    tmp.write("daemon/balance_input.json", &doc.to_string());
}

fn run_frames(server: &mut McpServer, input_lines: &[&str]) -> Vec<Value> {
    let mut joined = String::new();
    for line in input_lines {
        joined.push_str(line);
        joined.push('\n');
    }
    let reader = BufReader::new(Cursor::new(joined.into_bytes()));
    let mut out = Vec::new();
    server.serve(reader, &mut out).expect("serve succeeded");
    let text = String::from_utf8(out).expect("stdout must be valid UTF-8");
    text.lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("each stdout line must be valid JSON"))
        .collect()
}

#[test]
fn test_strict_json_validation_and_redaction() {
    // Valid BOM + UTF-8
    let ok = parse_strict_bytes("\u{feff}{\"a\":1}".as_bytes(), 64).unwrap();
    assert_eq!(ok["a"], 1);

    // Duplicate key rejected
    assert_eq!(
        parse_strict_bytes(br#"{"a":1,"a":2}"#, 64),
        Err(StrictJsonError::DuplicateKey)
    );

    // Depth-64 containers accepted; depth-65 rejected
    let ok64 = format!("{}{}", "[".repeat(MAX_REQUEST_JSON_DEPTH), "]".repeat(MAX_REQUEST_JSON_DEPTH));
    assert!(parse_strict_bytes(ok64.as_bytes(), MAX_REQUEST_JSON_DEPTH).is_ok());
    let deep65 = format!(
        "{}{}",
        "[".repeat(MAX_REQUEST_JSON_DEPTH + 1),
        "]".repeat(MAX_REQUEST_JSON_DEPTH + 1)
    );
    assert_eq!(
        parse_strict_bytes(deep65.as_bytes(), MAX_REQUEST_JSON_DEPTH),
        Err(StrictJsonError::NestingTooDeep)
    );

    // Depth-128 containers (arrays and objects) accepted; depth-129 rejected
    let ok128_arr = format!("{}{}", "[".repeat(MAX_FILE_JSON_DEPTH), "]".repeat(MAX_FILE_JSON_DEPTH));
    assert!(parse_strict_bytes(ok128_arr.as_bytes(), MAX_FILE_JSON_DEPTH).is_ok());
    let ok128_obj = format!(
        "{}1{}",
        r#"{"a":"#.repeat(MAX_FILE_JSON_DEPTH),
        "}".repeat(MAX_FILE_JSON_DEPTH)
    );
    assert!(parse_strict_bytes(ok128_obj.as_bytes(), MAX_FILE_JSON_DEPTH).is_ok());
    let deep129 = format!(
        "{}{}",
        "[".repeat(MAX_FILE_JSON_DEPTH + 1),
        "]".repeat(MAX_FILE_JSON_DEPTH + 1)
    );
    assert_eq!(
        parse_strict_bytes(deep129.as_bytes(), MAX_FILE_JSON_DEPTH),
        Err(StrictJsonError::NestingTooDeep)
    );

    // Escaped NUL (\u0000) rejected in both string values and object keys
    assert_eq!(
        parse_strict_bytes(br#"{"s":"bad\u0000val"}"#, MAX_REQUEST_JSON_DEPTH),
        Err(StrictJsonError::EmbeddedNul)
    );
    assert_eq!(
        parse_strict_bytes(br#"{"bad\u0000key":1}"#, MAX_REQUEST_JSON_DEPTH),
        Err(StrictJsonError::EmbeddedNul)
    );

    // Non-finite number (overflow to inf) rejected
    assert_eq!(
        parse_strict_bytes(br#"{"x":1e400}"#, 64),
        Err(StrictJsonError::NonFiniteNumber)
    );

    // Lone UTF-16 surrogate rejected
    assert!(parse_strict_bytes(br#"{"s":"\ud800"}"#, 64).is_err());

    // Invalid UTF-8 rejected
    assert_eq!(
        parse_strict_bytes(&[0xFF, 0xFE], 64),
        Err(StrictJsonError::InvalidUtf8)
    );

    // Secret & path redaction
    let raw = [
        "Authorization: Bearer ", "supersecrettoken12345 api_key=abc123456789 ",
        "sk-", "proj_1234567890abcdef at C:\\Users\\example-user\\secret.key",
    ].concat();
    let scrubbed = redact_secrets(&raw);
    assert!(!scrubbed.contains("supersecrettoken12345"));
    assert!(!scrubbed.contains("abc123456789"));
    assert!(!scrubbed.contains(["sk-", "proj_1234567890abcdef"].concat().as_str()));
    assert!(!scrubbed.contains("C:\\Users\\example-user\\secret.key"));
}

#[test]
fn test_rounding_and_meter_pace_semantics() {
    // Ties-to-even (Python round semantics)
    assert_eq!(round_ties_even(2.5, 0), 2.0);
    assert_eq!(round_ties_even(3.5, 0), 4.0);
    assert_eq!(round_ties_even(1.25, 1), 1.2);
    assert_eq!(round_ties_even(1.35, 1), 1.4);

    let now = 1_700_000_000.0;
    let mp = meter_pace(Some(60.0), Some(now - 60.0), Some(now + 3.5 * 86400.0), Some(10080.0), now);
    assert_eq!(mp.level, "over");
    assert!(mp.gap_pts.unwrap() > 0.0);

    // Missing/null values produce unknown, never 0
    let unk = meter_pace(None, Some(now), Some(now + 3600.0), Some(300.0), now);
    assert_eq!(unk.level, "unknown");
    assert_eq!(unk.elapsed_pct, None);
    assert_eq!(unk.gap_pts, None);
}

#[test]
fn test_windows_device_path_detection() {
    assert!(is_windows_device_path(Path::new("CON")));
    assert!(is_windows_device_path(Path::new("C:\\tmp\\nul.txt")));
    assert!(is_windows_device_path(Path::new("COM1")));
    assert!(is_windows_device_path(Path::new("\\\\.\\PhysicalDrive0")));
    assert!(is_windows_device_path(Path::new("\\??\\C:\\secret")));
    assert!(is_windows_device_path(Path::new("\\\\server\\pipe\\test")));
    assert!(!is_windows_device_path(Path::new("C:\\Users\\example-user\\status.json")));
}

#[test]
fn test_initialize_tools_list_ping_and_cancelled_notification() {
    let tmp = TempDir::new("init");
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let responses = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":42,"reason":"user_abort"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"req-99"}}"#,
            "   ",
            r#"{"jsonrpc":"2.0","id":"p1","method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
        ],
    );

    // Only 3 requests produce responses; notifications & blank line produce none.
    assert_eq!(responses.len(), 3);

    // 1. initialize echoes supported version
    assert_eq!(responses[0]["id"], 1);
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(responses[0]["result"]["serverInfo"]["name"], "fw");
    assert_eq!(responses[0]["result"]["capabilities"]["tools"]["listChanged"], false);

    // 2. ping
    assert_eq!(responses[1]["id"], "p1");
    assert_eq!(responses[1]["result"], json!({}));

    // Check the default tool order, schema and action annotations.
    let tools = responses[2]["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        &names[..19],
        &[
            "usage_status",
            "queue_status",
            "usage_history",
            "pace_status",
            "rag_search",
            "rag_document",
            "request_secret",
            "team_gate",
            "delegate_task",
            "task_status",
            "task_list",
            "task_cancel",
            "project_rules",
            "dispatch_evaluate",
            "environment_link",
            "dispatch_t3",
            "project_memory_list",
            "project_memory_upsert",
            "project_memory_delete",
        ]
    );
    assert_eq!(names.len(), DEFAULT_TOOL_COUNT);
    for (name, read_only) in [
        ("message_send", false),
        ("message_poll", true),
        ("message_ack", false),
        ("backlog_claim", false),
        ("backlog_claim_next", false),
        ("backlog_heartbeat", false),
        ("backlog_release", false),
        ("backlog_complete", false),
    ] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{name}");
        assert_eq!(tool["annotations"]["destructiveHint"], false, "{name}");
    }
    for t in tools {
        assert_eq!(t["inputSchema"]["additionalProperties"], false);
    }
    for t in &tools[..8] {
        let name = t["name"].as_str().unwrap();
        if name == "request_secret" {
            assert_eq!(t["annotations"]["readOnlyHint"], false);
            assert_eq!(t["annotations"]["destructiveHint"], false);
        } else {
            assert_eq!(t["annotations"]["readOnlyHint"], true);
            assert_eq!(t["annotations"]["destructiveHint"], false);
        }
    }
    let action_tools = [
        "device_screenshot",
        "device_action",
        "preview_open",
        "preview_screenshot",
        "html_render",
        "theme_set",
    ];
    let devices = names.iter().position(|&name| name == "device_list").unwrap();
    for t in &tools[devices..] {
        let name = t["name"].as_str().unwrap();
        let expected_read_only = !action_tools.contains(&name);
        assert_eq!(t["annotations"]["readOnlyHint"], expected_read_only, "{name}");
        assert_eq!(t["annotations"]["destructiveHint"], false, "{name}");
    }

    // notifications/cancelled recorded both notices
    assert_eq!(server.cancelled_notices().len(), 2);
    assert_eq!(server.cancelled_notices()[0].request_id, "42");
    assert_eq!(
        server.cancelled_notices()[0].reason.as_deref(),
        Some("user_abort")
    );
    assert_eq!(server.cancelled_notices()[1].request_id, "req-99");
}

#[test]
fn test_malformed_jsonrpc_error_codes_and_framing_bounds() {
    let tmp = TempDir::new("errors");
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    cfg.max_line_bytes = 256;
    let mut server = McpServer::new(cfg);

    let oversized = format!("{{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"{}\"}}", "a".repeat(400));

    let responses = run_frames(
        &mut server,
        &[
            "{not valid json",                                              // -32700 parse error
            r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#,            // -32700 duplicate key
            r#"{"jsonrpc":"2.0","id":1,"method":"\ud800"}"#,                 // -32700 lone surrogate
            r#"[{"jsonrpc":"2.0","id":1,"method":"ping"}]"#,                 // -32600 batch unsupported
            r#"{"jsonrpc":"2.0","id":true,"method":"ping"}"#,                // -32600 bool id
            r#"{"jsonrpc":"1.0","id":3,"method":"ping"}"#,                   // -32600 wrong jsonrpc
            &oversized,                                                      // -32600 request too large
            r#"{"jsonrpc":"2.0","id":4,"method":"unknown/method"}"#,         // -32601 method not found
            r#"{"jsonrpc":"2.0","id":5,"method":"ping","params":[1,2]}"#,    // -32602 non-object params
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"nope"}}"#, // -32602 unknown tool
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"pace_status","arguments":{"x":1}}}"#, // -32602 bad args
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#,                   // recovers cleanly!
        ],
    );

    assert_eq!(responses.len(), 12);
    assert_eq!(responses[0]["error"]["code"], ERR_PARSE);
    assert_eq!(responses[1]["error"]["code"], ERR_PARSE);
    assert_eq!(responses[2]["error"]["code"], ERR_PARSE);
    assert_eq!(responses[3]["error"]["code"], ERR_INVALID_REQUEST);
    assert_eq!(responses[4]["error"]["code"], ERR_INVALID_REQUEST);
    assert_eq!(responses[5]["error"]["code"], ERR_INVALID_REQUEST);
    assert_eq!(responses[6]["error"]["code"], ERR_INVALID_REQUEST);
    assert_eq!(responses[6]["error"]["message"], "request too large");
    assert_eq!(responses[7]["error"]["code"], ERR_METHOD_NOT_FOUND);
    assert_eq!(responses[7]["id"], 4);
    assert_eq!(responses[8]["error"]["code"], ERR_INVALID_PARAMS);
    assert_eq!(responses[9]["error"]["code"], ERR_INVALID_PARAMS);
    assert_eq!(responses[10]["error"]["code"], ERR_INVALID_PARAMS);
    assert_eq!(responses[11]["id"], 8);
    assert_eq!(responses[11]["result"], json!({}));

    // Output framing bound triggers fail-closed -32603 envelope rather than exceeding limit
    let mut small_out_cfg = ServerConfig::eager(tmp.path.clone());
    small_out_cfg.fixed_now = Some(FIXED_NOW);
    small_out_cfg.max_output_bytes = 256;
    let mut small_out_server = McpServer::new(small_out_cfg);
    let out_res = run_frames(
        &mut small_out_server,
        &[r#"{"jsonrpc":"2.0","id":10,"method":"tools/list","params":{}}"#],
    );
    assert_eq!(out_res.len(), 1);
    assert_eq!(out_res[0]["id"], 10);
    assert_eq!(out_res[0]["error"]["code"], ERR_INTERNAL);
}

#[test]
fn test_usage_status_fresh_filtered_compact_and_corrupt() {
    let tmp = TempDir::new("usage_status");
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 42.0, 35.0);
    tmp.write("config.json", r#"{"burn_mode":{"openai":true}}"#);

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"usage_status","arguments":{"verbose":true}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"usage_status","arguments":{"verbose":true,"provider":"openai","window":"weekly"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"usage_status","arguments":{"compact":true}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"usage_status","arguments":{"fields":"daemon_heartbeat,providers"}}}"#,
        ],
    );

    // Full view
    let full = &res[0]["result"]["structuredContent"];
    assert_eq!(res[0]["result"]["isError"], false);
    assert_eq!(full["available"], true);
    assert_eq!(full["daemon_heartbeat"], "fresh");
    assert_eq!(full["windows"].as_array().unwrap().len(), 8);
    assert_eq!(full["providers"].as_array().unwrap().len(), 4);

    // Filtered openai/weekly with burn_mode
    let filtered = &res[1]["result"]["structuredContent"];
    let wins = filtered["windows"].as_array().unwrap();
    assert_eq!(wins.len(), 1);
    assert_eq!(wins[0]["provider"], "openai");
    assert_eq!(wins[0]["window"], "weekly");
    assert_eq!(wins[0]["usage_percent"], 35.0);
    assert_eq!(wins[0]["burn_mode"], true);

    // Compact mode
    let compact = &res[2]["result"]["structuredContent"];
    assert_eq!(compact["lines"].as_array().unwrap().len(), 8);
    assert!(compact["lines"][3].as_str().unwrap().contains("burn"));

    // Fields projection preserves available & reason
    let proj = &res[3]["result"]["structuredContent"];
    assert_eq!(proj["available"], true);
    assert_eq!(proj["daemon_heartbeat"], "fresh");
    assert!(proj.get("windows").is_none());

    // Corrupt state files fail closed without crashing
    tmp.write("daemon/claude_meter.json", "{corrupt json");
    tmp.write("daemon/status.json", "[1,2,3]");
    let bad = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"usage_status","arguments":{"verbose":true}}}"#],
    );
    let sc = &bad[0]["result"]["structuredContent"];
    assert_eq!(sc["available"], false);
    assert_eq!(sc["sources"]["claude_meter"], "malformed");
    assert_eq!(sc["sources"]["daemon_status"], "malformed");
    for w in sc["windows"].as_array().unwrap() {
        assert_eq!(w["freshness"], "unknown");
        assert!(w["usage_percent"].is_null());
    }
}

#[test]
fn usage_status_distinguishes_weekly_only_codex_from_missing_or_stale_data() {
    use fw_mcp::tools::usage_status::handle_call;

    let tmp = TempDir::new("weekly_only");
    let mut status = json!({
        "updated_at": FIXED_NOW,
        "meters": {"codex": {
            "ok": true, "stale": false, "as_of": FIXED_NOW, "checked_at": FIXED_NOW,
            "plan_type": "pro", "five_hour_applicable": false,
            "primary": {"window_min": 10080, "pct": 37, "resets_at_epoch": FIXED_NOW + 86400.0}
        }}
    });
    let read = |status: &Value, compact| {
        tmp.write("daemon/status.json", &status.to_string());
        let args = json!({"provider": "openai", "compact": compact});
        handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW).unwrap().payload
    };
    let full = read(&status, false);
    let five = &full["windows"][0];
    assert_eq!(five["window"], "five_hour");
    assert_eq!(five["five_hour_applicable"], false);
    assert_eq!(five["freshness"], "not_applicable");
    assert_eq!(five["pacing"], "not_applicable");
    assert_eq!(five["pace"]["level"], "not_applicable");
    for key in ["usage_percent", "reset_at", "allowance_pct_per_hour"] {
        assert_eq!(five.get(key), Some(&Value::Null));
    }
    assert_eq!(full["windows"][1]["usage_percent"], 37.0);
    assert_eq!(full["providers"][0]["pacing"], "normal");
    assert_eq!(full["providers"][0]["unknown_windows"], json!([]));
    assert_eq!(read(&status, true)["lines"][0], "openai/five_hour: not_applicable");
    let args = json!({"provider": "openai", "window": "five_hour"});
    let filtered = handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW).unwrap();
    assert_eq!(filtered.payload["reason"], "not_applicable");
    assert_eq!(filtered.payload["available"], false);

    status["meters"]["codex"]["stale"] = json!(true);
    assert_eq!(read(&status, false)["windows"][0]["pacing"], "unknown");
    status["meters"]["codex"]["stale"] = json!(false);
    for flag in [Value::Null, json!(true), json!("false")] {
        status["meters"]["codex"]["five_hour_applicable"] = flag;
        let result = read(&status, false);
        assert_eq!(result["windows"][0]["pacing"], "unknown");
        assert_eq!(result["providers"][0]["unknown_windows"], json!(["five_hour"]));
    }
}

#[test]
fn usage_status_reads_the_claude_pool_at_its_own_observation_time() {
    let tmp = TempDir::new("agy_both");
    let observed = FIXED_NOW - 60.0;
    let status = json!({
        "updated_at": FIXED_NOW, "gemini_meter": {
            "ok": true, "reason": "ok", "stale": false, "source": "agy_cli",
            "as_of": observed, "checked_at": FIXED_NOW,
            "primary": {"window_min": 300, "pct": 7, "resets_at_epoch": FIXED_NOW + 3600.0},
            "antigravity_claude": {
                "as_of": observed, "source": "agy_cli",
                "primary": {"window_min": 300, "pct": 12, "resets_at_epoch": FIXED_NOW + 3600.0},
                "secondary": {"window_min": 10080, "pct": 33, "resets_at_epoch": FIXED_NOW + 86400.0}
            }
        }
    });
    tmp.write("daemon/status.json", &status.to_string());
    let args = json!({"provider": "antigravity_claude", "verbose": true});
    let result = fw_mcp::tools::usage_status::handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW)
        .unwrap().payload;
    assert_eq!(result["sources"]["antigravity_claude_meter"], "ok");
    assert_eq!(result["windows"][0]["observed_at"], observed);
    assert_eq!(result["windows"][0]["usage_percent"], 12.0);
    assert_eq!(result["windows"][1]["usage_percent"], 33.0);
}

#[test]
fn test_pace_status_neutral_labels_and_corrupt_fail_closed() {
    let tmp = TempDir::new("pace_status");
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    // Missing file
    let missing = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"pace_status","arguments":{}}}"#],
    );
    assert_eq!(missing[0]["result"]["isError"], true);
    assert_eq!(
        missing[0]["result"]["structuredContent"]["lines"],
        json!([
            "claude: unknown (no data)",
            "gemini: unknown (no data)",
            "codex: unknown (no data)"
        ])
    );

    // Fresh balance_input with legacy candidate agent letters still resolves by provider
    // and emits commercial-neutral provider labels without legacy agent letters.
    write_balance_input(&tmp, FIXED_NOW, "S");
    let ok = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"pace_status","arguments":{}}}"#],
    );
    assert_eq!(ok[0]["result"]["isError"], false);
    let lines = ok[0]["result"]["structuredContent"]["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].as_str().unwrap().starts_with("claude: wk 40%"));
    assert!(lines[1].as_str().unwrap().starts_with("gemini: wk 20%"));
    assert!(lines[2].as_str().unwrap().starts_with("codex: wk 22%"));
    assert!(lines[3].as_str().unwrap().starts_with("antigravity_claude: wk 30%"));

    // Corrupt balance_input.json fails closed
    tmp.write("daemon/balance_input.json", "{broken");
    let corrupt = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"pace_status","arguments":{}}}"#],
    );
    assert_eq!(corrupt[0]["result"]["isError"], true);
    assert_eq!(
        corrupt[0]["result"]["structuredContent"]["lines"][0],
        "claude: unknown (malformed)"
    );
}

#[test]
fn test_queue_status_parsing_filters_sanitization_and_unfinished_eof() {
    let tmp = TempDir::new("queue_status");
    let queue_path = tmp.write(
        "work-queue.md",
        concat!(
            "# In Progress\n",
            "## FW\n",
            "- **Build Rust MCP\u{202e}** · owner: Worker A · reviewer: Reviewer B · state: coding · updated: 2026-11-20 05:00 UTC\n",
            "  indented detail line 1\n",
            "  indented detail line 2\n",
            "- **Broken bold item without fields**\n",
            "# Done\n",
            "## FW\n",
            "- **Old item** | owner: Worker B | state: merged | updated: 2026-11-19 01:00 UTC\n",
        ),
    );

    // Unconfigured queue first
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);
    let unconf = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_status","arguments":{}}}"#],
    );
    assert_eq!(unconf[0]["result"]["isError"], true);
    assert_eq!(
        unconf[0]["result"]["structuredContent"]["reason"],
        "queue_not_configured"
    );

    // Configured queue + sources-config round-trip
    let sc_path = tmp.write(
        "sources.json",
        &json!({ "queue_file": queue_path.to_string_lossy() }).to_string(),
    );
    let loaded = load_sources_config(&sc_path).unwrap();
    assert_eq!(loaded.as_deref(), Some(queue_path.as_path()));

    let mut cfg2 = ServerConfig::eager(tmp.path.clone());
    cfg2.fixed_now = Some(FIXED_NOW);
    cfg2.queue_file = Some(queue_path.clone());
    let mut server2 = McpServer::new(cfg2);

    let res = run_frames(
        &mut server2,
        &[
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"queue_status","arguments":{"stale_min":60}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"queue_status","arguments":{"include_done":true,"format":"compact"}}}"#,
        ],
    );

    let sc = &res[0]["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["malformed"], 1);
    assert_eq!(sc["matched"], 1); // Done excluded by default; item is 85 min old >= 60
    let item = &sc["items"][0];
    assert_eq!(item["title"], "Build Rust MCP"); // bidi override stripped
    assert_eq!(item["detail_lines"], 2);

    let compact = &res[1]["result"]["structuredContent"];
    assert_eq!(compact["matched"], 2);
    assert!(compact["items"]["columns"].is_array());
    assert_eq!(compact["items"]["rows"].as_array().unwrap().len(), 2);

    // Unfinished final item at EOF inside a section fails closed as queue_unreadable
    tmp.write("work-queue.md", "# To-Do\n- **Half written");
    let broken = run_frames(
        &mut server2,
        &[r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"queue_status","arguments":{}}}"#],
    );
    assert_eq!(broken[0]["result"]["isError"], true);
    assert_eq!(
        broken[0]["result"]["structuredContent"]["reason"],
        "queue_unreadable"
    );
}

#[test]
fn test_usage_history_paging_dst_ambiguity_and_malformed_fail_closed() {
    let tmp = TempDir::new("usage_history");
    tmp.write("config.json", r#"{"timezone":"America/Los_Angeles"}"#);
    // Include normal readings, RESET, and a DST fall-back ambiguous local time (2026-11-01 01:30 America/Los_Angeles)
    tmp.write(
        "readings.csv",
        "# comment line\n\
         2026-11-01 01:30:00, 12.5, 5.0\n\
         2026-11-18 10:00:00, 20.0, 10.0\n\
         2026-11-18 12:00:00, RESET\n\
         2026-11-19 10:00:00, 35.0, 15.0\n",
    );
    tmp.write(
        "window_ends.csv",
        "2026-11-18 15:00:00, 2026-11-18 15:01:00\n",
    );

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    // Page 1 (limit=2) covering full November range
    let page1 = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-11-01T00:00:00Z","end":"2026-11-20T00:00:00Z","limit":2}}}"#,
        ],
    );
    let sc1 = &page1[0]["result"]["structuredContent"];
    assert_eq!(sc1["available"], true);
    assert_eq!(sc1["count"], 2);
    assert_eq!(sc1["partial"], true);
    assert_eq!(sc1["coverage"]["matched"], 4);
    assert_eq!(sc1["coverage"]["uncertain"], 1);
    assert_eq!(sc1["uncertain"][0]["detail"], "ambiguous_local_time");
    let cursor = sc1["next_cursor"].as_str().unwrap().to_owned();

    // Page 2 using next_cursor
    let page2_req = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "usage_history",
            "arguments": { "cursor": cursor, "limit": 2, "format": "compact" }
        }
    });
    let page2 = run_frames(&mut server, &[&page2_req.to_string()]);
    let sc2 = &page2[0]["result"]["structuredContent"];
    assert_eq!(sc2["available"], true);
    assert_eq!(sc2["count"], 2);
    assert_eq!(sc2["partial"], false);
    assert!(sc2["next_cursor"].is_null());
    assert!(sc2["observations"]["columns"].is_array());

    // Mutate readings.csv -> old cursor must trigger restart_scan
    tmp.write("readings.csv", "2026-11-19 10:00:00, 99.0\n");
    let stale_cur = run_frames(&mut server, &[&page2_req.to_string()]);
    assert_eq!(stale_cur[0]["result"]["isError"], true);
    assert_eq!(
        stale_cur[0]["result"]["structuredContent"]["reason"],
        "restart_scan"
    );

    // Out-of-range percent triggers malformed_history (never silently skipped)
    tmp.write("readings.csv", "2026-11-19 10:00:00, 150.0\n");
    let malformed = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"usage_history","arguments":{}}}"#],
    );
    assert_eq!(malformed[0]["result"]["isError"], true);
    assert_eq!(
        malformed[0]["result"]["structuredContent"]["reason"],
        "malformed_history"
    );
    assert_eq!(
        malformed[0]["result"]["structuredContent"]["detail"],
        "out_of_range"
    );
}

#[test]
fn test_team_gate_pre_reset_burn_requires_a_valid_poll_and_no_future_failed_check() {
    let tmp = TempDir::new("team_gate_burn");
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 80.0, 80.0);
    tmp.write(
        "daemon/toggles.json",
        r#"{"provider_pacing":{"codex":{"pre_reset_burn_window_mins":30}}}"#,
    );
    let mut status: Value =
        serde_json::from_slice(&fs::read(tmp.path.join("daemon/status.json")).unwrap()).unwrap();
    status["meters"]["codex"]["primary"]["resets_at_epoch"] = json!(FIXED_NOW + 900.0);
    let check = |status: &Value, burn: bool| {
        tmp.write("daemon/status.json", &status.to_string());
        let args = json!({"pool": "openai-workers"});
        let gate = fw_mcp::tools::team_gate::handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW)
            .unwrap()
            .payload;
        assert_eq!(gate["state"], if burn { "open" } else { "hold" }, "{gate}");
        let providers = &gate["pools"][0]["burn_providers"];
        assert_eq!(*providers, if burn { json!(["openai"]) } else { Value::Null });
    };
    check(&status, true);
    status["error"] = json!(fw_core::pacing::NO_CLAUDE_USAGE);
    check(&status, true);
    status["error"] = json!("poll failed");
    check(&status, false);
    status["error"] = Value::Null;
    status["meters"]["codex"]["last_error"] = json!({"error": "timeout", "checked_at": FIXED_NOW + 1.0});
    check(&status, false);
    status["meters"]["codex"]["last_error"]["checked_at"] = json!(FIXED_NOW - 15.0);
    check(&status, true);
}

#[test]
fn test_team_gate_estop_holds_all_pools_until_clear() {
    let tmp = TempDir::new("team_gate_estop");
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 80.0, 35.0);
    fs::create_dir_all(tmp.path.join("daemon")).unwrap();
    let check = |args: Value| {
        fw_mcp::tools::team_gate::handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW)
            .unwrap()
            .payload
    };
    for marker in ["daemon/ESTOP", ".daemon.estop-latch"] {
        let path = tmp.path.join(marker);
        fs::write(&path, b"Orbis ESTOP\n").unwrap();
        let result = check(json!({}));
        assert_eq!(result["state"], "hold");
        assert_eq!(result["reason"], "estop_active");
        assert_eq!(result["admitted"], false);
        let pools = result["pools"].as_array().unwrap();
        assert!(!pools.is_empty());
        for pool in pools {
            assert_eq!(pool["state"], "hold");
            assert_eq!(pool["reason"], "estop_active");
            assert!(pool.get("step_down").is_none(), "{pool}");
        }
        let compact = check(json!({"compact": true}));
        assert_eq!(compact["counts"]["step_down"], 0);
        assert_eq!(compact["counts"]["hold"], compact["counts"]["total"]);
        for pool in compact["pools"].as_array().unwrap() {
            assert!(pool.get("step_down").is_none(), "{pool}");
        }
        fs::remove_file(path).unwrap();
        // The fixture is over pace, so ESTOP above suppressed a real step-down.
        assert_eq!(check(json!({"pool":"anthropic-workers"}))["state"], "step_down");
        assert_eq!(check(json!({"pool":"local-workers"}))["state"], "open");
    }
}

#[test]
fn gate_checks_decimal_gap_and_rejects_explicit_empty_limits() {
    let tmp = TempDir::new("decimal_gate");
    let args = json!({"pool": "test-workers"});
    let mut config = json!({"dispatch_gate": {"enabled": true, "step_down": false, "pools": {
        "test-workers": {"agents": ["Worker"], "meters": ["openai/five_hour"]}
    }}});
    let run = |config: &Value, pct| {
        tmp.write("config.json", &config.to_string());
        let status = json!({"updated_at": FIXED_NOW, "meters": {"codex": {
            "ok": true, "stale": false, "as_of": FIXED_NOW, "checked_at": FIXED_NOW,
            "primary": {"window_min": 300, "pct": pct, "resets_at_epoch": FIXED_NOW + 17541.0}
        }}});
        tmp.write("daemon/status.json", &status.to_string());
        fw_mcp::tools::team_gate::handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW)
            .unwrap().payload
    };
    assert_eq!(run(&config, 2.55)["state"], "open");
    let held = run(&config, 2.56);
    assert_eq!(held["reason"], "over_pace");
    assert_eq!(held["pools"][0]["gap_pts"], 0.1);
    for limits in [Value::Null, json!({})] {
        config["dispatch_gate"]["pools"]["test-workers"]["rate_limits"] = limits;
        let invalid = run(&config, 2.55);
        assert_eq!(invalid["state"], "hold");
        assert_eq!(invalid["errors"], json!(["pool_rate_limits_invalid:test-workers"]));
    }
}

#[test]
fn codex_applicability_holds_the_pool_on_malformed_flags() {
    let tmp = TempDir::new("codex_applicability");
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 20.0, 20.0);
    let config = json!({"dispatch_gate": {"enabled": true, "pools": {
        "workers": {"agents": ["Worker"], "meters": ["openai/five_hour", "openai/weekly"]}
    }}});
    tmp.write("config.json", &config.to_string());
    let args = json!({"pool": "workers"});
    let check = || {
        fw_mcp::tools::team_gate::handle_call(&tmp.path, args.as_object().unwrap(), FIXED_NOW)
            .unwrap()
            .payload
    };
    assert_eq!(check()["state"], "open");
    let raw = fs::read(tmp.path.join("daemon/status.json")).unwrap();
    let mut status: Value = serde_json::from_slice(&raw).unwrap();
    for flag in [json!("false"), json!(0), Value::Null] {
        status["meters"]["codex"]["five_hour_applicable"] = flag;
        tmp.write("daemon/status.json", &status.to_string());
        let result = check();
        assert_eq!(result["state"], "hold");
        assert_eq!(result["reason"], "unknown");
        assert_eq!(result["admitted"], false);
        assert_eq!(result["pools"][0]["meter"], "openai/five_hour");
    }
}

#[test]
fn test_team_gate_decisions_latch_toggle_and_corrupt_config() {
    let tmp = TempDir::new("team_gate");
    // claude weekly at 80% with 3 days left (elapsed ~57.1%) -> over_pace (+22.9) -> step_down
    // codex weekly at 35% with 4 days left (elapsed ~42.9%) -> at_or_under_pace -> open
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 80.0, 35.0);

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"local-workers"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"openai-workers"}}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"anthropic-workers"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"team_gate","arguments":{"compact":true}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"missing-pool"}}}"#,
        ],
    );

    assert_eq!(res[0]["result"]["structuredContent"]["state"], "open");
    assert_eq!(res[0]["result"]["structuredContent"]["reason"], "no_meter");

    assert_eq!(res[1]["result"]["structuredContent"]["state"], "open");
    assert_eq!(
        res[1]["result"]["structuredContent"]["reason"],
        "at_or_under_pace"
    );

    // Over pace with step_down enabled advertises advisory step_down
    assert_eq!(res[2]["result"]["structuredContent"]["state"], "step_down");
    assert_eq!(res[2]["result"]["structuredContent"]["reason"], "over_pace");

    // Compact summary omits open pools
    let compact = &res[3]["result"]["structuredContent"];
    assert_eq!(compact["counts"]["total"], 5);
    assert_eq!(compact["counts"]["open"], 4);
    assert_eq!(compact["counts"]["step_down"], 1);
    assert_eq!(compact["pools"].as_array().unwrap().len(), 1);

    // Unknown pool fails closed
    assert_eq!(res[4]["result"]["isError"], true);
    assert_eq!(res[4]["result"]["structuredContent"]["state"], "hold");
    assert_eq!(
        res[4]["result"]["structuredContent"]["reason"],
        "unknown_pool"
    );

    // Switch off dispatch_gate.mcp_tool -> hidden from tools/list and fail-closed hold on call
    tmp.write("config.json", r#"{"dispatch_gate":{"mcp_tool":false}}"#);
    let off_res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"team_gate","arguments":{}}}"#,
        ],
    );
    let names: Vec<&str> = off_res[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(!names.contains(&"team_gate"));
    assert_eq!(off_res[1]["result"]["isError"], true);
    assert_eq!(off_res[1]["result"]["structuredContent"]["state"], "hold");
    assert_eq!(
        off_res[1]["result"]["structuredContent"]["reason"],
        "tool_switched_off"
    );

    // Corrupt config.json -> fails closed with input_unreadable
    tmp.write("config.json", "{corrupt");
    let bad_cfg = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"team_gate","arguments":{}}}"#],
    );
    assert_eq!(bad_cfg[0]["result"]["isError"], true);
    assert_eq!(bad_cfg[0]["result"]["structuredContent"]["state"], "hold");
    assert_eq!(
        bad_cfg[0]["result"]["structuredContent"]["input_unreadable"],
        true
    );
    assert_eq!(
        bad_cfg[0]["result"]["structuredContent"]["reason"],
        "input_unreadable"
    );
}

#[test]
fn test_commercial_neutral_labels_in_wire_output_and_sources() {
    let personal_re = Regex::new(r"(?i)(?:^|[^a-z0-9])(?:ariel|mai|neon|c-watchdog)(?:$|[^a-z0-9])").unwrap();
    let persona_tc_re = Regex::new(r"(?i)/tc(?:$|[^a-z0-9])").unwrap();
    let bare_tc_re = Regex::new(r"(?i)(?:^|[^a-z0-9])tc(?:$|[^a-z0-9])").unwrap();

    let tmp = TempDir::new("neutrality");
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 40.0, 30.0);
    write_balance_input(&tmp, FIXED_NOW, "S");

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"usage_status","arguments":{"verbose":true}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"pace_status","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"team_gate","arguments":{}}}"#,
        ],
    );

    for resp in &res {
        let serialized = serde_json::to_string(resp).unwrap();
        assert!(
            !personal_re.is_match(&serialized),
            "personal name leaked in MCP response: {serialized}"
        );
        assert!(
            !persona_tc_re.is_match(&serialized),
            "persona /TC leaked in MCP response: {serialized}"
        );
        assert!(
            !bare_tc_re.is_match(&serialized),
            "bare TC leaked in MCP response: {serialized}"
        );
    }
    let pace_lines = res[3]["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    for line in pace_lines {
        let s = line.as_str().unwrap();
        for legacy in ["C ", "N ", "S ", "AC "] {
            assert!(
                !s.starts_with(legacy),
                "legacy agent letter prefix {legacy:?} leaked in pace_status line: {s}"
            );
        }
    }

    // Verify all Rust source files in src/ are also free of personal/internal labels.
    let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    fn scan_dir(dir: &Path, re1: &Regex, re2: &Regex, re3: &Regex) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                scan_dir(&path, re1, re2, re3);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                let text = fs::read_to_string(&path).unwrap();
                assert!(
                    !re1.is_match(&text),
                    "personal name in {}",
                    path.display()
                );
                assert!(
                    !re2.is_match(&text),
                    "persona /TC in {}",
                    path.display()
                );
                assert!(
                    !re3.is_match(&text),
                    "bare TC in {}",
                    path.display()
                );
            }
        }
    }
    scan_dir(&src_root, &personal_re, &persona_tc_re, &bare_tc_re);
}

#[test]
fn deferred_stdio_discovers_only_enabled_tools_and_notifies_on_unlock() {
    let tmp = TempDir::new("deferred_stdio");
    let mut child = Command::new(env!("CARGO_BIN_EXE_fw-mcp"))
        .arg("--skill-dir")
        .arg(&tmp.path)
        .arg("--defer-tools")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let search = |id, query| json!({
        "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": "tool_search", "arguments": { "query": query } }
    });
    let list = |id| json!({ "jsonrpc": "2.0", "id": id, "method": "tools/list" });
    let mut input = child.stdin.take().unwrap();
    for request in [
        json!({"jsonrpc":"2.0","id":1,"method":"initialize"}),
        list(2),
        json!({"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"usage_status"}}),
        search(3, "collab_read"),
        search(4, "usage_status"),
        search(5, "usage_status"),
        list(6),
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"usage_status"}}),
    ] {
        writeln!(input, "{request}").unwrap();
    }
    drop(input);
    let response = child.wait_with_output().unwrap();
    assert!(response.status.success());
    let output = std::str::from_utf8(&response.stdout).unwrap();
    let frames: Vec<Value> = output.lines().map(|line| {
        assert!(line.len() < 10_000);
        serde_json::from_str(line).unwrap()
    }).collect();
    assert_eq!(frames.len(), 9);
    assert_eq!(frames[0]["result"]["capabilities"]["tools"]["listChanged"], true);
    let names = |frame: &Value| -> Vec<String> {
        frame["result"]["tools"].as_array().unwrap().iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned()).collect()
    };
    let mut direct = names(&frames[1]);
    direct.sort();
    assert_eq!(direct, ["delegate_task", "orchestrator_capabilities", "task_status", "tool_search"]);
    let search_result = |frame: &Value| -> Value {
        serde_json::from_str(frame["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
    };
    assert_eq!(frames[2]["error"]["code"], ERR_INVALID_PARAMS);
    assert_eq!(search_result(&frames[3])["tools"], json!([]));
    assert_eq!(search_result(&frames[4])["tools"][0]["name"], "usage_status");
    assert_eq!(frames[5]["method"], "notifications/tools/list_changed");
    assert!(frames[5].get("id").is_none());
    assert_eq!(search_result(&frames[6]), search_result(&frames[4]));
    assert!(names(&frames[7]).iter().any(|name| name == "usage_status"));
    assert_eq!(frames[8]["result"]["isError"], false);
}

#[test]
fn deferred_tool_list_paginates_full_schemas_under_the_inline_limit() {
    let tmp = TempDir::new("deferred_pages");
    let mut config = ServerConfig::eager(tmp.path.clone());
    config.exposure_mode = fw_mcp::tool_exposure::ToolExposureMode::Deferred;
    let mut server = McpServer::new(config);
    // Exact names ensure each search unlocks the tool irrespective of other results.
    let catalog = fw_mcp::tools::list_tools(&tmp.path);
    for tool in &catalog {
        server.handle_value(json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "tool_search", "arguments": { "query": tool["name"] } }
        })).unwrap();
    }
    let mut params = json!({});
    let mut listed = Vec::new();
    let mut pages = 0;
    for _ in 0..=catalog.len() {
        let frame = server.handle_value(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": params
        })).unwrap();
        assert!(frame.to_string().len() < 10_000);
        pages += 1;
        listed.extend(frame["result"]["tools"].as_array().unwrap().iter().cloned());
        let Some(next) = frame["result"].get("nextCursor") else { break };
        params = json!({ "cursor": next });
    }
    assert!(pages > 1);
    assert_eq!(&listed[..catalog.len()], &catalog);
    assert_eq!(listed[catalog.len()]["name"], "tool_search");
}

#[test]
fn test_binary_stdio_round_trip_and_clean_eof() {
    let tmp = TempDir::new("binary_stdio");
    let now_approx = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    write_fresh_usage_fixtures(&tmp, now_approx, 30.0, 25.0);
    write_balance_input(&tmp, now_approx, "S");
    let queue_path = tmp.write(
        "queue.md",
        "# To-Do\n## FW\n- **Ship native MCP** · owner: Worker A · state: ready · updated: 2026-11-20 06:00 UTC\n",
    );
    tmp.write("readings.csv", "2026-11-19 10:00:00, 30.0, 10.0\n");

    let bin = env!("CARGO_BIN_EXE_fw-mcp");
    let mut child = Command::new(bin)
        .arg("--eager-tools")
        .arg("--skill-dir")
        .arg(&tmp.path)
        .arg("--queue-file")
        .arg(&queue_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-mcp binary");

    {
        let stdin = child.stdin.as_mut().expect("child stdin");
        let requests = [
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"usage_status","arguments":{"compact":true}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"pace_status","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"queue_status","arguments":{}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-11-18T00:00:00Z","end":"2026-11-21T00:00:00Z"}}}"#,
            r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"local-workers"}}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7,"reason":"done"}}"#,
            r#"{"jsonrpc":"2.0","id":8,"method":"ping"}"#,
        ];
        for req in requests {
            writeln!(stdin, "{req}").expect("write request");
        }
        stdin.flush().expect("flush stdin");
        // Drop stdin to trigger clean EOF shutdown.
    }

    let output = child.wait_with_output().expect("wait for fw-mcp");
    assert!(
        output.status.success(),
        "fw-mcp exited with non-zero status: {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout_text = String::from_utf8(output.stdout).expect("stdout must be valid UTF-8");
    let lines: Vec<Value> = stdout_text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("valid JSON-RPC line"))
        .collect();
    assert_eq!(lines.len(), 8);
    assert_eq!(lines[0]["result"]["serverInfo"]["name"], "fw");
    assert_eq!(lines[1]["result"]["tools"].as_array().unwrap().len(), DEFAULT_TOOL_COUNT);
    assert_eq!(lines[2]["result"]["structuredContent"]["available"], true);
    assert_eq!(lines[3]["result"]["structuredContent"]["available"], true);
    assert_eq!(lines[4]["result"]["structuredContent"]["matched"], 1);
    assert_eq!(lines[5]["result"]["structuredContent"]["count"], 1);
    assert_eq!(lines[6]["result"]["structuredContent"]["state"], "open");
    assert_eq!(lines[7]["result"], json!({}));
}

#[test]
fn test_team_gate_hysteresis_throttle_and_failover() {
    let tmp = TempDir::new("team_gate_advanced");
    // openai/weekly at 42.6% with 4 days left (elapsed = 42.9%, gap = -0.3 pts)
    // Since reopen_margin_pts = 0.5, a latched pool at gap -0.3 stays in reopen_wait!
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 40.0, 42.6);

    tmp.write(
        "config.json",
        &json!({
            "dispatch_gate": {
                "step_down": false,
                "throttle": true,
                "failover": true,
                "pools": {
                    "openai-workers": {
                        "agents": ["Worker A"],
                        "dispatchers": ["Orchestrator"],
                        "meters": ["openai/weekly"],
                        "failover": "local-workers"
                    },
                    "anthropic-workers": {
                        "agents": ["Claude worker"],
                        "dispatchers": ["Orchestrator"],
                        "meters": ["anthropic/weekly"],
                        "failover": "local-workers"
                    }
                }
            }
        })
        .to_string(),
    );

    // Prior daemon/team_gate.json latches openai-workers
    tmp.write(
        "daemon/team_gate.json",
        &json!({
            "schema": "fw.team_gate/1",
            "updated_at": FIXED_NOW - 60.0,
            "pools": {
                "openai-workers": {
                    "state": "hold",
                    "reason": "over_pace",
                    "latched": true,
                    "since": FIXED_NOW - 300.0
                }
            }
        })
        .to_string(),
    );

    // Active 429 cooldown on anthropic
    tmp.write(
        "daemon/throttle.json",
        &json!({
            "schema": "fw.throttle/1",
            "updated_at": FIXED_NOW - 10.0,
            "providers": {
                "anthropic": {
                    "cooldown_until": FIXED_NOW + 120.0,
                    "events": [[FIXED_NOW - 10.0, 1000]]
                }
            }
        })
        .to_string(),
    );

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"openai-workers"}}}"#,
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"anthropic-workers"}}}"#,
        ],
    );

    let openai = &res[0]["result"]["structuredContent"];
    assert_eq!(openai["state"], "hold");
    assert_eq!(openai["reason"], "reopen_wait");
    assert_eq!(openai["failover"], "local-workers");

    let anth = &res[1]["result"]["structuredContent"];
    assert_eq!(anth["state"], "hold");
    assert_eq!(anth["reason"], "cooldown");
    assert_eq!(anth["failover"], "local-workers");
    assert_eq!(anth["pools"][0]["retry_at"], FIXED_NOW + 120.0);
}

#[test]
fn test_usage_history_dst_gap_and_unterminated_line() {
    let tmp = TempDir::new("history_dst_gap");
    tmp.write("config.json", r#"{"timezone":"America/Los_Angeles"}"#);
    // 2026-03-08 02:30 does not exist in America/Los_Angeles (spring-forward DST gap)
    tmp.write("readings.csv", "2026-03-08 02:30:00, 10.0\n");

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-03-08T00:00:00Z","end":"2026-03-09T00:00:00Z"}}}"#],
    );
    let sc = &res[0]["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["coverage"]["uncertain"], 1);
    assert_eq!(sc["uncertain"][0]["detail"], "nonexistent_local_time");

    // Unterminated final data line fails closed
    tmp.write("readings.csv", "2026-11-19 10:00:00, 20.0");
    let unterm = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"usage_history","arguments":{}}}"#],
    );
    assert_eq!(unterm[0]["result"]["isError"], true);
    assert_eq!(
        unterm[0]["result"]["structuredContent"]["detail"],
        "unterminated_last_line"
    );
}

#[test]
fn test_nul_params_and_invalid_id_types_rejected() {
    let tmp = TempDir::new("nul_and_ids");
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"queue_status","arguments":{"owner":"bad\u0000name"}}}"#,
        ],
    );
    assert_eq!(res.len(), 3);
    assert_eq!(res[0]["error"]["code"], ERR_INVALID_REQUEST);
    assert_eq!(res[1]["error"]["code"], ERR_INVALID_REQUEST);
    // Escaped \u0000 is now rejected directly by strict_json at frame parse time.
    assert_eq!(res[2]["error"]["code"], ERR_PARSE);

    // Direct Value callers passing embedded NUL in params remain protected with ERR_INVALID_PARAMS.
    let direct = server
        .handle_value(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "queue_status", "arguments": {"owner": "bad\0name"}}
        }))
        .expect("response expected");
    assert_eq!(direct["error"]["code"], ERR_INVALID_PARAMS);
    assert_eq!(direct["id"], 4);
}

#[test]
fn test_queue_status_bounded_parsing_large_headings_and_row_cap() {
    let tmp = TempDir::new("queue_bounded");
    let big_section = "S".repeat(50_000);
    let big_area = "A".repeat(50_000);
    let mut content = String::new();
    content.push_str("# ");
    content.push_str(&big_section);
    content.push('\n');
    content.push_str("## ");
    content.push_str(&big_area);
    content.push('\n');
    for i in 0..300usize {
        content.push_str(&format!(
            "- **Task {i}** · owner: Worker A · state: queued · updated: 2026-11-20 05:00 UTC\n"
        ));
        if i == 0 {
            content.push_str("  first item detail 1\n  first item detail 2\n");
        } else if i == 10 {
            content.push_str("  beyond-limit detail line\n");
        }
    }
    let queue_path = tmp.write("big-queue.md", &content);

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    cfg.queue_file = Some(queue_path);
    let mut server = McpServer::new(cfg);

    let res = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"queue_status","arguments":{"limit":5}}}"#],
    );
    let sc = &res[0]["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["matched"], 300);
    assert_eq!(sc["limit"], 5);
    assert_eq!(sc["limited"], true);
    assert_eq!(sc["counts_truncated"], true);
    let items = sc["items"].as_array().unwrap();
    assert_eq!(items.len(), 5);
    assert_eq!(items[0]["title"], "Task 0");
    assert_eq!(items[0]["detail_lines"], 2);
    assert_eq!(items[0]["truncated"], true);
    assert_eq!(items[0]["section"].as_str().unwrap().chars().count(), 300);
    assert_eq!(items[0]["area"].as_str().unwrap().chars().count(), 300);
    assert_eq!(items[4]["title"], "Task 4");
}

#[test]
fn test_usage_history_strict_json_config_parsing() {
    let tmp = TempDir::new("history_strict_cfg");
    tmp.write("readings.csv", "2026-11-19 10:00:00, 25.0\n");

    // Duplicate key in config.json must be rejected by strict_json -> config_ignored fallback
    tmp.write(
        "config.json",
        r#"{"timezone":"UTC","timezone":"Europe/London"}"#,
    );
    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    let dup_res = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-11-18T00:00:00Z","end":"2026-11-20T00:00:00Z"}}}"#],
    );
    let sc = &dup_res[0]["result"]["structuredContent"];
    assert_eq!(sc["available"], true);
    assert_eq!(sc["timezone"], "America/Los_Angeles");
    assert_eq!(sc["timezone_source"], "ledger_default");
    assert!(sc["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "config_ignored"));

    // Escaped NUL in config.json must also be rejected by strict_json -> config_ignored
    tmp.write("config.json", r#"{"timezone":"UTC\u0000"}"#);
    let nul_res = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-11-18T00:00:00Z","end":"2026-11-20T00:00:00Z"}}}"#],
    );
    let sc2 = &nul_res[0]["result"]["structuredContent"];
    assert_eq!(sc2["timezone_source"], "ledger_default");
    assert!(sc2["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "config_ignored"));

    // Valid UTF-8 BOM config.json is accepted via strict_json
    tmp.write("config.json", "\u{feff}{\"timezone\":\"UTC\"}");
    let bom_res = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"usage_history","arguments":{"start":"2026-11-18T00:00:00Z","end":"2026-11-20T00:00:00Z"}}}"#],
    );
    let sc3 = &bom_res[0]["result"]["structuredContent"];
    assert_eq!(sc3["available"], true);
    assert_eq!(sc3["timezone"], "UTC");
    assert_eq!(sc3["timezone_source"], "config");
}

#[test]
fn test_team_gate_step_down_requires_eligible_recipient_and_worker_drivers() {
    let tmp = TempDir::new("team_gate_stepdown_elig");
    // claude weekly 80% (over_pace), codex weekly 99.5% (at_cap)
    write_fresh_usage_fixtures(&tmp, FIXED_NOW, 80.0, 99.5);

    let mut cfg = ServerConfig::eager(tmp.path.clone());
    cfg.fixed_now = Some(FIXED_NOW);
    let mut server = McpServer::new(cfg);

    // 1. Empty worker_drivers -> cannot step down, must HOLD with no step_down field
    tmp.write(
        "config.json",
        &json!({
            "dispatch_gate": {
                "step_down": true,
                "worker_drivers": {}
            }
        })
        .to_string(),
    );
    let empty_drv = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"anthropic-workers"}}}"#],
    );
    let sc1 = &empty_drv[0]["result"]["structuredContent"];
    assert_eq!(sc1["state"], "hold");
    assert_eq!(sc1["reason"], "over_pace");
    assert!(sc1["pools"][0].get("step_down").is_none());

    // 2. worker_drivers lacks anthropic (only maps codex -> openai) -> anthropic-workers must HOLD
    tmp.write(
        "config.json",
        &json!({
            "dispatch_gate": {
                "step_down": true,
                "worker_drivers": {"codex": "openai"}
            }
        })
        .to_string(),
    );
    let missing_prov = run_frames(
        &mut server,
        &[r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"anthropic-workers"}}}"#],
    );
    let sc2 = &missing_prov[0]["result"]["structuredContent"];
    assert_eq!(sc2["state"], "hold");
    assert!(sc2["pools"][0].get("step_down").is_none());

    // 3. Pool with only orchestrator / pool-name agents has no eligible worker recipient -> HOLD
    //    Also test agent query for pool name vs eligible worker vs dual-pool hard-held worker.
    tmp.write(
        "config.json",
        &json!({
            "dispatch_gate": {
                "step_down": true,
                "pools": {
                    "orch-only": {
                        "agents": ["Orchestrator", "orch-only"],
                        "dispatchers": ["Orchestrator"],
                        "meters": ["anthropic/weekly"]
                    },
                    "anthropic-workers": {
                        "agents": ["Claude worker", "Dual worker", "anthropic-workers"],
                        "dispatchers": ["Orchestrator"],
                        "meters": ["anthropic/weekly"]
                    },
                    "openai-workers": {
                        "agents": ["Dual worker", "openai-workers"],
                        "dispatchers": ["Orchestrator"],
                        "meters": ["openai/weekly"]
                    }
                }
            }
        })
        .to_string(),
    );
    let elig = run_frames(
        &mut server,
        &[
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"team_gate","arguments":{"pool":"orch-only"}}}"#,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"team_gate","arguments":{"agent":"anthropic-workers"}}}"#,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"team_gate","arguments":{"agent":"Dual worker"}}}"#,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"team_gate","arguments":{"agent":"Claude worker"}}}"#,
        ],
    );
    // orch-only: no eligible worker recipient -> hold
    assert_eq!(elig[0]["result"]["structuredContent"]["state"], "hold");
    assert!(elig[0]["result"]["structuredContent"]["pools"][0]
        .get("step_down")
        .is_none());

    // agent="anthropic-workers" (pool name, not worker identity) -> hold
    assert_eq!(elig[1]["result"]["structuredContent"]["state"], "hold");
    assert!(elig[1]["result"]["structuredContent"]["pools"][0]
        .get("step_down")
        .is_none());

    // agent="Dual worker" is also in openai-workers (at_cap hard hold) -> hold, no step_down.
    // Parity with team_gate.py: once step_down is stripped from anthropic-workers, both held pools
    // are hard holds, so the top-level reason comes from the first sorted hard pool ("over_pace")
    // while openai-workers reports "at_cap".
    assert_eq!(elig[2]["result"]["structuredContent"]["state"], "hold");
    assert_eq!(elig[2]["result"]["structuredContent"]["reason"], "over_pace");
    let dual_pools = elig[2]["result"]["structuredContent"]["pools"]
        .as_array()
        .unwrap();
    assert_eq!(dual_pools.len(), 2);
    assert_eq!(dual_pools[0]["pool"], "anthropic-workers");
    assert_eq!(dual_pools[0]["reason"], "over_pace");
    assert_eq!(dual_pools[1]["pool"], "openai-workers");
    assert_eq!(dual_pools[1]["reason"], "at_cap");
    for p in dual_pools {
        assert!(p.get("step_down").is_none());
    }

    // agent="Claude worker" is eligible and only in anthropic-workers -> step_down advertised!
    assert_eq!(elig[3]["result"]["structuredContent"]["state"], "step_down");
    assert_eq!(
        elig[3]["result"]["structuredContent"]["pools"][0]["step_down"],
        "anthropic"
    );
}
