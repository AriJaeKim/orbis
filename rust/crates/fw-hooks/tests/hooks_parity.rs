use fw_hooks::core_compat::json::{
    format_py_g, format_round_ties_even_int, parse_strict, round_ties_even, strict_u64,
    to_python_json, JsonError, JsonLimits, NonFinitePolicy,
};
use fw_hooks::core_compat::pacing::{
    casefold, meter_pace, pacing, parse_iso_timestamp, MeterIdentity, MeterPace, MeterReading,
};
use fw_hooks::core_compat::storage::{lock_sidecar, LockError};
use fw_hooks::dispatch_gate_hook as dgh;
use fw_hooks::guards::{self, ALLOW, BRANCHES, PATHS};
use fw_hooks::saved_view::{self, ProjectedWindow};
use fw_hooks::team_gate as tg;
use fw_hooks::usage_hook as uh;
use fw_hooks::usage_statusline as sl;
use serde_json::{json, Value};
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const NOW: f64 = 1_800_000_000.0;
static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..100 {
            let seq = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let p = base.join(format!("fw-hooks-{prefix}-{pid}-{nanos:08x}-{seq}"));
            if fs::create_dir(&p).is_ok() {
                return Self { path: p };
            }
        }
        panic!("could not create temp dir");
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn shim_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fw-hook-shim"))
}

fn run_shim(args: &[&str], stdin_bytes: &[u8]) -> (i32, Vec<u8>, Vec<u8>) {
    let mut child = Command::new(shim_bin())
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-hook-shim");
    {
        use std::io::Write;
        let mut s = child.stdin.take().unwrap();
        let _ = s.write_all(stdin_bytes);
    }
    let out = child.wait_with_output().expect("wait fw-hook-shim");
    (out.status.code().unwrap_or(-1), out.stdout, out.stderr)
}

