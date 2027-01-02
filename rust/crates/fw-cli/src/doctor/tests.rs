use std::fs;
use std::io::{Read, Write};

use chrono::Utc;
use serde_json::{Map, Value, json};

use super::config_check::schema_errors;
use super::local_api::{
    LOCAL_API_HEX_ID_LEN_CHARS, LOCAL_API_TOKEN_MIN_LEN_CHARS, LocalApiRecord,
    parse_local_api_record,
};
use super::plan::plan_steps;
use super::soak::{SOAK_LATENCY_SAMPLE_COUNT, soak_percentile_ms};
use super::types::Facts;
use super::*;
use crate::ready;

#[test]
fn doctor_flags_preserve_verdict_and_reduce_text_and_json() {
    let root = std::env::temp_dir().join(format!("absent-doctor-{}", std::process::id()));
    let run = |flags: &[&str]| {
        let mut args = vec![
            "doctor".into(),
            "--skill-dir".into(),
            root.display().to_string(),
            "--now".into(),
            "2026-01-01T00:00:00Z".into(),
        ];
        args.extend(flags.iter().map(|s| s.to_string()));
        crate::run_args(&args)
    };
    let full = run(&["--json"]);
    let text = run(&[]);
    let expected: Value = serde_json::from_str(&full.stdout).unwrap();
    assert!(expected["checks"][0].get("details").is_some());
    assert!(text.stdout.starts_with("doctor: "));
    for flag in ["--compact", "--summary"] {
        let short = run(&[flag, "--json"]);
        let plain = run(&[flag]);
        assert_eq!(short.exit_code, full.exit_code);
        assert_eq!(plain.exit_code, text.exit_code);
        assert!(short.stdout.len() < full.stdout.len());
        assert!(plain.stdout.len() < text.stdout.len());
        let doc: Value = serde_json::from_str(&short.stdout).unwrap();
        assert_eq!(doc["summary"], expected["summary"]);
        assert_eq!(doc["outcome"], expected["outcome"]);
        assert_eq!(doc.get("checks").is_some(), flag == "--compact");
    }
    assert_eq!(
        run(&["--summary", "--compact"]).exit_code,
        crate::EXIT_INVALID_ARGS
    );
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap()
}

#[test]
fn t3_mode_explicit_and_default() {
    assert_eq!(t3_enabled(&obj(json!({}))), Ok(false));
    assert_eq!(
        t3_enabled(&obj(json!({"integrations": {"t3": {"enabled": true}}}))),
        Ok(true)
    );
    assert_eq!(
        t3_enabled(&obj(
            json!({"integrations": {"t3": {"enabled": false}}, "codex_t3": {}})
        )),
        Ok(false)
    );
}

#[test]
fn t3_mode_rejects_bad_shapes() {
    for bad in [
        json!({"integrations": []}),
        json!({"integrations": {"other": {}}}),
        json!({"integrations": {"t3": true}}),
        json!({"integrations": {"t3": {"enabled": "yes"}}}),
        json!({"integrations": {"t3": {"enabled": true, "x": 1}}}),
    ] {
        assert!(t3_enabled(&obj(bad.clone())).is_err(), "{bad}");
    }
}

#[test]
fn t3_mode_legacy_inference() {
    for legacy in [
        json!({"thread_identity": {"roster_path": "r.md"}}),
        json!({"codex_t3": {}}),
        json!({"modules": {"auto_clear": {"reset_mode": "t3_fresh_context"}}}),
        json!({"modules": {"auto_clear": {"compact_mode": "t3_compact"}}}),
        json!({"modules": {"auto_restore": {"only_thread_id": "abc"}}}),
        json!({"modules": {"handoff_snapshot": {"handoff_path": "h-{thread_key}.md"}}}),
    ] {
        assert_eq!(t3_enabled(&obj(legacy.clone())), Ok(true), "{legacy}");
    }
    assert_eq!(
        t3_enabled(&obj(
            json!({"modules": {"auto_clear": {"t3_thread_id": ""}}})
        )),
        Ok(false)
    );
}