#[test]
fn token_guards_use_registered_modes_and_leave_range_reads_untouched() {
    let dir = TempDir::new("token-guards");
    let config = dir.path().join("hooks.json");
    let file = dir.path().join("large.rs");
    fs::write(&file, "let x = 1;\n".repeat(401)).unwrap();
    let invoke = |module: &str, tool: &str, input: Value| {
        let event = json!({"hook_event_name":"PreToolUse","session_id":"test","cwd":dir.path(),
                           "tool_name":tool,"tool_input":input});
        let (code, stdout, stderr) = run_shim(
            &["--config", config.to_str().unwrap(), "--module", module],
            &serde_json::to_vec(&event).unwrap(),
        );
        assert_eq!(code, 0, "{stderr:?}");
        serde_json::from_slice::<Value>(&stdout).unwrap()
    };
    let read = "surgical_read_guard";
    let cache = "prompt_cache_guard";
    let whole = json!({"AbsolutePath":"large.rs"});
    fs::write(&config, r#"{"enabled":true}"#).unwrap();
    assert_eq!(invoke(read, "view_file", whole.clone()), json!({}));
    fs::write(&config, json!({"enabled":true,"modules":{
        (read):{"enabled":true},(cache):{"enabled":true,"strict":true}
    }}).to_string()).unwrap();
    for path in ["Path", "absolute_path"] {
        let params = json!({(path):"large.rs","file_path":"missing.rs","path":"missing.rs"});
        let hint = invoke(read, "read_file", params);
        assert!(hint["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("outline"));
    }
    assert_eq!(invoke(read, "read_file", json!({"Path":"missing.rs","path":"large.rs"})), json!({}));
    let hint = invoke(read, "view_file", whole.clone());
    let output = &hint["hookSpecificOutput"];
    assert!(output["additionalContext"].as_str().unwrap().contains("outline"));
    assert!(output.get("permissionDecision").is_none() && output.get("updatedInput").is_none());
    for mut input in [json!({"StartLine":1,"EndLine":10}), json!({"offset":0,"limit":50}), json!({"limit":1})] {
        input["file_path"] = json!(file);
        assert_eq!(invoke(read, "Read", input), json!({}));
    }
    assert_eq!(invoke(read, "Read", json!({"file_path":file,"offset":10})), hint);
    assert_eq!(invoke(read, "Write", whole), json!({}));
    assert_eq!(invoke(read, "Read", json!({"file_path":"missing.rs"})), json!({}));
    let denied = invoke(cache, "Edit", json!({"file_path":"GEMINI.md"}));
    assert_eq!(denied["hookSpecificOutput"]["permissionDecision"], "deny");
}

#[test]
fn advisory_errors_allow_and_strict_tool_failures_ask() {
    use std::io::{self, Read};
    struct InterruptedInput;
    impl Read for InterruptedInput {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("hook input unavailable"))
        }
    }
    const LIMIT_BYTES: usize = 128;
    let dir = TempDir::new("token-guard-errors");
    let config = dir.path().join("hooks.json");
    for (module, settings, strict) in [
        ("surgical_read_guard", json!({"enabled":true,"on_error":"ask"}), false),
        ("prompt_cache_guard", json!({"enabled":true}), false),
        ("prompt_cache_guard", json!({"enabled":true,"strict":true}), true),
    ] {
        let cli = guards::GuardCli { config: config.clone(), module: module.to_owned() };
        fs::write(&config, json!({"enabled":true,"limits":{"input_bytes":LIMIT_BYTES},
            "modules":{(module):settings}}).to_string()).unwrap();
        let pre = br#"{"hook_event_name":"PreToolUse","tool_input":{},"session_id":"s","tool_name":"edit_file"}"#;
        let duplicate = br#"{"hook_event_name":"UserPromptSubmit","hook_event_name":"PreToolUse"}"#;
        let oversized = [pre.as_slice(), &[b' '; LIMIT_BYTES]].concat();
        for output in [
            guards::run_with_reader(&cli, InterruptedInput),
            guards::run_with_reader(&cli, oversized.as_slice()),
            guards::run_with_reader(&cli, duplicate.as_slice()),
            guards::run_with_reader(&cli, pre.as_slice()),
            guards::run_with_reader(&cli, b"{".as_slice()),
        ] {
            if strict {
                let value: Value = serde_json::from_str(&output).unwrap();
                assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "ask");
            } else {
                assert_eq!(output, ALLOW);
            }
        }
        if strict {
            let agy = br#"{"hookEventName":"PreInvocation","sessionId":"agy","activeContextTokens":100001,"idleSecs":301}"#;
            let hint: Value = serde_json::from_str(&guards::run_with_reader(&cli, &agy[..])).unwrap();
            assert_eq!(hint["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
            assert!(hint["hookSpecificOutput"]["additionalContext"].is_string());
            let partial = br#"{"hookEventName":"PreInvocation","prompt":""#;
            assert_eq!(guards::run_with_reader(&cli, partial.as_slice().chain(InterruptedInput)), ALLOW);
            let mixed = br#"{"hookEventName":"PreInvocation","hook_event_name":"PreToolUse"}"#;
            let result: Value = serde_json::from_str(&guards::run_with_reader(&cli, &mixed[..])).unwrap();
            assert_eq!(result["hookSpecificOutput"]["permissionDecision"], "ask");
        }
        let submit = br#"{"hook_event_name":"UserPromptSubmit","stop_hook_active":"bad"}"#;
        assert_eq!(guards::run_with_reader(&cli, submit.as_slice()), ALLOW);
        let header = br#"{"hook_event_name":"UserPromptSubmit","prompt":""#;
        assert_eq!(guards::run_with_reader(&cli, header.as_slice().chain(InterruptedInput)), ALLOW);
        let oversized = [header.as_slice(), &[b'x'; LIMIT_BYTES], b"\"}"].concat();
        assert_eq!(guards::run_with_reader(&cli, oversized.as_slice()), ALLOW);
        let with_bom = [b"\xEF\xBB\xBF".as_slice(), &oversized].concat();
        assert_eq!(guards::run_with_reader(&cli, with_bom.as_slice()), ALLOW);
    }
}

#[test]
fn invalid_config_never_prompts_for_read_advice_or_prompt_submission() {
    let dir = TempDir::new("invalid-token-guard-config");
    let config = dir.path().join("hooks.json");
    fs::write(&config, "{").unwrap();
    let mut cli = guards::GuardCli { config, module: "surgical_read_guard".to_owned() };
    let pre = br#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{}}"#;
    assert_eq!(guards::run_with_reader(&cli, pre.as_slice()), ALLOW);
    cli.module = "prompt_cache_guard".to_owned();
    let submit = br#"{"hook_event_name":"UserPromptSubmit","prompt":"hello"}"#;
    assert_eq!(guards::run_with_reader(&cli, submit.as_slice()), ALLOW);
    let output = guards::run_with_reader(&cli, pre.as_slice());
    let value: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["hookSpecificOutput"]["permissionDecision"], "ask");
    assert!(output.contains("invalid_config"));
}

#[test]
fn registered_guard_distinguishes_load_parse_and_schema_errors_without_echoing_input() {
    let dir = TempDir::new("guard-config-errors");
    let cli = guards::GuardCli {
        config: dir.path().join("hooks-config.json"),
        module: guards::COMMANDS.into(),
    };
    for (body, reason) in [
        (None, "not found"),
        (Some("{private-value"), "JSON"),
        (Some(r#"{"enabled":"private-value"}"#), "schema"),
    ] {
        if let Some(body) = body {
            fs::write(&cli.config, body).unwrap();
        }
        let out = guards::run_with_reader(&cli, br#"{"toolCall":{}}"#.as_slice());
        let reply: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(reply["decision"], "ask");
        assert!(reply["reason"].as_str().unwrap().contains(reason));
        assert!(!out.contains("private-value"));
    }
}

#[test]
fn held_stdin_respects_event_and_scanner_policy() {
    use std::io::Write;
    use std::time::Instant;

    let dir = TempDir::new("held-policy");
    let mut children = Vec::new();
    for (index, (module, options, event, bloom, expected)) in [
        ("prompt_cache_guard", json!({"strict":true}), "UserPromptSubmit", false, 0),
        ("prompt_cache_guard", json!({"strict":false}), "PreToolUse", false, 0),
        ("prompt_cache_guard", json!({"strict":true}), "PreToolUse", false, 2),
        ("write_security_scan", json!({}), "PreToolUse", false, 0),
        ("write_security_scan", json!({"on_error":"ask"}), "PreToolUse", false, 2),
        ("write_security_scan", json!({"on_error":"allow"}), "PreToolUse", true, 2),
    ].into_iter().enumerate() {
        let path = dir.path().join(format!("guard-{index}.json"));
        let mut config = json!({"enabled":true,"modules":{(module):options}});
        config["modules"][module]["enabled"] = json!(true);
        fs::write(&path, config.to_string()).unwrap();
        let mut child = Command::new(shim_bin())
            .args(["--module", module, "--config"])
            .arg(path)
            .env("FW_PRIVACY_REQUIRE_BLOOM", if bloom { "1" } else { "0" })
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn().unwrap();
        let mut pipe = child.stdin.take().unwrap();
        let input = json!({"hook_event_name":event,"nested":{"hook_event_name":"PreToolUse"}});
        pipe.write_all(input.to_string().as_bytes()).unwrap();
        children.push((child, pipe, expected, config, event, bloom, Instant::now()));
    }
    for (mut child, pipe, expected, config, event, bloom, start) in children {
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(6) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("hung on {config}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(pipe);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(expected), "{config} {event} bloom={bloom}");
        assert!(output.stdout.is_empty());
        assert_eq!(String::from_utf8_lossy(&output.stderr).contains("deadline"), expected == 2);
    }
}

#[test]
fn stalled_shims_stop_without_waiting_for_stdin_eof() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let dir = TempDir::new("stalled-hooks");
    let config = dir.path().join("hooks-config.json");
    fs::write(&config, json!({"enabled":true,"modules":{
        "guard_commands":{"enabled":true}, "lesson_prompt_inject":{"enabled":true},
        "rag_inject":{"enabled":true}, "polymath_research":{"enabled":true}
    }}).to_string()).unwrap();
    let mut advisory_elapsed = Duration::ZERO;
    for (module, flag, path, expected) in [
        ("guard_commands", "--config", config.as_path(), 2),
        ("usage_hook", "--skill-dir", dir.path(), 0),
        ("lesson_prompt_inject", "--config", config.as_path(), 0),
        ("rag_inject", "--config", config.as_path(), 0),
        ("polymath_research", "--config", config.as_path(), 0),
    ] {
        let mut child = Command::new(shim_bin())
            .args(["--module", module, flag]).arg(path)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
            .spawn().unwrap();
        let held_open = child.stdin.take().unwrap();
        let start = Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed() > Duration::from_secs(6) {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("{module} hung on stdin");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(held_open);
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(expected), "{module}");
        assert!(output.stdout.is_empty());
        if expected == 2 {
            assert!(String::from_utf8_lossy(&output.stderr).contains("deadline"));
        } else {
            assert!(start.elapsed() >= Duration::from_millis(400), "{module} skipped stdin");
            advisory_elapsed += start.elapsed();
        }
    }
    // The 2.5 second budget plus process launch and scheduler tolerance.
    assert!(advisory_elapsed < Duration::from_millis(4_500), "{advisory_elapsed:?}");
}

fn make_row(
    provider: &str,
    window: &str,
    used: f64,
    gap: f64,
    fresh: bool,
    level: Option<&str>,
) -> ProjectedWindow {
    ProjectedWindow {
        provider: provider.to_owned(),
        window: window.to_owned(),
        freshness: if fresh { "fresh" } else { "stale" }.to_owned(),
        usage_percent: Some(used),
        observed_at: Some(NOW - 60.0),
        reset_at: Some(NOW + 86400.0),
        pacing: "normal".to_owned(),
        allowance_pct_per_hour: Some(1.0),
        pace: MeterPace {
            elapsed_pct: Some(used - gap),
            gap_pts: Some(gap),
            level: level
                .unwrap_or(if gap > 0.0 { "over" } else { "under" })
                .to_owned(),
        },
    }
}

fn all_rows(openai_gap: f64, anthropic_gap: f64, gemini_gap: f64) -> Vec<ProjectedWindow> {
    vec![
        make_row("anthropic", "weekly", 40.0, anthropic_gap, true, None),
        make_row("openai", "weekly", 40.0, openai_gap, true, None),
        make_row("gemini", "weekly", 40.0, gemini_gap, true, None),
        make_row("antigravity_claude", "weekly", 40.0, -2.0, true, None),
    ]
}

// =========================================================================
// 1. core_compat: JSON, rounding, Unicode case folding, pacing, timestamps
// =========================================================================

#[test]
fn strict_json_bom_duplicates_depth_nonfinite_and_int_digits() {
    let lim = JsonLimits::strict(1 << 20, 128);
    assert_eq!(
        parse_strict(b"\xef\xbb\xbf{\"ok\":true}", lim).unwrap()["ok"],
        true
    );
    assert_eq!(
        parse_strict(br#"{"a":1,"\u0061":2}"#, lim),
        Err(JsonError::DuplicateKey)
    );
    assert_eq!(parse_strict(b"{} {}", lim), Err(JsonError::Syntax));
    assert_eq!(parse_strict(b"\xff", lim), Err(JsonError::InvalidUtf8));
    assert_eq!(parse_strict(b"1e400", lim), Err(JsonError::NonFiniteNumber));
    assert_eq!(parse_strict(b"NaN", lim), Err(JsonError::NonFiniteNumber));
    assert_eq!(
        parse_strict(b"-Infinity", lim),
        Err(JsonError::NonFiniteNumber)
    );

    // Exact depth boundary: 128 nested arrays allowed, 129 rejected.
    let ok_128 = format!("{}0{}", "[".repeat(128), "]".repeat(128));
    assert!(parse_strict(ok_128.as_bytes(), lim).is_ok());
    let bad_129 = format!("{}0{}", "[".repeat(129), "]".repeat(129));
    assert_eq!(
        parse_strict(bad_129.as_bytes(), lim),
        Err(JsonError::DepthExceeded)
    );

    // 200,000-deep JSON fails cleanly without overflowing stack.
    let deep = format!("{}{}", "[".repeat(200_000), "]".repeat(200_000));
    assert_eq!(
        parse_strict(deep.as_bytes(), lim),
        Err(JsonError::DepthExceeded)
    );

    // 4301-digit integer rejected, 4300 allowed.
    let int_ok = "9".repeat(4300);
    assert!(parse_strict(int_ok.as_bytes(), lim).is_ok());
    let int_bad = "9".repeat(4301);
    assert_eq!(
        parse_strict(int_bad.as_bytes(), lim),
        Err(JsonError::IntegerTooLarge)
    );

    // strict_u64 rejects float syntax like 10.0 and booleans.
    let v = parse_strict(br#"{"i":10,"f":10.0,"b":true}"#, lim).unwrap();
    assert_eq!(strict_u64(&v["i"]), Some(10));
    assert_eq!(strict_u64(&v["f"]), None);
    assert_eq!(strict_u64(&v["b"]), None);

    // Preserve nonfinite policy keeps non-null number marker.
    let pres = JsonLimits {
        non_finite: NonFinitePolicy::Preserve,
        ..lim
    };
    let nv = parse_strict(br#"{"a":NaN,"b":Infinity,"c":1e400}"#, pres).unwrap();
    assert!(nv["a"].is_number() && !nv["a"].is_null());
    assert!(nv["b"].is_number() && !nv["b"].is_null());
    assert!(nv["c"].is_number() && !nv["c"].is_null());
}

#[test]
fn ties_to_even_and_python_formatting() {
    assert_eq!(format_round_ties_even_int(0.5), "0");
    assert_eq!(format_round_ties_even_int(1.5), "2");
    assert_eq!(format_round_ties_even_int(2.5), "2");
    assert_eq!(format_round_ties_even_int(3.5), "4");
    assert_eq!(format_round_ties_even_int(-0.5), "0");

    assert_eq!(round_ties_even(0.15, 1), 0.1);
    assert_eq!(round_ties_even(2.65, 1), 2.6);
    assert_eq!(round_ties_even(0.25, 1), 0.2);
    assert_eq!(round_ties_even(0.75, 1), 0.8);

    assert_eq!(format_py_g(40.0), "40");
    assert_eq!(format_py_g(46.5), "46.5");
    assert_eq!(format_py_g(99.25), "99.25");
    assert_eq!(format_py_g(0.0), "0");

    assert_eq!(casefold("Straße"), casefold("STRASSE"));
    assert_eq!(
        to_python_json(&json!({"msg": "é🎵"})),
        r#"{"msg": "\u00e9\ud83c\udfb5"}"#
    );
}

#[test]
fn pacing_and_meter_pace_edge_cases() {
    let r1 = MeterReading {
        provider: "openai".to_owned(),
        account: "local-scope".to_owned(),
        meter: "codex".to_owned(),
        window: "weekly".to_owned(),
        window_minutes: Some(10080.0),
        usage_percent: Some(50.0),
        usage_state: "known".to_owned(),
        freshness: "fresh".to_owned(),
        observed_at: Some(NOW - 30.0),
        reset_at: Some(NOW + 3600.0 * 10.0),
    };
    let req = vec![MeterIdentity {
        provider: "OPENAI".to_owned(),
        account: "LOCAL-SCOPE".to_owned(),
        meter: "CODEX".to_owned(),
        window: "WEEKLY".to_owned(),
    }];
    let res = pacing(std::slice::from_ref(&r1), NOW, 360.0, Some(&req));
    assert_eq!(res.level, "normal");
    assert!((res.meters[0].allowance_pct_per_hour.unwrap() - 4.9).abs() < 1e-9);

    // Duplicate case-folded identity -> unknown.
    let mut r2 = r1.clone();
    r2.provider = "OPENAI".to_owned();
    let dup = pacing(&[r1.clone(), r2], NOW, 360.0, None);
    assert_eq!(dup.level, "unknown");

    // 99% -> hold.
    let mut r_cap = r1.clone();
    r_cap.usage_percent = Some(99.0);
    assert_eq!(pacing(&[r_cap], NOW, 360.0, None).level, "hold");

    // meter_pace with 60s slack.
    let mp = meter_pace(
        Some(55.0),
        Some(NOW - 10.0),
        Some(NOW + 10080.0 * 60.0 + 40.0),
        Some(10080.0),
        NOW,
    );
    assert_eq!(mp.elapsed_pct, Some(0.0));
    assert_eq!(mp.gap_pts, Some(55.0));
    assert_eq!(mp.level, "over");

    // ISO local vs offset timestamps.
    let (ts_utc, hhmm_utc) = parse_iso_timestamp("2026-11-13T20:05:00Z", true, false).unwrap();
    assert_eq!(hhmm_utc, "20:05");
    let (ts_off, hhmm_off) = parse_iso_timestamp("2026-11-13T12:05:00-08:00", true, false).unwrap();
    assert_eq!(hhmm_off, "12:05");
    assert!((ts_utc - ts_off).abs() < 1e-6);
    assert!(parse_iso_timestamp("2026-11-13T12:05:00", false, false).is_none());
    assert!(parse_iso_timestamp("2026-11-13T12:05:00", true, false).is_some());
}

// =========================================================================
// 2. Step 2 Guard modes parity
// =========================================================================

#[test]
fn guards_paths_branches_and_validation_preserved() {
    assert_eq!(
        guards::candidate(r"\work\A. ", Some("D:/base"), true)
            .unwrap()
            .as_deref(),
        Some("d:/work/a")
    );
    assert_eq!(
        guards::candidate("/c/Work", None, true).unwrap().as_deref(),
        Some("c:/work")
    );
    assert_eq!(
        guards::candidate("../secret", Some("/work"), false),
        Ok(Some("/secret".into()))
    );
    assert_eq!(guards::candidate(r"\archive", Some("//server/share/docs"), true), Ok(Some("//server/share/archive".into())));

    let cfg = guards::config(
        &json!({"enabled":true,"modules":{BRANCHES:{"enabled":true,"branches":["main"]}}}),
        BRANCHES,
    )
    .unwrap();
    assert_eq!(
        guards::evaluate(
            BRANCHES,
            &cfg,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Monitor","tool_input":{"command":"GIT status"}})
        ),
        Ok(ALLOW.to_owned())
    );
    assert_eq!(
        guards::evaluate(
            BRANCHES,
            &cfg,
            &json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"echo ok"}})
        ),
        Ok(ALLOW.to_owned())
    );

    let answer = guards::envelope(PATHS, "ask", "r", "é🎵\"");
    assert!(answer.contains(r#"\u00e9\ud83c\udfb5\" [hooks-pack guard_paths:r]"#));
    assert!(answer.ends_with("}}\n"));

    // Invalid config validation before disabling.
    assert_eq!(
        guards::config(&json!({"limits":{"input_bytes":false}}), PATHS).err(),
        Some(guards::Failure::Invalid)
    );
}

// =========================================================================
// 3. usage_hook parity + Trap 5 lock skip
// =========================================================================

fn single_cursor(daemon: &std::path::Path) -> String {
    let doc: Value =
        serde_json::from_slice(&fs::read(daemon.join("hook_seen.json")).unwrap()).unwrap();
    let sessions = doc["sessions"].as_object().unwrap();
    assert_eq!(sessions.len(), 1);
    sessions.keys().next().unwrap().to_owned()
}

fn delivered_usage(skill: &std::path::Path, sid: &str, now: f64, wait: Duration) -> String {
    let mut out = Vec::new();
    uh::run_io_with_clock(
        skill,
        json!({"session_id":sid}).to_string().as_bytes(),
        &mut out,
        &fw_hooks::inject::InjectConfig::default(),
        || now,
        wait,
    );
    if out.is_empty() {
        return String::new();
    }
    serde_json::from_slice::<Value>(&out).unwrap()["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .into()
}

#[test]
fn usage_hook_first_look_events_crlf_rotation_cap_tail_prune_and_framing() {
    let dir = TempDir::new("uh");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // Fresh status with pace_line, update notice, and custom install.json.
    fs::write(
        daemon.join("install.json"),
        r#"{"update":"custom-update","start":"custom-start","check":"custom-check"}"#,
    )
    .unwrap();
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({
            "updated_at": "2027-01-15T08:00:00Z",
            "pace_line": "USAGE PACE | 5h 12% | wk 30%",
            "update": {"available": true, "message": "v2.0 ready"}
        }))
        .unwrap(),
    )
    .unwrap();

    // Existing historical event before first look (should be skipped).
    let ev_path = daemon.join("events.jsonl");
    fs::write(
        &ev_path,
        b"{\"kind\":\"callout\",\"line\":\"old alert\"}\r\n",
    )
    .unwrap();

    let now = parse_iso_timestamp("2027-01-15T08:01:00Z", false, true)
        .unwrap()
        .0;
    let first = delivered_usage(skill, "sess-1", now, Duration::from_secs(1));
    assert!(first.contains("USAGE PACE | 5h 12% | wk 30%"), "{first}");
    assert!(
        first.contains("USAGE UPDATE | v2.0 ready (tell the user; apply only after they say yes, with: custom-update)"),
        "{first}"
    );
    assert!(!first.contains("old alert"));

    // Append corrupt UTF-8, 20k-deep JSON, pace heartbeat, meter refresh, and 7 valid callouts using CRLF.
    let mut appended = Vec::new();
    appended.extend_from_slice(b"{\"kind\":\"callout\",\"line\":\"bad \xff\"}\r\n");
    appended.extend_from_slice(b"{\"line\":");
    appended.extend(std::iter::repeat_n(b'[', 20_000));
    appended.extend(std::iter::repeat_n(b']', 20_000));
    appended.extend_from_slice(b"}\r\n");
    appended.extend_from_slice(b"{\"kind\":\"pace\",\"line\":\"USAGE PACE heartbeat\"}\r\n");
    appended.extend_from_slice(b"{\"kind\":\"meter\",\"line\":\"meter refresh\"}\r\n");
    appended.extend_from_slice(b"{\"line\":\"USAGE PACE legacy\"}\r\n");
    for i in 1..=7 {
        appended.extend_from_slice(
            format!("{{\"kind\":\"callout\",\"line\":\"alert-{i}\"}}\r\n").as_bytes(),
        );
    }
    let mut existing = fs::read(&ev_path).unwrap();
    existing.extend_from_slice(&appended);
    fs::write(&ev_path, &existing).unwrap();

    let second = delivered_usage(skill, "sess-1", now + 10.0, Duration::from_secs(1));
    let lines: Vec<&str> = second.lines().collect();
    assert_eq!(lines.len(), 6, "{second}");
    assert!(lines[0].starts_with("(2 more usage events not shown; see "));
    assert_eq!(
        &lines[1..],
        ["alert-3", "alert-4", "alert-5", "alert-6", "alert-7"]
    );

    // Subsequent call with no new events emits empty string.
    assert_eq!(
        delivered_usage(skill, "sess-1", now + 20.0, Duration::from_secs(1)),
        ""
    );

    // Rotation: move events.jsonl -> events.1.jsonl, append 1 tail line to old file, write new events.jsonl.
    let ev1_path = daemon.join("events.1.jsonl");
    let mut old_bytes = fs::read(&ev_path).unwrap();
    old_bytes.extend_from_slice(b"{\"kind\":\"callout\",\"line\":\"from-rotated-old\"}\n");
    fs::write(&ev1_path, &old_bytes).unwrap();
    fs::write(
        &ev_path,
        b"{\"kind\":\"callout\",\"line\":\"from-new-file\"}\n",
    )
    .unwrap();

    let rotated = delivered_usage(skill, "sess-1", now + 30.0, Duration::from_secs(1));
    assert_eq!(rotated, "from-rotated-old\nfrom-new-file");

    // 7-day pruning removes stale session while keeping active one.
    let active = single_cursor(&daemon);
    delivered_usage(skill, "sess-stale", now + 30.0, Duration::from_secs(1));
    delivered_usage(
        skill,
        "sess-1",
        now + 30.0 + uh::KEEP_S + 10.0,
        Duration::from_secs(1),
    );
    let seen_doc: Value =
        serde_json::from_str(&fs::read_to_string(daemon.join("hook_seen.json")).unwrap()).unwrap();
    assert_eq!(seen_doc["sessions"].as_object().unwrap().len(), 1);
    assert!(seen_doc["sessions"].get(active).is_some());
}

#[test]
fn usage_hook_256k_tail_truncation_and_error_and_stale_rate_limit() {
    let dir = TempDir::new("uh-tail");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    let now = parse_iso_timestamp("2027-01-15T08:01:00Z", false, true)
        .unwrap()
        .0;
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({
            "updated_at": "2027-01-15T08:00:00Z",
            "error": "no reading since the reset"
        }))
        .unwrap(),
    )
    .unwrap();
    let ev_path = daemon.join("events.jsonl");
    fs::write(&ev_path, b"{\"kind\":\"pace\",\"line\":\"seed\"}\n").unwrap();

    let first = delivered_usage(skill, "s-tail", now, Duration::from_secs(1));
    assert_eq!(first, "usage daemon error: no reading since the reset");
    // Same error not repeated.
    assert_eq!(
        delivered_usage(skill, "s-tail", now + 5.0, Duration::from_secs(1)),
        ""
    );

    // Write > 256 KiB of pace lines followed by 1 callout at the tail.
    let mut big = fs::read(&ev_path).unwrap();
    let pad_line = format!("{{\"kind\":\"pace\",\"line\":\"{}\"}}\n", "x".repeat(200));
    while big.len() < uh::MAX_READ + 8192 {
        big.extend_from_slice(pad_line.as_bytes());
    }
    big.extend_from_slice(b"{\"kind\":\"callout\",\"line\":\"tail-event\"}\n");
    fs::write(&ev_path, &big).unwrap();

    let tail_out = delivered_usage(skill, "s-tail", now + 10.0, Duration::from_secs(1));
    let lines: Vec<&str> = tail_out.lines().collect();
    assert_eq!(lines.len(), 2, "{tail_out}");
    assert!(lines[0].starts_with("(older usage events not shown; see "));
    assert_eq!(lines[1], "tail-event");

    // Stale warning fires once, suppressed within WARN_EVERY_S, fires again after WARN_EVERY_S.
    let stale_now = now + 700.0;
    let warn1 = delivered_usage(skill, "s-tail", stale_now, Duration::from_secs(1));
    assert!(warn1.contains("usage daemon is not running (last update 08:00)"));
    assert_eq!(
        delivered_usage(skill, "s-tail", stale_now + 100.0, Duration::from_secs(1)),
        ""
    );
    let warn2 = delivered_usage(
        skill,
        "s-tail",
        stale_now + uh::WARN_EVERY_S,
        Duration::from_secs(1),
    );
    assert!(warn2.contains("usage daemon is not running"));
}

#[test]
fn usage_hook_skips_state_write_when_lock_held_past_deadline() {
    let dir = TempDir::new("uh-lock");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    let now = parse_iso_timestamp("2027-01-15T08:01:00Z", false, true)
        .unwrap()
        .0;
    fs::write(
        daemon.join("status.json"),
        r#"{"updated_at":"2027-01-15T08:00:00Z","pace_line":"USAGE PACE ok"}"#,
    )
    .unwrap();
    fs::write(
        daemon.join("events.jsonl"),
        b"{\"kind\":\"callout\",\"line\":\"initial\"}\n",
    )
    .unwrap();

    // Seed cursor cleanly.
    let _ = delivered_usage(skill, "s-lock", now, Duration::from_millis(200));
    let seen_path = daemon.join("hook_seen.json");
    let before_bytes = fs::read(&seen_path).unwrap();

    // Append new event and hold the OS sidecar lock.
    let mut ev_bytes = fs::read(daemon.join("events.jsonl")).unwrap();
    ev_bytes.extend_from_slice(b"{\"kind\":\"callout\",\"line\":\"while-locked\"}\n");
    fs::write(daemon.join("events.jsonl"), &ev_bytes).unwrap();

    let held = lock_sidecar(
        &daemon.join("hook_seen.lock"),
        Duration::from_millis(500),
        Duration::from_millis(10),
    )
    .expect("acquire test lock");

    let out = delivered_usage(skill, "s-lock", now + 5.0, Duration::from_millis(80));
    assert_eq!(out, "while-locked");
    // The shim must emit the read-only result before its one-second watchdog.
    let mut child = Command::new(shim_bin())
        .args(["--module", "usage_hook", "--skill-dir"])
        .arg(skill)
        .env("FLEET_WATCH_TEST_NOW", "2027-01-15T08:01:05Z")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn().unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        br#"{"session_id":"s-lock","hook_event_name":"UserPromptSubmit"}"#,
    ).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let reply: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reply["hookSpecificOutput"]["additionalContext"], "while-locked");
    // Cursor on disk MUST remain completely intact!
    assert_eq!(fs::read(&seen_path).unwrap(), before_bytes);

    drop(held);
    // Once unlocked, cursor advances cleanly.
    let out2 = delivered_usage(skill, "s-lock", now + 10.0, Duration::from_millis(200));
    assert_eq!(out2, "while-locked");
    assert_ne!(fs::read(&seen_path).unwrap(), before_bytes);
}

#[test]
fn usage_hook_event_framing_with_trailing_newline() {
    let dir = TempDir::new("uh-frame");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    for event in ["UserPromptSubmit", "PostToolUse", "SessionStart"] {
        let mut out = Vec::new();
        let input = format!(r#"{{"session_id":"f-{event}","hook_event_name":"{event}"}}"#);
        uh::run_io(skill, Cursor::new(input.as_bytes()), &mut out);
        let text = String::from_utf8(out).unwrap();
        assert!(
            text.ends_with('\n'),
            "expected trailing newline for {event}"
        );
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["hookEventName"], event);
    }

    let mut agy = Vec::new();
    let first = br#"{"sessionId":"agy","hookEventName":"PreInvocation"}"#;
    uh::run_io(skill, &first[..], &mut agy);
    let doc: Value = serde_json::from_slice(&agy).unwrap();
    assert_eq!(doc["hookSpecificOutput"]["hookEventName"], "UserPromptSubmit");
    for input in [
        r#"{"sessionId":"agy","hookEventName":"Stop"}"#,
        r#"{"sessionId":"agy","session_id":"other","hookEventName":"PreInvocation"}"#,
    ] {
        let mut out = Vec::new();
        uh::run_io(skill, input.as_bytes(), &mut out);
        assert!(out.is_empty());
    }

    // Non-context event emits nothing.
    let mut out = Vec::new();
    uh::run_io(
        skill,
        Cursor::new(br#"{"session_id":"f-stop","hook_event_name":"Stop"}"#),
        &mut out,
    );
    assert!(out.is_empty());
}

// =========================================================================
// 4. usage_statusline parity + lock + 300s future skew + concurrent --wrap
// =========================================================================

#[test]
fn statusline_formatting_ties_to_even_and_context_fallback() {
    let data = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "model": {"display_name": "", "id": "claude-opus"},
        "context_window": {"used_percentage": 2.5},
        "rate_limits": {
            "five_hour": {"used_percentage": 3.5},
            "seven_day": {"used_percentage": 12.5},
            "spend_limit": {"used_percentage": 0.5}
        }
    }))
    .unwrap();
    assert_eq!(
        sl::status_line(&data),
        "[claude-opus] ctx 2% | 5h 4% | 7d 12% | spend 0%"
    );

    // Fallback context calculation: real 0% displayed; invalid/null/overflow omitted.
    let zero_ctx = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "context_window": {
            "context_window_size": 100,
            "current_usage": {"input_tokens": 0}
        }
    }))
    .unwrap();
    assert_eq!(sl::status_line(&zero_ctx), "ctx 0%");

    let null_cache = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "context_window": {
            "context_window_size": 100,
            "current_usage": {"input_tokens": 0, "cache_read_input_tokens": null}
        }
    }))
    .unwrap();
    assert_eq!(sl::status_line(&null_cache), "");
}

#[test]
fn statusline_save_future_skew_clock_recheck_lock_and_cleanup() {
    let dir = TempDir::new("sl-save");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let meter_path = daemon.join(sl::METER_FILE);

    let limits = json!({
        "five_hour": {"used_percentage": 12, "resets_at": NOW + 3600.0},
        "seven_day": {"used_percentage": 40, "resets_at": NOW + 86400.0}
    });

    // Future skew boundary: 300s ahead kept, 301s ahead overwritten.
    for (ahead, expect_write) in [(300.0, false), (301.0, true)] {
        fs::write(
            &meter_path,
            serde_json::to_string(&json!({
                "observed_at": NOW + ahead,
                "source": "get_usage",
                "session_id": "other",
                "rate_limits": limits
            }))
            .unwrap(),
        )
        .unwrap();
        let data = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
            "rate_limits": limits,
            "session_id": "new",
            "version": "1.2.3"
        }))
        .unwrap();
        let wrote = sl::save_with_clock(&data, skill, || NOW, Duration::from_millis(200)).unwrap();
        assert_eq!(wrote, expect_write, "ahead={ahead}");
        let saved: Value = serde_json::from_str(&fs::read_to_string(&meter_path).unwrap()).unwrap();
        assert_eq!(
            saved["observed_at"].as_f64().unwrap(),
            if expect_write { NOW } else { NOW + ahead }
        );
        if expect_write {
            assert_eq!(saved["v"], 1);
            assert_eq!(saved["source"], "statusline");
            assert_eq!(saved["cc_version"], "1.2.3");
        }
    }

    // Suspend/resume case: clock advances by 400s between initial read and inside-lock compare.
    let polled = json!({"five_hour": {"used_percentage": 55, "resets_at": NOW + 3600.0}});
    fs::write(
        &meter_path,
        serde_json::to_string(&json!({
            "observed_at": NOW + 395.0,
            "source": "get_usage",
            "session_id": null,
            "rate_limits": polled
        }))
        .unwrap(),
    )
    .unwrap();
    let mut ticks = [NOW, NOW + 400.0].into_iter();
    let data = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "rate_limits": limits,
        "session_id": "new"
    }))
    .unwrap();
    let wrote = sl::save_with_clock(
        &data,
        skill,
        || ticks.next().unwrap_or(NOW + 400.0),
        Duration::from_millis(200),
    )
    .unwrap();
    assert!(!wrote);

    // Same-session dedup when rate_limits match numerically (12 == 12.0) within METER_REFRESH_S (30s).
    let _ = fs::remove_file(&meter_path);
    let data_int = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "rate_limits": {"five_hour": {"used_percentage": 12}},
        "session_id": "same-sid"
    }))
    .unwrap();
    assert!(sl::save_with_clock(&data_int, skill, || NOW, Duration::from_millis(200)).unwrap());
    let data_float = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "rate_limits": {"five_hour": {"used_percentage": 12.0}},
        "session_id": "same-sid"
    }))
    .unwrap();
    assert!(!sl::save_with_clock(
        &data_float,
        skill,
        || NOW + 29.0,
        Duration::from_millis(200)
    )
    .unwrap());
    assert!(sl::save_with_clock(
        &data_float,
        skill,
        || NOW + 30.0,
        Duration::from_millis(200)
    )
    .unwrap());

    // Lock busy skips write cleanly.
    let lock_path = daemon.join("claude_meter.json.lock");
    let held = lock_sidecar(
        &lock_path,
        Duration::from_millis(200),
        Duration::from_millis(10),
    )
    .expect("hold meter lock");
    let data_new = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "rate_limits": {"five_hour": {"used_percentage": 99}},
        "session_id": "other-sid"
    }))
    .unwrap();
    assert!(
        !sl::save_with_clock(&data_new, skill, || NOW + 10.0, Duration::from_millis(60)).unwrap()
    );
    drop(held);

    // Non-regular meter target (directory) is refused before replace.
    let dir2 = TempDir::new("sl-dir-target");
    fs::create_dir_all(dir2.path().join("daemon").join(sl::METER_FILE)).unwrap();
    assert!(
        sl::save_with_clock(&data_new, dir2.path(), || NOW, Duration::from_millis(100)).is_err()
    );

    // Non-finite metadata dropped without poisoning valid rate_limits.
    let dir3 = TempDir::new("sl-nonfinite");
    let raw_nonfinite =
        br#"{"rate_limits":{"five_hour":{"used_percentage":0,"resets_at":Infinity,"huge":1e400}}}"#;
    let mut out = Vec::new();
    sl::run_io(
        dir3.path(),
        true,
        false,
        Cursor::new(raw_nonfinite),
        &mut out,
    );
    assert!(out.is_empty());
    let saved: Value = serde_json::from_str(
        &fs::read_to_string(dir3.path().join("daemon").join(sl::METER_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["rate_limits"],
        json!({"five_hour": {"used_percentage": 0}})
    );
}

#[test]
fn statusline_wrap_concurrent_large_pipe_and_malformed_passthrough() {
    let dir = TempDir::new("sl-wrap");
    let skill = dir.path();

    // Wrap command that echoes stdin verbatim (tests >128 KiB concurrent stdin/stdout pump without deadlock!).
    let cmd = if cfg!(windows) {
        let (prog, _) = sl::shell_for_wrap("cat");
        if prog.to_string_lossy().to_ascii_lowercase().contains("bash") {
            "cat"
        } else {
            "[Console]::In.ReadToEnd() | Write-Host -NoNewline"
        }
    } else {
        "cat"
    };
    fs::write(
        skill.join(sl::WRAP_FILE),
        serde_json::to_string(&json!({"statusLine": {"command": cmd}})).unwrap(),
    )
    .unwrap();

    // >128 KiB payload exceeding Windows/POSIX OS pipe buffers (typically 4 KiB - 64 KiB).
    let filler = "a".repeat(160 * 1024);
    let large_json =
        format!(r#"{{"rate_limits":{{"five_hour":{{"used_percentage":42}}}},"pad":"{filler}"}}"#);
    let mut out = Vec::new();
    sl::run_io(
        skill,
        false,
        true,
        Cursor::new(large_json.as_bytes()),
        &mut out,
    );
    assert_eq!(out, large_json.as_bytes());
    // Meter was also saved before running wrapper.
    let saved: Value = serde_json::from_str(
        &fs::read_to_string(skill.join("daemon").join(sl::METER_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(saved["rate_limits"]["five_hour"]["used_percentage"], 42);

    // Malformed UTF-8 still reaches wrapper without saving meter.
    let dir_bad = TempDir::new("sl-wrap-bad");
    fs::write(
        dir_bad.path().join(sl::WRAP_FILE),
        serde_json::to_string(&json!({"statusLine": {"command": "echo wrapped-ok"}})).unwrap(),
    )
    .unwrap();
    let mut bad_out = Vec::new();
    sl::run_io(
        dir_bad.path(),
        false,
        true,
        Cursor::new(b"{\"rate_limits\":{\"five_hour\":{\"used_percentage\":20}},\"bad\":\"\xff\"}"),
        &mut bad_out,
    );
    assert!(
        String::from_utf8_lossy(&bad_out).trim() == "wrapped-ok",
        "got: {:?}",
        String::from_utf8_lossy(&bad_out)
    );
    assert!(!dir_bad.path().join("daemon").join(sl::METER_FILE).exists());

    // Self-recursive command is rejected so wrapper falls back to native line.
    fs::write(
        dir_bad.path().join(sl::WRAP_FILE),
        r#"{"statusLine":{"command":"fw-hook-shim --module usage_statusline --skill-dir /x"}}"#,
    )
    .unwrap();
    assert!(sl::wrapped_command(dir_bad.path()).is_none());
}

// =========================================================================
// 5. saved_view + team_gate + dispatch_gate_hook parity
// =========================================================================

#[test]
fn saved_view_projection_and_hysteresis_end_to_end() {
    let claude = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "source": "statusline",
        "observed_at": NOW - 50.0,
        "written_at": NOW - 40.0,
        "rate_limits": {
            "five_hour": {"used_percentage": 80, "resets_at": NOW + 3600.0},
            "seven_day": {"used_percentage": 90, "resets_at": NOW + 43200.0}
        }
    }))
    .unwrap();
    let status = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "updated_at": NOW - 20.0,
        "interval_s": 120,
        "meters": {
            "claude": {"ok": true, "stale": false, "as_of": NOW - 50.0, "checked_at": NOW - 40.0},
            "codex": {
                "ok": true, "stale": false, "as_of": NOW - 50.0, "checked_at": NOW - 40.0,
                "primary": {"pct": 80, "window_min": 300, "resets_at_epoch": NOW + 3600.0},
                "secondary": {"pct": 98, "window_min": 10080, "resets_at_epoch": NOW + 43200.0}
            }
        }
    }))
    .unwrap();

    let windows = saved_view::project_saved_windows(Some(&claude), Some(&status), NOW);
    assert_eq!(windows.len(), 8); // anthropic, openai, plus backfilled gemini & antigravity_claude
    let openai_wk = windows
        .iter()
        .find(|w| w.provider == "openai" && w.window == "weekly")
        .unwrap();
    assert_eq!(openai_wk.freshness, "fresh");
    assert_eq!(openai_wk.usage_percent, Some(98.0));
    assert_eq!(openai_wk.pace.level, "over");

    // 1e308 interval_s fails closed (all rows unknown).
    let mut bad_status = status.clone();
    bad_status.insert("interval_s".to_owned(), json!(1e308));
    let bad_win = saved_view::project_saved_windows(Some(&claude), Some(&bad_status), NOW);
    assert!(bad_win.iter().all(|w| w.freshness == "unknown"));
}