#[test]
fn schema_errors_flag_wrong_shapes() {
    let errs = schema_errors(&obj(json!({
        "service": {"mode": "always"},
        "interval_s": -1,
        "burn_mode": {"anthropic": "yes"}
    })));
    assert_eq!(
        errs,
        vec![
            "service_mode_invalid",
            "interval_s_invalid",
            "burn_mode_not_bool"
        ]
    );
    assert!(
        schema_errors(&obj(
            json!({"service": {"mode": "none"}, "interval_s": 120})
        ))
        .is_empty()
    );
}

#[test]
fn selection_parsing_is_canonical() {
    assert_eq!(
        parse_selection("mcp,watcher").unwrap(),
        vec!["watcher", "mcp"]
    );
    assert_eq!(parse_selection("").unwrap(), Vec::<String>::new());
    assert!(parse_selection("watcher,watcher").is_err());
    assert!(parse_selection("gui").is_err());
}

#[test]
fn selection_error_redacts_secrets() {
    let secret = ["sk", "-ant-", "abcdefghijklmnop"].concat();
    let err = parse_selection(&secret).unwrap_err();
    assert!(!err.contains(&secret), "{err}");
}

#[test]
fn outcome_ranks_blocked_over_warn() {
    let ok = Check::new("a", CheckState::Ok, "x");
    let warn = Check::new("b", CheckState::Warn, "y");
    let blocked = Check::new("c", CheckState::Blocked, "z");
    assert_eq!(outcome_of(std::slice::from_ref(&ok)), "ready");
    assert_eq!(outcome_of(&[ok.clone(), warn.clone()]), "degraded");
    assert_eq!(outcome_of(&[ok, warn, blocked]), "blocked");
}

#[test]
fn plan_has_no_implicit_opt_ins() {
    let facts = Facts::default();
    let steps = plan_steps(&facts, &[]);
    let ids: Vec<&str> = steps.iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, vec!["config", BASE_COMPONENT]);
}