#[test]
fn team_gate_pre_reset_burn_requires_a_valid_poll_and_no_future_failed_check() {
    let cfg = json!({"dispatch_gate": {"pools": {"workers": {
        "agents": ["Worker"], "dispatchers": ["Coordinator"], "meters": ["openai/weekly"]
    }}}});
    let (mut settings, _) = tg::settings(cfg.as_object().unwrap());
    let (pools, errors) = tg::load_pools(cfg.as_object().unwrap());
    assert!(errors.is_empty());
    settings.provider_pacing = json!({"codex": {"pre_reset_burn_window_mins": 30}});
    let mut status = json!({
        "updated_at": NOW - 20.0, "interval_s": 120,
        "meters": {"codex": {
            "ok": true, "stale": false, "as_of": NOW - 50.0, "checked_at": NOW - 40.0,
            "primary": {"pct": 15, "window_min": 300, "resets_at_epoch": NOW + 900.0},
            "secondary": {"pct": 80, "window_min": 10080, "resets_at_epoch": NOW + 4.0 * 86400.0}
        }}
    });
    let check = |status: &Value, burn: bool| {
        let rows = saved_view::project_saved_windows(None, status.as_object(), NOW);
        let gate = tg::decide(&rows, &pools, &settings, NOW, None, &[]);
        assert_eq!(gate.meters["openai/weekly"].burn_mode, burn);
        assert_eq!(gate.pools["workers"].state, if burn { tg::OPEN } else { tg::HOLD });
    };
    check(&status, true);
    status["error"] = json!(fw_core::pacing::NO_CLAUDE_USAGE);
    check(&status, true);
    status["error"] = json!("poll failed");
    check(&status, false);
    status["error"] = Value::Null;
    status["meters"]["codex"]["last_error"] = json!({"error": "timeout", "checked_at": NOW + 1.0});
    check(&status, false);
    status["meters"]["codex"]["last_error"]["checked_at"] = json!(NOW - 25.0);
    check(&status, true);
}

#[test]
fn team_gate_explicit_pools_hysteresis_and_deferred_latches() {
    // Commercial neutrality: empty config has zero built-in pools.
    let (empty_pools, errs) = tg::load_pools(&serde_json::Map::new());
    assert!(empty_pools.is_empty());
    assert!(errs.is_empty());

    let cfg = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "dispatch_gate": {
            "pools": {
                "worker-pool": {
                    "agents": ["Worker A", "Worker B"],
                    "dispatchers": ["Coordinator"],
                    "meters": ["openai/weekly"]
                },
                "local-pool": {
                    "agents": ["Local Model"],
                    "dispatchers": ["Coordinator"],
                    "meters": []
                }
            }
        }
    }))
    .unwrap();
    let (s, serr) = tg::settings(&cfg);
    let (pools, perr) = tg::load_pools(&cfg);
    assert!(serr.is_empty() && perr.is_empty());

    // Over pace -> hold & latched.
    let held = tg::decide(&all_rows(3.4, -2.0, -2.0), &pools, &s, NOW, None, &[]);
    assert_eq!(held.meters["openai/weekly"].reset_at, Some(NOW + 86400.0));
    assert_eq!(held.pools["worker-pool"].state, tg::HOLD);
    assert_eq!(held.pools["worker-pool"].reason, "over_pace");
    assert!(held.pools["worker-pool"].latched);
    assert_eq!(held.pools["local-pool"].state, tg::OPEN);
    assert_eq!(held.pools["local-pool"].reason, "no_meter");
    assert_eq!(
        tg::line("worker-pool", &held.pools["worker-pool"]),
        "worker-pool: HOLD over_pace openai/weekly +3.4 pts (40% used) [STEP_DOWN: openai]; dispatched by Coordinator"
    );

    // Serialize prior doc for hysteresis checks.
    let prior_json = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "schema": tg::SCHEMA,
        "updated_at": NOW,
        "pools": {
            "worker-pool": {
                "state": "hold",
                "reason": "over_pace",
                "latched": true,
                "since": NOW
            }
        }
    }))
    .unwrap();

    // Slightly under pace (-0.25 > -0.5 margin) stays held as reopen_wait.
    let wait = tg::decide(
        &all_rows(-0.25, -2.0, -2.0),
        &pools,
        &s,
        NOW + 60.0,
        Some(&prior_json),
        &[],
    );
    assert_eq!(wait.pools["worker-pool"].state, tg::HOLD);
    assert_eq!(wait.pools["worker-pool"].reason, "reopen_wait");
    assert_eq!(wait.pools["worker-pool"].since, NOW);

    // At -margin (-0.5) -> reopens cleanly!
    let open = tg::decide(
        &all_rows(-0.5, -2.0, -2.0),
        &pools,
        &s,
        NOW + 120.0,
        Some(&prior_json),
        &[],
    );
    assert_eq!(open.pools["worker-pool"].state, tg::OPEN);
    assert!(!open.pools["worker-pool"].latched);

    // Unreadable config outage preserves custom pool latch in deferred_latches!
    let outage = tg::decide(
        &[],
        &std::collections::BTreeMap::new(),
        &s,
        NOW + 60.0,
        Some(&prior_json),
        &[format!("{}:malformed", tg::UNREADABLE)],
    );
    assert!(outage
        .deferred_latches
        .as_ref()
        .is_some_and(|d| d.contains_key("worker-pool")));
}

#[test]
fn dispatch_gate_hook_deny_framing_matching_limits_and_log_safety() {
    let dir = TempDir::new("dgh");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({
            "dispatch_gate": {
                "hook_log_max_bytes": 1024,
                "hook": {
                    "threads": {"thr-1": "worker-pool", "thr-missing": "retired"},
                    "targets": {"gpt-x": "worker-pool"}
                },
                "pools": {
                    "worker-pool": {
                        "agents": ["Worker A"],
                        "dispatchers": ["Coordinator"],
                        "meters": ["openai/weekly"]
                    },
                    "unicode-salvage": {
                        "agents": ["Straße"],
                        "dispatchers": [],
                        "meters": ["openai/weekly"]
                    },
                    "alpha": {
                        "agents": ["Shared"],
                        "dispatchers": [],
                        "meters": ["openai/weekly"]
                    },
                    "beta": {
                        "agents": ["shared"],
                        "dispatchers": [],
                        "meters": ["gemini/weekly"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let over_openai = all_rows(3.4, -2.0, -2.0);
    let all_ok = all_rows(-2.0, -2.0, -2.0);

    // Deny delegate_task matching title, salvaged Unicode casefold ("STRASSE: run"), and multi-pool shared label.
    for title in ["Worker A: build", "STRASSE: run", "SHARED: task"] {
        let ev = json!({
            "hook_event_name": "PreToolUse",
            "tool_name": "mcp__t3-code__delegate_task",
            "tool_input": {"title": title}
        });
        let ans = dgh::decide(&ev, skill, Some(NOW), Some(&over_openai)).expect("expected deny");
        assert_eq!(ans["hookSpecificOutput"]["permissionDecision"], "deny");
    }
    // Unicode-salvage holds as config_invalid even when all meters are open.
    let uni_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {"title": "STRASSE: check"}
    });
    let uni_ans =
        dgh::decide(&uni_ev, skill, Some(NOW), Some(&all_ok)).expect("invalid pool holds");
    assert!(uni_ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("config_invalid"));

    // Dispatcher label is never matched as a target.
    let disp_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {"title": "Coordinator: review"}
    });
    assert!(dgh::decide(&disp_ev, skill, Some(NOW), Some(&over_openai)).is_none());

    // Thread, target, and shell script matching.
    let thr_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__t3_thread_send",
        "tool_input": {"threadId": "thr-1"}
    });
    assert!(dgh::decide(&thr_ev, skill, Some(NOW), Some(&over_openai)).is_some());
    assert!(dgh::decide(&thr_ev, skill, Some(NOW), Some(&all_ok)).is_none());

    let missing_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__t3_thread_send",
        "tool_input": {"threadId": "thr-missing"}
    });
    let miss_ans = dgh::decide(&missing_ev, skill, Some(NOW), Some(&all_ok)).unwrap();
    assert!(miss_ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("mapped pool 'retired' is missing"));

    let shell_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "powershell -File C:/x/codex_send.ps1 -ExpectTitle \"Worker A (refill)\""}
    });
    assert!(dgh::decide(&shell_ev, skill, Some(NOW), Some(&over_openai)).is_some());

    // Unrelated shell command allowed.
    let git_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_input": {"command": "git status"}
    });
    assert!(dgh::decide(&git_ev, skill, Some(NOW), Some(&over_openai)).is_none());

    // Input boundary tests: exact byte limit + trailing whitespace, oversized, depth 200k, malformed at exact limit.
    let ev_bytes = serde_json::to_vec(&thr_ev).unwrap();
    let mut padded = ev_bytes.clone();
    padded.extend_from_slice(b"                ");
    let mut cur = Cursor::new(padded);
    let exact = dgh::event_decision_with_limit(
        &mut cur,
        skill,
        ev_bytes.len(),
        Some(NOW),
        Some(&over_openai),
    );
    assert!(exact.is_some());
    assert_eq!(cur.position() as usize, ev_bytes.len());

    // Oversized denied.
    let over_ans = dgh::event_decision_with_limit(
        Cursor::new(&ev_bytes),
        skill,
        ev_bytes.len() - 5,
        Some(NOW),
        Some(&all_ok),
    )
    .expect("oversized should deny");
    assert!(over_ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("exceeding"));

    // Malformed at exact limit (EOF) allowed.
    let bad_exact = b"{\"tool_input\":";
    assert!(dgh::event_decision_with_limit(
        Cursor::new(bad_exact),
        skill,
        bad_exact.len(),
        Some(NOW),
        Some(&over_openai),
    )
    .is_none());

    // 200,000-deep JSON denied cleanly without stack overflow.
    let deep_payload = format!(
        r#"{{"tool_name":"mcp__t3-code__delegate_task","tool_input":{{"title":"Worker A","x":{}{}}}}}"#,
        "[".repeat(200_000),
        "]".repeat(200_000)
    );
    let deep_ans = dgh::event_decision_with_limit(
        Cursor::new(deep_payload.as_bytes()),
        skill,
        dgh::STDIN_MAX,
        Some(NOW),
        Some(&all_ok),
    )
    .expect("over-nested should deny");
    assert!(deep_ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("nested too deeply"));

    // Duplicate key denied as invalid JSON input.
    let dup_ans = dgh::event_decision_with_limit(
        Cursor::new(br#"{"a":1,"a":2}"#),
        skill,
        dgh::STDIN_MAX,
        Some(NOW),
        Some(&all_ok),
    )
    .expect("duplicate key should deny");
    assert!(dup_ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("ambiguous JSON"));

    // Log rotation past hook_log_max_bytes (1024).
    let log_path = daemon.join(dgh::LOG);
    fs::write(&log_path, "x".repeat(1200)).unwrap();
    let (settings, _) = tg::settings(&serde_json::Map::new());
    let mut small_s = settings;
    small_s.hook_log_max_bytes = 1024;
    dgh::log(skill, &small_s, "rotated-line");
    assert!(daemon.join(dgh::LOG_KEEP).is_file());
    let fresh_log = fs::read_to_string(&log_path).unwrap();
    assert!(fresh_log.contains("rotated-line"));
    assert!(fresh_log.len() < 1024);

    // Hardlink refusal on BOTH log and log.1!
    let outside = TempDir::new("dgh-outside");
    let ext_file = outside.path().join("external.log");
    fs::write(&ext_file, b"other installation").unwrap();
    let _ = fs::remove_file(&log_path);
    let _ = fs::remove_file(daemon.join(dgh::LOG_KEEP));
    fs::hard_link(&ext_file, &log_path).unwrap();
    dgh::log(skill, &small_s, "must-not-write");
    assert_eq!(fs::read(&ext_file).unwrap(), b"other installation");

    fs::remove_file(&log_path).unwrap();
    fs::hard_link(&ext_file, daemon.join(dgh::LOG_KEEP)).unwrap();
    fs::write(&log_path, "x".repeat(1200)).unwrap();
    dgh::log(skill, &small_s, "must-not-rotate-over-hardlink");
    assert_eq!(fs::read(&ext_file).unwrap(), b"other installation");
    assert_eq!(fs::read(&log_path).unwrap().len(), 1200);
}

// =========================================================================
// 6. End-to-end compiled `fw-hook-shim` binary tests
// =========================================================================

#[test]
fn binary_end_to_end_all_modes_and_exact_framing() {
    // --version
    let (code, out, _) = run_shim(&["--version"], b"");
    assert_eq!(code, 0);
    assert!(String::from_utf8(out).unwrap().starts_with("fw-hook-shim "));

    // Invalid args exit 2
    let (code, _, err) = run_shim(&["--module", "unknown"], b"");
    assert_eq!(code, 2);
    assert!(String::from_utf8(err).unwrap().contains("usage:"));

    let dir = TempDir::new("bin-e2e");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // 1. guard_paths
    let guard_cfg = skill.join("hooks.json");
    fs::write(
        &guard_cfg,
        r#"{"enabled":true,"codex_t3":{"enabled":true},"thread_identity":{"roster_path":"roster.json"},"roots":{"references":["\\\\server\\share"]},"modules":{"guard_paths":{"enabled":true,"rules":[{"id":"priv","prefixes":["/work/private"]}]}}}"#,
    )
    .unwrap();
    let (code, out, _) = run_shim(
        &[
            "--config",
            guard_cfg.to_str().unwrap(),
            "--module",
            "guard_paths",
        ],
        br#"{"hook_event_name":"PreToolUse","cwd":"/work","tool_name":"Write","tool_input":{"file_path":"/work/private/a.txt"}}"#,
    );
    assert_eq!(code, 0);
    let out_str = String::from_utf8(out).unwrap();
    assert!(out_str.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&out_str).unwrap()["hookSpecificOutput"]
            ["permissionDecision"],
        "deny"
    );

    // 2. usage_statusline (normal prints line with trailing newline + saves claude_meter.json)
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let sl_payload = serde_json::to_vec(&json!({
        "session_id": "bin-sess",
        "model": {"display_name": "Sonnet"},
        "context_window": {"used_percentage": 22.5},
        "rate_limits": {
            "five_hour": {"used_percentage": 15.5, "resets_at": now_s + 3600.0},
            "seven_day": {"used_percentage": 44.0, "resets_at": now_s + 86400.0}
        }
    }))
    .unwrap();
    let (code, out, _) = run_shim(
        &[
            "--module",
            "usage_statusline",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        &sl_payload,
    );
    assert_eq!(code, 0);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "[Sonnet] ctx 22% | 5h 16% | 7d 44%\n"
    );
    assert!(daemon.join("claude_meter.json").is_file());

    // 3. usage_hook (fresh status -> emits pace_line with trailing newline)
    let status_iso = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({
            "updated_at": status_iso,
            "pace_line": "USAGE PACE | bin-e2e"
        }))
        .unwrap(),
    )
    .unwrap();
    let (code, out, _) = run_shim(
        &[
            "--module",
            "usage_hook",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        br#"{"session_id":"bin-uh","hook_event_name":"UserPromptSubmit"}"#,
    );
    assert_eq!(code, 0);
    let uh_str = String::from_utf8(out).unwrap();
    assert!(uh_str.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&uh_str).unwrap()["hookSpecificOutput"]["additionalContext"],
        "USAGE PACE | bin-e2e"
    );

    // 4. dispatch_gate_hook (missing meter -> unknown -> DENY with NO trailing newline!)
    fs::write(
        skill.join("config.json"),
        r#"{"dispatch_gate":{"pools":{"codex-pool":{"agents":["Worker 1"],"dispatchers":["Lead"],"meters":["openai/weekly"]}}}}"#,
    )
    .unwrap();
    let (code, out, _) = run_shim(
        &[
            "--module",
            "dispatch_gate_hook",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        br#"{"hook_event_name":"PreToolUse","tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Worker 1: run"}}"#,
    );
    assert_eq!(code, 0);
    let dgh_str = String::from_utf8(out).unwrap();
    assert!(
        !dgh_str.ends_with('\n'),
        "dispatch_gate_hook MUST NOT emit trailing newline on deny: {dgh_str:?}"
    );
    let dgh_doc: Value = serde_json::from_str(&dgh_str).unwrap();
    assert_eq!(dgh_doc["hookSpecificOutput"]["permissionDecision"], "deny");
    assert!(dgh_doc["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("codex-pool holds new work"));
}

#[test]
fn auto_refill_shim_requires_opt_in_and_fresh_snapshot() {
    let dir = TempDir::new("auto-refill");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir(&daemon).unwrap();
    let config = skill.join("config.json");
    let state = daemon.join("slot_refill.json");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut observation = json!({
        "observed_at": now,
        "snapshot": {
            "active_slots_per_pool": {"writers": 2},
            "active_slots_per_host": {},
            "current_ram_pct": 50.0,
            "active_heavy_local": 0,
            "provider_gates": {"codex": "allow"},
            "burn_mode_providers": ["codex"],
            "active_conflict_keys": []
        },
        "candidates": [{
            "task_id": "build-42",
            "priority": 1,
            "required_pool": "writers",
            "provider": "codex",
            "is_heavy_local": false,
            "remote_eligible": false,
            "conflict_key": null
        }]
    });
    fs::write(&state, observation.to_string()).unwrap();
    let invoke_with = |input: &[u8]| {
        let args = ["--module", "auto_refill", "--skill-dir", skill.to_str().unwrap()];
        let (code, out, err) = run_shim(&args, input);
        assert_eq!(code, 0);
        assert!(err.is_empty());
        out
    };
    let invoke = || invoke_with(br#"{"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{}}"#);
    assert!(invoke().is_empty());
    fs::write(
        &config,
        r#"{"slot_refill":{"enabled":false,"burn_mode_floor":3}}"#,
    )
    .unwrap();
    assert!(invoke().is_empty());
    fs::write(
        &config,
        r#"{"slot_refill":{"enabled":true,"burn_mode_floor":3}}"#,
    )
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&invoke()).unwrap(),
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "additionalContext": "Fleet Watch refill suggestions. Recheck admission before dispatch.\n- build-42 → writers (local)"
            }
        })
    );
    let native = invoke_with(br#"{"hookEventName":"PreToolUse","toolCall":{"name":"read_file","args":{"Path":"/tmp/demo"}}}"#);
    let doc: Value = serde_json::from_slice(&native).unwrap();
    assert_eq!(doc["decision"], "allow");
    assert!(doc["reason"].as_str().unwrap().contains("build-42"));
    assert!(doc.get("hookSpecificOutput").is_none());
    for observed_at in [now - 61, now + 3600] {
        observation["observed_at"] = json!(observed_at);
        fs::write(&state, observation.to_string()).unwrap();
        assert!(invoke().is_empty());
    }
    fs::write(&state, b"{").unwrap();
    assert!(invoke().is_empty());
}