#[test]
fn soak_check_reports_blocked_when_local_api_missing() {
    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let root = std::env::temp_dir().join(format!(
        "fw-cli-soak-missing-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("daemon")).unwrap();
    let inputs = DoctorInputs {
        skill_dir: root.clone(),
        config_path: None,
        bin_dirs: Vec::new(),
        max_snapshot_age_s: ready::READY_DEFAULT_MAX_AGE_S,
        now: Utc::now().into(),
        selected: None,
    };
    let out = run_soak_check(&inputs);
    assert_eq!(out.exit_code, crate::EXIT_TRANSPORT);
    assert_eq!(out.json_output["schema"], SOAK_CHECK_SCHEMA);
    assert_eq!(out.json_output["ok"], false);
    assert_eq!(out.json_output["outcome"], "blocked");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn soak_check_passes_against_loopback_stub_server() {
    use std::net::TcpListener;

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "soak-check-test-token-0123456789abcdef";
    let expected_requests = 7 + SOAK_LATENCY_SAMPLE_COUNT * 2;
    let expected_auth = format!("authorization: bearer {token}");
    let server = std::thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let mut parts = req.split_whitespace();
            let has_auth = req.to_ascii_lowercase().contains(&expected_auth);
            let (status, body) = match (parts.next().unwrap(), parts.next().unwrap()) {
                ("GET", "/v1/sync/stream") if has_auth => {
                    sync_stream::stub(&mut stream, &req);
                    continue;
                }
                ("GET", "/v1/health") => (
                    "200 OK",
                    json!({"schema_version": 1, "ok": true, "service": "fw-daemon"}),
                ),
                ("GET", "/v1/status") if has_auth => (
                    "200 OK",
                    json!({"schema_version": 1, "status": {}}),
                ),
                ("GET", "/v1/threads") if has_auth => (
                    "200 OK",
                    json!({"schema_version": 1, "threads": []}),
                ),
                ("GET", "/v1/schedules") if has_auth => (
                    "200 OK",
                    json!({"schema_version": 1, "schedules": [], "counts": {"total": 0}}),
                ),
                ("GET", "/v1/rag/policy") if has_auth => (
                    "200 OK",
                    json!({"schema_version": 1, "policy": {"schema_version": 1}}),
                ),
                ("POST", "/v1/worktrees") if !has_auth => (
                    "401 Unauthorized",
                    json!({"schema_version": 1, "error": {"code": "unauthorized"}}),
                ),
                _ => (
                    "404 Not Found",
                    json!({"schema_version": 1, "error": {"code": "not_found"}}),
                ),
            };
            let body = body.to_string();
            write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });

    let nanos = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let root =
        std::env::temp_dir().join(format!("fw-cli-soak-ok-{}-{nanos}", std::process::id()));
    let daemon_dir = root.join("daemon");
    fs::create_dir_all(&daemon_dir).unwrap();
    fs::write(
        daemon_dir.join("local-api.json"),
        serde_json::to_vec(&json!({
            "http_port": port,
            "token": token,
            "pid": std::process::id(),
        }))
        .unwrap(),
    )
    .unwrap();

    let inputs = DoctorInputs {
        skill_dir: root.clone(),
        config_path: None,
        bin_dirs: Vec::new(),
        max_snapshot_age_s: ready::READY_DEFAULT_MAX_AGE_S,
        now: Utc::now().into(),
        selected: None,
    };
    let out = run_soak_check(&inputs);
    server.join().unwrap();
    assert_eq!(out.exit_code, crate::EXIT_OK, "{}", out.json_output);
    assert_eq!(out.json_output["schema"], SOAK_CHECK_SCHEMA);
    assert_eq!(out.json_output["ok"], true);
    assert!(
        out.json_output["metrics"]["latency_ms"]["samples"].as_u64()
            == Some((SOAK_LATENCY_SAMPLE_COUNT * 2) as u64)
    );
    assert!(
        !out.json_output.to_string().contains(token),
        "token must never leak into output"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn local_api_record_validation() {
    let valid_token = "a".repeat(LOCAL_API_TOKEN_MIN_LEN_CHARS);
    let valid_instance = "0".repeat(LOCAL_API_HEX_ID_LEN_CHARS);
    let good = obj(json!({
        "port": 4567,
        "http_port": 4568,
        "token": valid_token,
        "instance": valid_instance,
    }));
    assert_eq!(
        parse_local_api_record(&good),
        Some(LocalApiRecord {
            port: 4567,
            http_port: Some(4568),
        })
    );

    let no_http = obj(json!({
        "port": 4567,
        "token": "b".repeat(LOCAL_API_TOKEN_MIN_LEN_CHARS),
        "instance": "f".repeat(LOCAL_API_HEX_ID_LEN_CHARS),
    }));
    assert_eq!(
        parse_local_api_record(&no_http),
        Some(LocalApiRecord {
            port: 4567,
            http_port: None,
        })
    );

    for bad in [
        json!({"port": 0, "token": "a".repeat(32), "instance": "0".repeat(32)}),
        json!({"port": 4567, "http_port": 0, "token": "a".repeat(32), "instance": "0".repeat(32)}),
        json!({"port": 4567, "token": "short", "instance": "0".repeat(32)}),
        json!({"port": 4567, "token": "a".repeat(32), "instance": "not-hex"}),
        json!({"port": 4567, "http_port": "4568", "token": "a".repeat(32), "instance": "0".repeat(32)}),
    ] {
        assert_eq!(parse_local_api_record(&obj(bad.clone())), None, "{bad}");
    }
}

#[test]
fn soak_percentiles_use_the_nearest_rank_like_daemon_telemetry() {
    let ten = [10, 20, 30, 40, 50, 60, 70, 80, 90, 1_000];
    assert_eq!(soak_percentile_ms(&ten, 95, 100), 1_000);
    assert_eq!(soak_percentile_ms(&ten, 50, 100), 50);
    let twenty: Vec<u64> = (1..=20).collect();
    assert_eq!(soak_percentile_ms(&twenty, 95, 100), 19);
    assert_eq!(soak_percentile_ms(&[7], 95, 100), 7);
    assert_eq!(soak_percentile_ms(&[7], 0, 100), 7);
    assert_eq!(soak_percentile_ms(&[], 95, 100), 0);
}

#[test]
fn summary_counts_match_check_states() {
    let checks = vec![
        Check::new("a", CheckState::Ok, "ok"),
        Check::new("b", CheckState::Ok, "ok"),
        Check::new("c", CheckState::Warn, "warn"),
        Check::new("d", CheckState::Blocked, "fail"),
        Check::new("e", CheckState::Unknown, "unknown"),
    ];
    assert_eq!(
        summary_of(&checks),
        json!({"pass": 2, "warn": 1, "fail": 1, "unknown": 1})
    );
}