#[test]
fn sidecar_lock_busy_and_nonregular_lock_refused() {
    let dir = TempDir::new("lock-test");
    let lock_path = dir.path().join("test.lock");

    let guard = lock_sidecar(
        &lock_path,
        Duration::from_millis(100),
        Duration::from_millis(10),
    )
    .expect("first lock succeeds");
    assert!(matches!(
        lock_sidecar(
            &lock_path,
            Duration::from_millis(50),
            Duration::from_millis(10)
        ),
        Err(LockError::Busy)
    ));
    drop(guard);
    assert!(lock_sidecar(
        &lock_path,
        Duration::from_millis(100),
        Duration::from_millis(10)
    )
    .is_ok());

    // Directory at lock path is refused immediately.
    let dir_lock = dir.path().join("dir.lock");
    fs::create_dir(&dir_lock).unwrap();
    assert!(lock_sidecar(
        &dir_lock,
        Duration::from_millis(50),
        Duration::from_millis(10)
    )
    .is_err());
}

#[test]
fn usage_hook_corrupt_float_offset_and_naive_local_timestamp() {
    let dir = TempDir::new("uh-corrupt-off");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // Naive local timestamp parses cleanly (Trap 4: local vs offset ISO timestamps).
    let local_now_str = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S").to_string();
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({"updated_at": local_now_str})).unwrap(),
    )
    .unwrap();
    fs::write(
        daemon.join("events.jsonl"),
        b"{\"kind\":\"callout\",\"line\":\"old-before-corrupt\"}\n",
    )
    .unwrap();
    let cur_id = uh::file_id(&daemon.join("events.jsonl"));
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    delivered_usage(skill, "s1", now_s, Duration::from_secs(1));
    let key = single_cursor(&daemon);
    // Float `off: 0.0` is NOT a strict integer: treated as unknown -> skips to end_offset!
    fs::write(
        daemon.join("hook_seen.json"),
        format!(r#"{{"v":1,"sessions":{{"{key}":{{"off":0.0,"id":"{cur_id}","seen":{now_s}}}}}}}"#),
    )
    .unwrap();
    let out = delivered_usage(skill, "s1", now_s + 1.0, Duration::from_millis(200));
    assert_eq!(out, "");
}

#[test]
fn statusline_wrap_timeout_transcript_mtime_and_quiet_cli() {
    let dir = TempDir::new("sl-extra");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // Transcript mtime older than now caps observed_at.
    let transcript = dir.path().join("transcript.jsonl");
    fs::write(&transcript, b"{}\n").unwrap();
    let mtime = fs::metadata(&transcript)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    let future_now = mtime + 500.0;
    let data = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "transcript_path": transcript.to_str().unwrap(),
        "session_id": "tr-sess",
        "rate_limits": {"five_hour": {"used_percentage": 25}}
    }))
    .unwrap();
    assert!(sl::save_with_clock(&data, skill, || future_now, Duration::from_millis(200)).unwrap());
    let saved: Value =
        serde_json::from_str(&fs::read_to_string(daemon.join(sl::METER_FILE)).unwrap()).unwrap();
    assert!((saved["observed_at"].as_f64().unwrap() - mtime).abs() < 1.0);
    assert!((saved["written_at"].as_f64().unwrap() - future_now).abs() < 1.0);

    // Timeout on slow wrapped command returns None cleanly.
    let sleep_cmd = if cfg!(windows) {
        let (prog, _) = sl::shell_for_wrap("sleep 2");
        if prog.to_string_lossy().to_ascii_lowercase().contains("bash") {
            "sleep 2"
        } else {
            "Start-Sleep -Seconds 2"
        }
    } else {
        "sleep 2"
    };
    assert!(sl::run_wrapped_with_timeout(sleep_cmd, b"{}", Duration::from_millis(120)).is_none());

    // --quiet CLI saves meter and outputs 0 bytes.
    let dir_q = TempDir::new("sl-quiet");
    let (code, out, _) = run_shim(
        &[
            "--module",
            "usage_statusline",
            "--skill-dir",
            dir_q.path().to_str().unwrap(),
            "--quiet",
        ],
        br#"{"model":"Opus","rate_limits":{"five_hour":{"used_percentage":11}}}"#,
    );
    assert_eq!(code, 0);
    assert!(out.is_empty());
    assert!(dir_q.path().join("daemon").join(sl::METER_FILE).is_file());
}

#[test]
fn saved_view_gemini_antigravity_claude_and_malformed_cases() {
    let status = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "updated_at": NOW - 10.0,
        "interval_s": 120,
        "meters": {
            "codex": {
                "ok": true, "stale": false, "as_of": NOW - 30.0, "checked_at": NOW - 20.0,
                "primary": {"pct": 50, "window_min": 300, "resets_at_epoch": NOW + 3600.0, "reset_passed": 0},
                "secondary": {"pct": 40, "window_min": 10080, "resets_at_epoch": NOW + 86400.0}
            }
        },
        "gemini_meter": {
            "ok": true, "stale": false, "reason": "missing_buckets", "source": "agy_cli",
            "as_of": NOW - 600.0, "checked_at": NOW - 20.0,
            "primary": {"pct": 20, "window_min": 300, "resets_at_epoch": NOW + 3600.0},
            "antigravity_claude": {
                "as_of": NOW - 700.0, "source": "agy_cli",
                "secondary": {"pct": 65, "window_min": 10080, "resets_at_epoch": NOW + 86400.0}
            }
        }
    }))
    .unwrap();

    let wins = saved_view::project_saved_windows(None, Some(&status), NOW);
    // codex primary has malformed reset_passed (0 instead of bool) -> unknown.
    let codex_5h = wins
        .iter()
        .find(|w| w.provider == "openai" && w.window == "five_hour")
        .unwrap();
    assert_eq!(codex_5h.freshness, "unknown");
    // codex secondary is fresh.
    let codex_wk = wins
        .iter()
        .find(|w| w.provider == "openai" && w.window == "weekly")
        .unwrap();
    assert_eq!(codex_wk.freshness, "fresh");
    // gemini reason == "missing_buckets" -> gemini unknown, while antigravity_claude allows "missing_buckets"!
    let gem_5h = wins
        .iter()
        .find(|w| w.provider == "gemini" && w.window == "five_hour")
        .unwrap();
    assert_eq!(gem_5h.freshness, "unknown");
    let ag_wk = wins
        .iter()
        .find(|w| w.provider == "antigravity_claude" && w.window == "weekly")
        .unwrap();
    assert_eq!(ag_wk.freshness, "fresh");
    assert_eq!(ag_wk.usage_percent, Some(65.0));

    // Negative millisecond timestamps match Python test_negative_millisecond_daemon_timestamps_match_the_saved_meter.
    let neg_now = -315_619_200.0;
    let ms = neg_now * 1000.0;
    let claude_neg = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "observed_at": ms,
        "written_at": ms,
        "rate_limits": {
            "five_hour": {"used_percentage": 80, "resets_at": neg_now + 3600.0},
            "seven_day": {"used_percentage": 90, "resets_at": neg_now + 43200.0}
        }
    }))
    .unwrap();
    let status_neg = serde_json::from_value::<serde_json::Map<String, Value>>(json!({
        "updated_at": ms,
        "meters": {"claude": {"ok": true, "stale": false, "as_of": ms, "checked_at": ms}}
    }))
    .unwrap();
    let (rows_neg, _) = saved_view::view(Some(&claude_neg), Some(&status_neg), neg_now).unwrap();
    assert_eq!(rows_neg[0].freshness, "fresh");
    assert_eq!(rows_neg[0].observed_at, Some(neg_now));
    assert_eq!(rows_neg[0].usage_percent, Some(80.0));
}

#[test]
fn dispatch_gate_hook_unreadable_configs_off_switches_insertion_order_and_disk_hysteresis() {
    let dir = TempDir::new("dgh-more");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    // Unreadable configs deny recognized dispatch even without known target, but allow Read/Bash git.
    let send = json!({"hook_event_name":"PreToolUse","tool_name":"mcp__t3-code__t3_thread_send","tool_input":{"threadId":"unknown-thr"}});
    let read_ev =
        json!({"hook_event_name":"PreToolUse","tool_name":"Read","tool_input":{"file_path":"x"}});
    let git_ev = json!({"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"git status"}});
    for bad_cfg in [
        "{bad",
        r#"{"dispatch_gate":[]}"#,
        r#"{"dispatch_gate":{"pools":"bad","enabled":false}}"#,
    ] {
        fs::write(skill.join("config.json"), bad_cfg).unwrap();
        let ans = dgh::decide(&send, skill, Some(NOW), None).expect("must deny unreadable");
        assert!(ans["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("config_unreadable"));
        assert!(dgh::decide(&read_ev, skill, Some(NOW), None).is_none());
        assert!(dgh::decide(&git_ev, skill, Some(NOW), None).is_none());
    }

    // > 32 pools -> config_unreadable:too_many_pools denies recognized dispatch.
    let mut big_pools = serde_json::Map::new();
    for i in 0..=tg::MAX_POOLS {
        big_pools.insert(
            format!("p-{i:02}"),
            json!({"agents": [format!("Agent {i}")], "meters": []}),
        );
    }
    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({"dispatch_gate": {"pools": big_pools}})).unwrap(),
    )
    .unwrap();
    let ans = dgh::decide(&send, skill, Some(NOW), None).expect("pool overflow must deny");
    assert!(ans["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("config_unreadable"));

    // enforce: false allows oversized & over-nested inputs too.
    fs::write(
        skill.join("config.json"),
        r#"{"dispatch_gate":{"enforce":false}}"#,
    )
    .unwrap();
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));
    assert!(dgh::event_decision_with_limit(
        Cursor::new(deep.as_bytes()),
        skill,
        dgh::STDIN_MAX,
        Some(NOW),
        None
    )
    .is_none());

    // End-to-end live disk projection + team_gate.json hysteresis via compiled binary!
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    // Set weekly window ~50% elapsed (3.5 days left of 7 days) and usage 49.8% -> gap = -0.2 pts.
    // Because prior team_gate.json is latched (reopen_margin_pts = 0.5), -0.2 > -0.5 -> HOLD (reopen_wait)!
    let half_week = 3.5 * 86400.0;
    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({
            "dispatch_gate": {
                "pools": {
                    "build-pool": {
                        "agents": ["Builder"],
                        "dispatchers": ["Lead"],
                        "meters": ["openai/weekly"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        daemon.join("status.json"),
        serde_json::to_string(&json!({
            "updated_at": now_s - 5.0,
            "interval_s": 120,
            "meters": {
                "codex": {
                    "ok": true, "stale": false,
                    "as_of": now_s - 10.0, "checked_at": now_s - 6.0,
                    "secondary": {
                        "pct": 49.8,
                        "window_min": 10080,
                        "resets_at_epoch": now_s - 10.0 + half_week
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        daemon.join("team_gate.json"),
        serde_json::to_string(&json!({
            "schema": tg::SCHEMA,
            "updated_at": now_s - 30.0,
            "pools": {
                "build-pool": {
                    "state": "hold",
                    "reason": "over_pace",
                    "latched": true,
                    "since": now_s - 120.0
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let (code, out, _) = run_shim(
        &[
            "--module",
            "dispatch_gate_hook",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        br#"{"hook_event_name":"PreToolUse","tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Builder: run"}}"#,
    );
    assert_eq!(code, 0);
    let text = String::from_utf8(out).unwrap();
    assert!(!text.ends_with('\n'));
    assert!(text.contains("reopen_wait"), "got: {text}");

    // Remove team_gate.json (no prior latch): same -0.2 pts reading is now OPEN (empty stdout)!
    fs::remove_file(daemon.join("team_gate.json")).unwrap();
    let (code, out, _) = run_shim(
        &[
            "--module",
            "dispatch_gate_hook",
            "--skill-dir",
            skill.to_str().unwrap(),
        ],
        br#"{"hook_event_name":"PreToolUse","tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Builder: run"}}"#,
    );
    assert_eq!(code, 0);
    assert!(
        out.is_empty(),
        "expected open allow, got: {:?}",
        String::from_utf8_lossy(&out)
    );
}

#[test]
fn dispatch_gate_hook_refuses_redirected_daemon_directory() {
    let dir = TempDir::new("dgh-redirect");
    let outside = TempDir::new("dgh-redirect-ext");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    let ext = outside.path();
    fs::write(ext.join(dgh::LOG), b"other installation").unwrap();

    #[cfg(windows)]
    {
        let status = Command::new("cmd")
            .args([
                "/d",
                "/c",
                "mklink",
                "/J",
                daemon.to_str().unwrap(),
                ext.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("create junction");
        assert!(status.success());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(ext, &daemon).expect("create symlink");
    }

    struct RedirectGuard(PathBuf);
    impl Drop for RedirectGuard {
        fn drop(&mut self) {
            #[cfg(windows)]
            {
                let _ = fs::remove_dir(&self.0);
            }
            #[cfg(unix)]
            {
                let _ = fs::remove_file(&self.0);
            }
        }
    }
    let _guard = RedirectGuard(daemon.clone());

    let (s, _) = tg::settings(&serde_json::Map::new());
    dgh::log(skill, &s, "must-not-write-across-redirect");
    assert_eq!(fs::read(ext.join(dgh::LOG)).unwrap(), b"other installation");
}

#[test]
fn guards_evaluate_git_and_normalize_protected_paths_natively() {
    let dir = TempDir::new("guards-fb");
    let cfg_path = dir.path().join("hooks.json");
    fs::write(
        &cfg_path,
        r#"{"enabled":true,"codex_t3":{"enabled":true},"thread_identity":{"roster_path":"roster.json"},"roots":{"references":["\\\\server\\share"]},"modules":{"guard_paths":{"enabled":true,"on_error":"allow","rules":[{"id":"priv","prefixes":["/work/private"]}]},"guard_protected_branches":{"enabled":true,"branches":["main"]},"guard_commands":{"enabled":true,"rules":[{"id":"publish","pattern":"deploy prod","action":"deny"}]}}}"#,
    )
    .unwrap();

    for (module, tool, input, decision) in [
        ("guard_paths", "Write", json!({"file_path":"/work/tmp/../private"}), Some("deny")),
        ("guard_protected_branches", "Bash", json!({"command":"cd /src/GitHub/repo && npm test"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"ls .github/workflows"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"bash ./scripts/gitlab.sh"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"sudo --unknown ls .github/workflows"}), None),
        ("guard_protected_branches", "PowerShell", json!({"command":"pwsh -File scripts/gitlab.ps1"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"sh -c 'git.exe push origin main'"}), Some("deny")),
        ("guard_commands", "Bash", json!({"command":"deploy prod"}), Some("deny")),
        ("guard_commands", "Monitor", json!({"command":"deploy prod"}), Some("deny")),
        ("guard_commands", "Bash", json!({"command":"deploy test"}), None),
        ("guard_commands", "PowerShell", json!({"command":"py -m tools.coach_lessons approve L1"}), Some("deny")),
        ("guard_commands", "Bash", json!({"command":"echo 'python tools/coach_lessons.py approve L1'"}), None),
        ("guard_commands", "Bash", json!({"command":"python tools/coach_lessons.py export-overlay --out reject"}), None),
        ("guard_commands", "PowerShell", json!({"command":"pwsh -EncodedCommand RwBlAHQALQBEAGEAdABlAA=="}), Some("ask")),
        ("guard_commands", "PowerShell", json!({"command":"pwsh -EncodedCommand invalid!"}), Some("deny")),
        ("guard_paths", "Write", json!({"file_path":false}), None),
        ("guard_protected_branches", "Bash", json!({"command":"git status"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"git push origin main"}), Some("deny")),
        ("guard_protected_branches", "Bash", json!({"command":"git push origin feature"}), None),
        ("guard_protected_branches", "Bash", json!({"command":"git switch main && git commit -m example"}), Some("deny")),
        ("guard_protected_branches", "Bash", json!({"command":r#"powershell -NoProfile "git push origin main""#}), Some("deny")),
        ("guard_protected_branches", "Bash", json!({"command":"env X=1 command -p git push origin main"}), Some("deny")),
        ("guard_protected_branches", "Bash", json!({"command":"sudo --unknown git push origin main"}), Some("ask")),
        ("guard_protected_branches", "Bash", json!({"command":"git push"}), Some("ask")),
    ] {
        let event = json!({"hook_event_name":"PreToolUse","cwd":"/work","tool_name":tool,"tool_input":input});
        let (code, out, _) = run_shim(&["--config", cfg_path.to_str().unwrap(), "--module", module], &serde_json::to_vec(&event).unwrap());
        assert_eq!(code, 0);
        let doc: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(doc["hookSpecificOutput"]["permissionDecision"].as_str(), decision);
    }
}

#[test]
fn installed_command_guard_uses_the_safety_switch_and_full_input_error_policy() {
    let dir = TempDir::new("command-switch");
    let config = dir.path().join("hooks-guard-config.json");
    fs::write(&config, r#"{"enabled":true,"modules":{"guard_commands":{"on_error":"allow","rules":[{"id":"publish","pattern":"deploy prod"}]}}}"#).unwrap();
    fs::create_dir(dir.path().join("daemon")).unwrap();
    let switches = dir.path().join("daemon/hooks_toggles.json");
    let run = |input: &[u8]| {
        let (code, out, _) = run_shim(&["--config", config.to_str().unwrap(), "--module", "guard_commands"], input);
        assert_eq!(code, 0);
        serde_json::from_slice::<Value>(&out).unwrap()
    };
    let event = br#"{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"deploy prod"}}"#;
    for enabled in [true, false] {
        fs::write(&switches, json!({"schema_version":1,"hooks":{"guard_commands":enabled}}).to_string()).unwrap();
        assert_eq!(run(event)["hookSpecificOutput"]["permissionDecision"].as_str(), enabled.then_some("deny"));
        assert_eq!(run(b"{"), json!({}));
    }
    fs::write(&switches, r#"{"schema_version":1,"hooks":{"guard_commands":true}}"#).unwrap();
    // A selected overlay cannot override the global opt-in. A corrupt
    // overlay on an enabled guard must ask instead of silently allowing.
    fs::write(&config, r#"{"enabled":false}"#).unwrap();
    assert_eq!(run(event), json!({}));
    fs::write(&config, r#"{"enabled":true}"#).unwrap();
    fs::write(&switches, b"{").unwrap();
    assert_eq!(run(event)["hookSpecificOutput"]["permissionDecision"], "ask");
    fs::write(&switches, r#"{"schema_version":1,"hooks":{"guard_commands":true}}"#).unwrap();
    fs::write(&config, r#"{"enabled":true,"limits":{"input_bytes":16},"modules":{"guard_commands":{"on_error":"allow"}}}"#).unwrap();
    assert_eq!(run(event)["hookSpecificOutput"]["permissionDecision"], "ask");
}

#[test]
fn dispatch_gate_step_down_burn_throttle_failover_and_pace_exemption() {
    let dir = TempDir::new("dgh-advanced");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({
            "burn_mode": {"anthropic": true},
            "dispatch_gate": {
                "step_down": true,
                "pace_exemptions": true,
                "throttle": true,
                "failover": true,
                "pace_exempt_agents": ["exempt-worker"],
                "orchestrators": ["lead-orch"],
                "pools": {
                    "openai-workers": {
                        "agents": ["Worker One", "exempt-worker"],
                        "dispatchers": ["lead-orch"],
                        "meters": ["openai/weekly"],
                        "failover": "anthropic-burn"
                    },
                    "anthropic-burn": {
                        "agents": ["Burn Worker"],
                        "dispatchers": ["lead-orch"],
                        "meters": ["anthropic/weekly"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let over_both = all_rows(5.0, 5.0, -2.0);
    // 1. Anthropic has burn_mode=true -> over_pace (5.0 pts, 40% used) stays OPEN!
    let burn_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {"title": "Burn Worker: task"}
    });
    assert!(dgh::decide(&burn_ev, skill, Some(NOW), Some(&over_both)).is_none());

    // 2. OpenAI worker with top-tier model is DENIED, advertising [STEP_DOWN: openai] and -> failover anthropic-burn!
    let top_tier = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {
            "title": "Worker One: task",
            "target": {"driverKind": "codex", "model": "gpt-6.2-sol"}
        }
    });
    let denied =
        dgh::decide(&top_tier, skill, Some(NOW), Some(&over_both)).expect("top tier denied");
    let reason = denied["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("[STEP_DOWN: openai]"), "{reason}");
    assert!(reason.contains("-> failover anthropic-burn"), "{reason}");

    // 3. Same worker with explicit cheaper tier model (gpt-6.1-terra) is ADMITTED via STEP_DOWN!
    let stepped = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {
            "title": "Worker One: task",
            "target": {"driverKind": "codex", "model": "gpt-6.1-terra"}
        }
    });
    assert!(dgh::decide(&stepped, skill, Some(NOW), Some(&over_both)).is_none());

    // 4. Pace-exempt agent is ADMITTED on soft over_pace hold!
    let exempt_ev = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__delegate_task",
        "tool_input": {"title": "exempt-worker: task"}
    });
    assert!(dgh::decide(&exempt_ev, skill, Some(NOW), Some(&over_both)).is_none());

    // 5. Active 429 cooldown in daemon/throttle.json holds anthropic-burn even under burn mode,
    //    and prevents step-down/pace-exemption on openai-workers!
    fs::write(
        daemon.join(tg::THROTTLE_FILE),
        serde_json::to_string(&json!({
            "schema": tg::THROTTLE_SCHEMA,
            "updated_at": NOW - 5.0,
            "providers": {
                "anthropic": {"cooldown_until": NOW + 60.0, "events": []},
                "openai": {"cooldown_until": NOW + 60.0, "events": []}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cool_burn =
        dgh::decide(&burn_ev, skill, Some(NOW), Some(&over_both)).expect("cooldown holds burn");
    assert!(cool_burn["hookSpecificOutput"]["permissionDecisionReason"]
        .as_str()
        .unwrap()
        .contains("cooldown"));
    assert!(dgh::decide(&stepped, skill, Some(NOW), Some(&over_both)).is_some());
    assert!(dgh::decide(&exempt_ev, skill, Some(NOW), Some(&over_both)).is_some());
}

// =========================================================================
// 7. Review finding regression tests (Findings 1-5)
// =========================================================================

#[test]
fn dispatch_gate_hook_lone_surrogate_fails_closed_and_probes_truncation_first() {
    let dir = TempDir::new("dgh-surrogate");
    let skill = dir.path();
    fs::create_dir_all(skill.join("daemon")).unwrap();
    fs::write(
        skill.join("config.json"),
        serde_json::to_string(&json!({
            "dispatch_gate": {
                "enforce": true,
                "pools": {
                    "worker-pool": {
                        "agents": ["Worker A"],
                        "dispatchers": ["Coordinator"],
                        "meters": ["openai/weekly"]
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let over_openai = all_rows(5.0, -2.0, -2.0);
    let all_ok = all_rows(-2.0, -2.0, -2.0);

    // 1. Complete inputs with lone surrogates MUST fail closed (never allow) when enforce: true,
    //    even if they would otherwise target a held or open pool.
    for payload in [
        br#"{"tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Worker A","x":"\ud800"}}"#.as_slice(),
        br#"{"tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Worker A","x":"\udc00"}}"#,
        br#"{"tool_name":"mcp__t3-code__delegate_task","tool_input":{"title":"Worker A","x":"\ud800\u0041"}}"#,
    ] {
        let ans = dgh::event_decision_with_limit(
            Cursor::new(payload),
            skill,
            dgh::STDIN_MAX,
            Some(NOW),
            Some(&over_openai),
        )
        .expect("lone surrogate must fail closed when enforce: true");
        assert_eq!(ans["hookSpecificOutput"]["permissionDecision"], "deny");
        assert!(
            ans["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("ambiguous JSON"),
            "unexpected reason: {ans}"
        );

        // Exact-limit lone surrogate at EOF (no extra bytes) also denies as invalid JSON input.
        let exact_ans = dgh::event_decision_with_limit(
            Cursor::new(payload),
            skill,
            payload.len(),
            Some(NOW),
            Some(&all_ok),
        )
        .expect("exact-limit lone surrogate at EOF must fail closed");
        assert!(exact_ans["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("ambiguous JSON"));
    }

    // 2. Valid surrogate pair truncated right after high surrogate at stdin_max probes stream first
    //    and reports oversized_input ("exceeding ... bytes").
    let valid_pair =
        br#"{"tool_name":"mcp__t3-code__delegate_task","tool_input":{"x":"\ud83c\udfb5"}}"#;
    let cut_after_high = std::str::from_utf8(valid_pair)
        .unwrap()
        .find(r"\udfb5")
        .unwrap();
    let trunc_ans = dgh::event_decision_with_limit(
        Cursor::new(valid_pair),
        skill,
        cut_after_high,
        Some(NOW),
        Some(&all_ok),
    )
    .expect("truncated surrogate pair must deny as oversized");
    assert!(
        trunc_ans["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains(&format!("exceeding {cut_after_high} bytes")),
        "expected oversized reason, got: {trunc_ans}"
    );

    // 3. When enforce: false, lone surrogate is allowed (returns None).
    fs::write(
        skill.join("config.json"),
        r#"{"dispatch_gate":{"enforce":false}}"#,
    )
    .unwrap();
    assert!(dgh::event_decision_with_limit(
        Cursor::new(br#"{"x":"\ud800"}"#),
        skill,
        dgh::STDIN_MAX,
        Some(NOW),
        Some(&over_openai),
    )
    .is_none());
}

#[test]
#[allow(unsafe_code, reason = "the chmod case does not apply to root, so the test asks libc for the user ID")]
fn dispatch_gate_hook_load_config_missing_vs_unreadable_access() {
    let dir = TempDir::new("dgh-cfg-access");
    let missing_skill = dir.path().join("does-not-exist");
    let send = json!({
        "hook_event_name": "PreToolUse",
        "tool_name": "mcp__t3-code__t3_thread_send",
        "tool_input": {"threadId": "unknown-thr"}
    });
    // Missing skill directory has no config -> allowed for unidentified dispatch.
    assert!(dgh::decide(&send, &missing_skill, Some(NOW), None).is_none());

    // Unreadable config.json denies recognized dispatch as config_unreadable.
    let skill = dir.path().join("locked-skill");
    fs::create_dir_all(&skill).unwrap();
    let cfg_path = skill.join("config.json");
    fs::write(&cfg_path, r#"{"dispatch_gate":{"enforce":false}}"#).unwrap();

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Exclusive open (share_mode = 0) denies concurrent reads with ERROR_SHARING_VIOLATION.
        let _lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&cfg_path)
            .expect("open config exclusively");
        let ans = dgh::decide(&send, &skill, Some(NOW), None)
            .expect("unreadable locked config must deny");
        assert!(ans["hookSpecificOutput"]["permissionDecisionReason"]
            .as_str()
            .unwrap()
            .contains("config_unreadable"));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` takes no arguments, touches no caller memory and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            fs::set_permissions(&skill, fs::Permissions::from_mode(0o000)).unwrap();
            let ans = dgh::decide(&send, &skill, Some(NOW), None);
            fs::set_permissions(&skill, fs::Permissions::from_mode(0o755)).unwrap();
            let ans = ans.expect("chmod 000 skill dir must deny config_unreadable");
            assert!(ans["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains("config_unreadable"));
        }
    }
}

#[test]
fn statusline_wrap_kills_grandchild_tree_and_bounds_pump_threads() {
    use std::time::Instant;

    let is_bash = !cfg!(windows)
        || sl::shell_for_wrap("echo ok")
            .0
            .to_string_lossy()
            .to_ascii_lowercase()
            .contains("bash");

    // 1. Parent shell exits immediately while a grandchild keeps stdout open for 30s.
    //    Process-tree kill + deadline-bounded reader wait MUST terminate the grandchild and return None fast.
    let grandchild_cmd = if is_bash {
        "sleep 30 & echo started"
    } else {
        "$p = New-Object System.Diagnostics.ProcessStartInfo('powershell.exe','-NoProfile -NonInteractive -Command Start-Sleep -Seconds 30'); $p.UseShellExecute = $false; [void][System.Diagnostics.Process]::Start($p); Write-Output started"
    };
    let t0 = Instant::now();
    let res = sl::run_wrapped_with_timeout(grandchild_cmd, b"{}", Duration::from_millis(250));
    let elapsed = t0.elapsed();
    assert!(res.is_none(), "expected timeout None, got {res:?}");
    assert!(
        elapsed < Duration::from_secs(4),
        "grandchild pipe leak hung past bounded drain: {elapsed:?}"
    );

    // 2. Large stdin (> OS pipe buffer) into unresponsive sleeping child must also timeout and drain cleanly.
    let sleep_cmd = if is_bash {
        "sleep 30"
    } else {
        "Start-Sleep -Seconds 30"
    };
    let big_stdin = vec![b'x'; 160 * 1024];
    let t1 = Instant::now();
    let res2 = sl::run_wrapped_with_timeout(sleep_cmd, &big_stdin, Duration::from_millis(250));
    let elapsed2 = t1.elapsed();
    assert!(res2.is_none());
    assert!(
        elapsed2 < Duration::from_secs(4),
        "blocked stdin writer hung past bounded drain: {elapsed2:?}"
    );
}

#[test]
fn statusline_wrapped_command_case_insensitive_self_recursion_check() {
    let dir = TempDir::new("sl-wrap-case");
    let skill = dir.path();

    for self_cmd in [
        "C:/Tools/FW-HOOK-SHIM.EXE --module usage_statusline --skill-dir /x",
        "fw-hook-shim --module USAGE_STATUSLINE --skill-dir /x",
        "Fw-Hook-Shim.Exe --module Usage_Statusline",
        "python3 C:/Skills/Usage_Statusline.PY --wrap",
        "PYTHON USAGE_STATUSLINE.PY",
    ] {
        fs::write(
            skill.join(sl::WRAP_FILE),
            serde_json::to_string(&json!({"statusLine": {"command": self_cmd}})).unwrap(),
        )
        .unwrap();
        assert!(
            sl::wrapped_command(skill).is_none(),
            "expected self-recursive command to be rejected: {self_cmd}"
        );
    }

    // Non-self mixed-case command preserves original casing.
    let legit = "MyCustomStatus.EXE --Flag Value";
    fs::write(
        skill.join(sl::WRAP_FILE),
        serde_json::to_string(&json!({"statusLine": {"command": legit}})).unwrap(),
    )
    .unwrap();
    assert_eq!(sl::wrapped_command(skill).as_deref(), Some(legit));
}

#[test]
fn format_py_g_six_significant_digits_parity() {
    let cases = [
        (0.0, "0"),
        (-0.0, "0"),
        (40.0, "40"),
        (46.5, "46.5"),
        (99.25, "99.25"),
        (0.5, "0.5"),
        (0.0001, "0.0001"),
        (0.000123456789, "0.000123457"),
        (0.001234567, "0.00123457"),
        (-0.001234567, "-0.00123457"),
        (0.00009999999, "0.0001"),
        (0.00009999994, "9.99999e-05"),
        (0.09999996, "0.1"),
        (123456.0, "123456"),
        (999999.4, "999999"),
        (999999.5, "1e+06"),
        (999999.9, "1e+06"),
        (1e6, "1e+06"),
        (1e-5, "1e-05"),
        (1e100, "1e+100"),
        (1e-100, "1e-100"),
    ];
    for (val, expected) in cases {
        assert_eq!(format_py_g(val), expected, "format_py_g({val:?})");
    }
}

#[test]
fn usage_hook_captures_now_inside_sidecar_lock() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::thread;

    let dir = TempDir::new("uh-lock-now");
    let skill = dir.path();
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();

    delivered_usage(skill, "s-race", NOW, Duration::from_secs(1));
    let key = single_cursor(&daemon);
    // Hold hook_seen.lock while spawning a waiter that uses compute_with_clock.
    let lock_path = daemon.join("hook_seen.lock");
    let held = lock_sidecar(
        &lock_path,
        Duration::from_millis(500),
        Duration::from_millis(10),
    )
    .expect("acquire test lock");

    let released = Arc::new(AtomicBool::new(false));
    let released_clone = Arc::clone(&released);
    let skill_owned = skill.to_path_buf();

    let handle = thread::spawn(move || {
        uh::compute_with_clock(
            &skill_owned,
            "s-race",
            || {
                assert!(
                    released_clone.load(Ordering::SeqCst),
                    "clock must be read inside lock_sidecar, not before acquiring the lock"
                );
                NOW + 1.0
            },
            Duration::from_secs(2),
        )
    });

    // Give waiter time to block on lock_sidecar, then write warned=NOW and release.
    thread::sleep(Duration::from_millis(80));
    fs::write(
        daemon.join("hook_seen.json"),
        serde_json::to_string(&json!({
            "v": 1,
            "sessions": {
                (key): {"off": 0, "id": "", "err": null, "seen": NOW, "warned": NOW}
            }
        }))
        .unwrap(),
    )
    .unwrap();
    released.store(true, Ordering::SeqCst);
    drop(held);

    let out = handle.join().expect("worker thread panicked");
    // Because now (NOW + 1.0) was captured inside the lock, warned (NOW) is NOT in the future,
    // so no duplicate stale warning fires.
    assert_eq!(out, "");
}

#[test]
fn binary_guard_mode_handles_broken_stdout_pipe_without_panic() {
    let dir = TempDir::new("bin-broken-pipe");
    let cfg_path = dir.path().join("hooks.json");
    fs::write(
        &cfg_path,
        r#"{"enabled":true,"codex_t3":{"enabled":true},"thread_identity":{"roster_path":"roster.json"},"roots":{"references":["\\\\server\\share"]},"modules":{"guard_paths":{"enabled":true,"rules":[{"id":"priv","prefixes":["/work/private"]}]}}}"#,
    )
    .unwrap();

    let mut child = Command::new(shim_bin())
        .args([
            "--config",
            cfg_path.to_str().unwrap(),
            "--module",
            "guard_paths",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fw-hook-shim");

    // Close stdout read end before feeding stdin so writing the response hits BrokenPipe.
    drop(child.stdout.take());
    {
        use std::io::Write;
        let mut s = child.stdin.take().unwrap();
        let _ = s.write_all(
            br#"{"hook_event_name":"PreToolUse","cwd":"/work","tool_name":"Read","tool_input":{"file_path":"/work/ok.txt"}}"#,
        );
    }
    let out = child.wait_with_output().expect("wait fw-hook-shim");
    assert_eq!(
        out.status.code(),
        Some(0),
        "broken stdout pipe must exit 0, stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn protected_branches_unknown_wrappers_ask_while_benign_git_paths_allow() {
    let dir = TempDir::new("pb-wrappers");
    let cfg_path = dir.path().join("hooks.json");
    fs::write(
        &cfg_path,
        r#"{"enabled":true,"modules":{"guard_protected_branches":{"enabled":true,"branches":["main"],"action":"deny"}}}"#,
    )
    .unwrap();

    let run = |cmd: &str| -> String {
        let mut child = Command::new(shim_bin())
            .args([
                "--config",
                cfg_path.to_str().unwrap(),
                "--module",
                "guard_protected_branches",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn fw-hook-shim");
        {
            use std::io::Write;
            let mut s = child.stdin.take().unwrap();
            let ev = json!({
                "hook_event_name": "PreToolUse",
                "cwd": "/work",
                "tool_name": "Bash",
                "tool_input": { "command": cmd }
            });
            s.write_all(ev.to_string().as_bytes()).unwrap();
        }
        let out = child.wait_with_output().expect("wait fw-hook-shim");
        assert_eq!(out.status.code(), Some(0), "cmd={cmd}");
        String::from_utf8(out.stdout).unwrap()
    };

    for known_wrapped in [
        "stdbuf -oL git push origin main",
        "doas git push origin main",
        "unbuffer git push origin main",
    ] {
        let stdout = run(known_wrapped);
        let doc: Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|e| panic!("{known_wrapped}: {e} ({stdout})"));
        assert_eq!(
            doc["hookSpecificOutput"]["permissionDecision"],
            "deny",
            "known wrapper must deny protected push: {known_wrapped}"
        );
    }

    for wrapped in [
        "find . -exec git push origin main ;",
        "stdbuf --unknown git push origin main",
        "proxychains git push origin main",
        "custom-wrapper --opt git push origin main",
    ] {
        let stdout = run(wrapped);
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{wrapped}: {e} ({stdout})"));
        assert_eq!(
            doc["hookSpecificOutput"]["permissionDecision"],
            "ask",
            "unknown wrapper must fail closed to ask: {wrapped}"
        );
    }

    for benign in [
        "cd GitHub/x && ls",
        "ls .github/workflows",
        "bash ./scripts/gitlab.sh",
        "echo git push origin main",
    ] {
        let stdout = run(benign);
        assert_eq!(stdout.trim(), "{}", "benign command must allow: {benign}");
    }
}

#[path = "lesson_prompt_inject.rs"]
mod lesson_prompt_inject;
