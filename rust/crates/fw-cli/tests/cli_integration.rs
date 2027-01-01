use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use ed25519_dalek::{Signer, SigningKey};
use flate2::read::DeflateDecoder;
use regex::Regex;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";

#[path = "portable.rs"]
mod portable;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fw-cli-test-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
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

/// Run the compiled `fleet-watch` binary with all T3_* and PYTHON* vars stripped.
fn run_fw(args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args);
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("T3_") || upper.starts_with("PYTHON") || upper.starts_with("FW_") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("execute fleet-watch binary")
}

#[test]
fn scoped_trace_deletion_never_sends_ids_that_share_a_redacted_storage_key() {
    let skill = TempDir::new("trace-scope");
    let daemon = skill.path().join("daemon");
    fs::create_dir(&daemon).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let record = json!({"http_port": port, "token": "a".repeat(64)});
    fs::write(daemon.join("local-api.json"), record.to_string()).unwrap();

    // The trace store replaces both of these distinct IDs with the same
    // redaction marker. Sending either DELETE would purge both histories.
    let siblings = ["Ax7z".repeat(10), "By8w".repeat(16)];
    for action in ["traces-clear", "traces-delete"] {
        for id in &siblings {
            let out = run_fw(
                &["ops", action, "--json", "--id", id],
                &[("FW_SKILL_DIR", skill.path().to_str().unwrap())],
            );
            assert_eq!(out.status.code(), Some(2), "{action}, length {}", id.len());
            let error: Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(error["error"]["code"], "invalid_arguments");
            assert!(!error.to_string().contains(id));
        }
    }
    assert!(matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock));
}

fn assert_commercial_neutral(text: &str) {
    const INTERNAL_ORG_DIGEST: &str =
        "a08a90ec1125d76612840182ea5cdc1bbd2652caa514775a2d09174c7dbb3f36";
    let forbidden = Regex::new(r"(?i)(?:^|[^a-z0-9])(?:ariel|mai|neon|c-watchdog|tkinter)(?:$|[^a-z0-9])")
        .unwrap();
    let persona_tc = Regex::new(r"(?i)/tc(?:$|[^a-z0-9])").unwrap();
    let word_re = Regex::new(r"[a-z0-9]{4,16}").unwrap();
    assert!(
        !forbidden.is_match(text),
        "found non-neutral term in output:\n{text}"
    );
    assert!(
        !persona_tc.is_match(text),
        "found internal persona tag in output:\n{text}"
    );
    let lower = text.to_ascii_lowercase();
    for m in word_re.find_iter(&lower) {
        let digest = hex::encode(Sha256::digest(m.as_str().as_bytes()));
        assert_ne!(
            digest, INTERNAL_ORG_DIGEST,
            "found internal org name in output:\n{text}"
        );
    }
}

fn write_healthy_status_fixture(skill: &Path) {
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let status = json!({
        "updated_at": "2026-12-04T16:59:00+00:00",
        "snapshot_at": "2026-12-04T16:59:00+00:00",
        "interval_s": 120,
        "level": "HOLD",
        "pace_line": "USAGE PACE Fri 16:59 | weekly ~42.5% (even-pace ceiling 40.0%)",
        "weekly_pct": 42.5,
        "weekly_elapsed_pct": 40,
        "weekly_left_m": 150.25,
        "session_pct": 61,
        "session_window": "14:00-19:00",
        "session_left_m": null,
        "session_budget_m": 47.7,
        "reset": "2026-12-11T13:00:00+00:00",
        "error": null,
        "meters": {
            "claude": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-04T16:58:00+00:00",
                "checked_at": "2026-12-04T16:58:30+00:00",
                "five_hour": {"pct": 61, "resets_at": "2026-12-04T19:00:00+00:00"},
                "seven_day": {"pct": 42.5, "resets_at": "2026-12-11T13:00:00+00:00"}
            },
            "codex": {
                "ok": true,
                "stale": false,
                "as_of": "2026-12-04T16:57:00+00:00",
                "checked_at": "2026-12-04T16:58:00+00:00",
                "primary": {"pct": 12, "resets_at": "2026-12-04T20:00:00+00:00", "window_min": 300},
                "secondary": {"pct": "bad", "window_min": 10080}
            },
            "gemini": null
        }
    });
    fs::write(daemon.join("status.json"), serde_json::to_vec_pretty(&status).unwrap()).unwrap();
    let claude = json!({
        "observed_at": "2026-12-04T16:58:00+00:00",
        "written_at": "2026-12-04T16:58:01+00:00",
        "rate_limits": {
            "five_hour": {"used_percentage": 61, "resets_at": "2026-12-04T19:00:00+00:00"},
            "seven_day": {"used_percentage": 42.5, "resets_at": "2026-12-11T13:00:00+00:00"}
        }
    });
    fs::write(daemon.join("claude_meter.json"), serde_json::to_vec_pretty(&claude).unwrap()).unwrap();
}

/// Extract all entries from a ZIP produced by our deterministic writer.
fn read_zip_entries(zip_bytes: &[u8]) -> HashMap<String, Vec<u8>> {
    let mut entries = HashMap::new();
    let mut pos = 0usize;
    while pos + 30 <= zip_bytes.len() {
        let sig = u32::from_le_bytes(zip_bytes[pos..pos + 4].try_into().unwrap());
        if sig != 0x0403_4b50 {
            break;
        }
        let comp_len = u32::from_le_bytes(zip_bytes[pos + 18..pos + 22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(zip_bytes[pos + 26..pos + 28].try_into().unwrap()) as usize;
        let extra_len = u16::from_le_bytes(zip_bytes[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let name_start = pos + 30;
        let name = String::from_utf8(zip_bytes[name_start..name_start + name_len].to_vec()).unwrap();
        let data_start = name_start + name_len + extra_len;
        let data_end = data_start + comp_len;
        let data = &zip_bytes[data_start..data_end];
        let mut raw = Vec::new();
        match u16::from_le_bytes(zip_bytes[pos + 8..pos + 10].try_into().unwrap()) {
            0 => raw.extend_from_slice(data),
            8 => drop(DeflateDecoder::new(data).read_to_end(&mut raw).unwrap()),
            other => panic!("unexpected zip method {other}"),
        }
        entries.insert(name, raw);
        pos = data_end;
    }
    entries
}

#[test]
fn version_and_invalid_args_exit_codes() {
    let out = run_fw(&["version", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert_commercial_neutral(&stdout);
    let doc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["product"], "Fleet Watch");
    assert_eq!(doc["binary"], "fleet-watch");
    assert_eq!(doc["runtime"], "rust");

    let text_out = run_fw(&["version"], &[]);
    assert_eq!(text_out.status.code(), Some(0));
    let text = String::from_utf8(text_out.stdout).unwrap();
    assert!(text.contains("Fleet Watch"));
    assert_commercial_neutral(&text);

    // Unknown subcommand -> exit 2
    let bad = run_fw(&["nonexistent", "--json"], &[]);
    assert_eq!(bad.status.code(), Some(2));
    let bad_doc: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(bad_doc["ok"], false);
    assert_eq!(bad_doc["error"]["code"], "invalid_arguments");

    // Missing subcommand -> exit 2
    let empty = run_fw(&[], &[]);
    assert_eq!(empty.status.code(), Some(2));

    // Unknown option on version -> exit 2
    let bad_flag = run_fw(&["version", "--bogus"], &[]);
    assert_eq!(bad_flag.status.code(), Some(2));
}

#[test]
fn status_check_health_exit_codes_and_redaction() {
    let tmp = TempDir::new("status");
    let skill = tmp.path().join("skill");
    write_healthy_status_fixture(&skill);
    let skill_s = skill.to_string_lossy().to_string();

    // Healthy -> exit 0
    let ok = run_fw(
        &["status", "--json", "--check-health", "--skill-dir", &skill_s, "--now", NOW_ISO],
        &[],
    );
    assert_eq!(ok.status.code(), Some(0));
    let ok_str = String::from_utf8(ok.stdout).unwrap();
    assert_commercial_neutral(&ok_str);
    let doc: Value = serde_json::from_str(&ok_str).unwrap();
    assert_eq!(doc["schema"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["health"], "healthy");
    assert_eq!(doc["watcher"], "running");
    assert_eq!(doc["meters"][0]["name"], "Claude");
    assert_eq!(doc["meters"][0]["live"], true);
    assert_eq!(doc["meters"][1]["name"], "Codex");
    assert_eq!(doc["meters"][1]["live"], true);
    assert_eq!(doc["meters"][2]["name"], "Gemini");
    assert_eq!(doc["meters"][2]["live"], false);

    // Degraded with secret + user path in error -> exit 5 and scrubbed!
    let status_path = skill.join("daemon").join("status.json");
    let mut degraded: Value = serde_json::from_slice(&fs::read(&status_path).unwrap()).unwrap();
    degraded["error"] = json!(concat!(
        "failed auth ",
        "sk-",
        "ant-api03-secretvalue123456",
        r" at C:\Users\example\secret.json"
    ));
    fs::write(&status_path, serde_json::to_vec(&degraded).unwrap()).unwrap();

    let deg = run_fw(
        &["status", "--json", "--check-health", "--skill-dir", &skill_s, "--now", NOW_ISO],
        &[],
    );
    assert_eq!(deg.status.code(), Some(5));
    let deg_str = String::from_utf8(deg.stdout).unwrap();
    assert!(!deg_str.contains(["sk-", "ant-api03"].concat().as_str()));
    assert!(!deg_str.contains(r"C:\Users\example"));
    assert!(deg_str.contains("<redacted>"));
    assert!(deg_str.contains("%USERPROFILE%"));
    let deg_doc: Value = serde_json::from_str(&deg_str).unwrap();
    assert_eq!(deg_doc["health"], "degraded");
    assert_eq!(deg_doc["ok"], false);

    // Stale heartbeat -> exit 5
    let mut stale: Value = serde_json::from_slice(&fs::read(&status_path).unwrap()).unwrap();
    stale["error"] = Value::Null;
    stale["updated_at"] = json!("2026-12-04T15:00:00+00:00");
    stale["snapshot_at"] = json!("2026-12-04T15:00:00+00:00");
    fs::write(&status_path, serde_json::to_vec(&stale).unwrap()).unwrap();

    let st = run_fw(
        &["status", "--json", "--check-health", "--skill-dir", &skill_s, "--now", NOW_ISO],
        &[],
    );
    assert_eq!(st.status.code(), Some(5));
    let st_doc: Value = serde_json::from_slice(&st.stdout).unwrap();
    assert_eq!(st_doc["health"], "stale");
    assert_eq!(st_doc["watcher"], "not running");

    // Corrupt duplicate-key JSON -> fail closed exit 5
    fs::write(&status_path, br#"{"updated_at":"2026-12-04T16:59:00+00:00","level":"OK","level":"HOLD"}"#).unwrap();
    let dup = run_fw(
        &["status", "--json", "--check-health", "--skill-dir", &skill_s, "--now", NOW_ISO],
        &[],
    );
    assert_eq!(dup.status.code(), Some(5));
    let dup_doc: Value = serde_json::from_slice(&dup.stdout).unwrap();
    assert_eq!(dup_doc["ok"], false);
    assert_eq!(dup_doc["health"], "unknown");
    assert_eq!(dup_doc["error_code"], "status_malformed");

    // Missing status.json is a successful unknown dashboard unless health is required.
    fs::remove_file(&status_path).unwrap();
    let miss = run_fw(
        &["status", "--json", "--check-health", "--skill-dir", &skill_s, "--now", NOW_ISO],
        &[],
    );
    assert_eq!(miss.status.code(), Some(5));
    let miss_doc: Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert_eq!(miss_doc["ok"], false);
    assert_eq!(miss_doc["error_code"], "status_missing");

    // Invalid --now (missing tz offset) -> exit 2
    let bad_now = run_fw(
        &["status", "--json", "--skill-dir", &skill_s, "--now", "2026-12-04T17:00:00"],
        &[],
    );
    assert_eq!(bad_now.status.code(), Some(2));
}

#[test]
fn status_distinguishes_weekly_only_codex_from_a_missing_reading() {
    let tmp = TempDir::new("status-weekly-only");
    let daemon = tmp.path().join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let mut status = json!({"updated_at": NOW_ISO, "meters": {"codex": {
        "ok": true, "stale": false, "as_of": NOW_ISO, "checked_at": NOW_ISO,
        "five_hour_applicable": false,
        "primary": {"window_min": 10080, "pct": 37, "resets_at": "2026-12-08T05:00:00Z"}
    }}});
    let run = |doc: &Value, mode: &str| {
        fs::write(daemon.join("status.json"), doc.to_string()).unwrap();
        let out = run_fw(
            &["status", mode, "--skill-dir", tmp.path().to_str().unwrap(), "--now", NOW_ISO],
            &[],
        );
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let read = |doc: &Value| {
        serde_json::from_str::<Value>(&run(doc, "--json")).unwrap()["meters"][0].clone()
    };
    let row = read(&status);
    assert_eq!(row["five_hour_applicable"], false);
    assert!(row["five_hour"].is_null());
    assert_eq!(row["week"], 37.0);
    assert!(row["resets_at"].is_string());
    assert!(run(&status, "--compact").contains("Codex 5h=n/a wk=37%"));
    status["meters"]["codex"]["stale"] = json!(true);
    assert!(read(&status).get("five_hour_applicable").is_none());
    status["meters"]["codex"]["stale"] = json!(false);
    status["meters"]["codex"]["five_hour_applicable"] = Value::Null;
    assert!(read(&status).get("five_hour_applicable").is_none());
}

#[test]
fn pace_falls_back_to_fresh_daemon_windows_only_when_balance_is_missing() {
    let tmp = TempDir::new("pace-live");
    let daemon = tmp.path().join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let run = || {
        let out = run_fw(
            &[
                "pace",
                "--json",
                "--skill-dir",
                tmp.path().to_str().unwrap(),
                "--now",
                NOW_ISO,
            ],
            &[],
        );
        serde_json::from_slice::<Value>(&out.stdout).unwrap()
    };
    let mut status = json!({"updated_at": NOW_ISO, "meters": {"gemini": {
        "ok": true, "stale": false, "as_of": NOW_ISO, "checked_at": NOW_ISO,
        "primary": {"pct": 12, "window_min": 300, "resets_at": "2026-12-04T19:30:00Z"}
    }}});
    let path = daemon.join("status.json");
    fs::write(&path, status.to_string()).unwrap();
    assert_eq!(run()["error"], "pace_no_usable_meters");
    status["meters"]["gemini"]["secondary"] = json!({
        "pct": 23, "window_min": 10080, "resets_at": "2026-12-08T05:00:00Z"
    });
    fs::write(&path, status.to_string()).unwrap();
    let doc = run();
    assert_eq!(doc["available"], true, "{doc}");
    assert_eq!(doc["providers"][1]["used_pct"], 23.0);
    assert_eq!(doc["providers"][1]["even_pct"], 49.5);
    assert_eq!(doc["providers"][0]["known"], false);
    status["meters"]["gemini"]["stale"] = json!(true);
    fs::write(&path, status.to_string()).unwrap();
    assert_eq!(run()["error"], "pace_no_usable_meters");
    status["meters"]["gemini"]["stale"] = json!(false);
    status["meters"]["codex"] = status["meters"]["gemini"].clone();
    status["meters"]["claude"] = status["meters"]["gemini"].clone();
    status["meters"]["claude"]["five_hour"] = status["meters"]["gemini"]["primary"].clone();
    status["meters"]["claude"]["seven_day"] = status["meters"]["gemini"]["secondary"].clone();
    fs::write(path, status.to_string()).unwrap();
    assert!(run()["providers"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["known"] == true));
    fs::write(daemon.join("balance_input.json"), "{}").unwrap();
    assert_eq!(run()["error"], "pace_input_malformed");
}

#[test]
fn pace_subcommand_neutral_labels_and_fail_closed() {
    let tmp = TempDir::new("pace");
    let skill = tmp.path().join("skill");
    let daemon = skill.join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    let skill_s = skill.to_string_lossy().to_string();

    // Both input files missing -> fail closed exit 5
    let miss = run_fw(&["pace", "--json", "--skill-dir", &skill_s, "--now", NOW_ISO], &[]);
    assert_eq!(miss.status.code(), Some(5));
    let miss_doc: Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert_eq!(miss_doc["ok"], false);
    assert_eq!(miss_doc["available"], false);
    assert_eq!(miss_doc["error"], "pace_input_missing");

    // Write valid balance_input.json and burn_mode config
    let now_epoch = 1_796_403_600.0; // 2026-12-04T17:00:00Z
    let day = 86_400.0;
    let make_meter = |window: &str, used: f64, provider: &str, left: f64| {
        json!({
            "observed_at": now_epoch - 300.0,
            "usage_percent": used,
            "reset_at": now_epoch + left,
            "window_minutes": if window == "weekly" { 10080.0 } else { 300.0 },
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
        "channel": "local",
        "task_id": "t1",
        "owner": "Owner",
        "written_at": now_epoch - 60.0,
        "max_age_seconds": 1800,
        "candidates": [
            {
                "agent": "slot_a",
                "provider": "anthropic",
                "plan": "pro",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    make_meter("five_hour", 20.0, "anthropic", 3600.0),
                    make_meter("weekly", 40.0, "anthropic", 3.0 * day)
                ]
            },
            {
                "agent": "slot_b",
                "provider": "gemini",
                "plan": "antigravity",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    make_meter("five_hour", 10.0, "gemini", 3600.0),
                    make_meter("weekly", 80.0, "gemini", 5.0 * day)
                ]
            },
            {
                "agent": "slot_c",
                "provider": "openai",
                "plan": "prolite",
                "task_fits": true,
                "model_fits": true,
                "scope_complete": true,
                "meters": [
                    make_meter("weekly", 22.0, "openai", 5.0 * day)
                ]
            }
        ]
    });
    fs::write(daemon.join("balance_input.json"), serde_json::to_vec(&doc).unwrap()).unwrap();
    fs::write(skill.join("config.json"), br#"{"burn_mode":{"openai":true}}"#).unwrap();

    let ok = run_fw(&["pace", "--json", "--skill-dir", &skill_s, "--now", NOW_ISO], &[]);
    assert_eq!(ok.status.code(), Some(0));
    let out_str = String::from_utf8(ok.stdout).unwrap();
    assert_commercial_neutral(&out_str);
    let parsed: Value = serde_json::from_str(&out_str).unwrap();
    assert_eq!(parsed["ok"], true);
    assert_eq!(parsed["available"], true);
    let providers = parsed["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 3);
    assert_eq!(providers[0]["display_name"], "Claude");
    assert_eq!(providers[0]["state"], "under");
    assert_eq!(providers[1]["display_name"], "Gemini");
    assert_eq!(providers[1]["state"], "over");
    assert_eq!(providers[2]["display_name"], "Codex");
    assert_eq!(providers[2]["burn_mode"], true);
    assert!(providers[2]["line"].as_str().unwrap().ends_with("| BURN"));
}

#[test]
fn providers_validation_filtering_and_secret_redaction() {
    let tmp = TempDir::new("providers");
    let cfg_path = tmp.path().join("config.json");
    let cfg_s = cfg_path.to_string_lossy().to_string();

    let valid_cfg = json!({
        "providers_schema_version": 1,
        "providers": {
            "openrouter": {
                "schema_version": 1,
                "display_name": "OpenRouter",
                "auth_mode": "api_key",
                "protocol": "openai",
                "base_url": "https://openrouter.ai/api/v1/",
                "api_key_env": "TEST_FW_OR_KEY",
                "models": ["anthropic/claude-sonnet-4"],
                "caps": { "monthly_usd": 150.0 }
            },
            "local-lm": {
                "display_name": "Local Server",
                "auth_mode": "local",
                "protocol": "openai",
                "base_url": "http://127.0.0.1:8443/v1"
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_vec_pretty(&valid_cfg).unwrap()).unwrap();

    let secret_val = concat!("sk-", "or-v1-supersecretvaluemustneverappear");
    let ok = run_fw(
        &["providers", "--config", &cfg_s, "--provider", "openrouter", "--json"],
        &[("TEST_FW_OR_KEY", secret_val)],
    );
    assert_eq!(ok.status.code(), Some(0));
    let out_str = String::from_utf8(ok.stdout).unwrap();
    assert!(!out_str.contains(secret_val), "env secret value leaked!");
    assert_commercial_neutral(&out_str);
    let doc: Value = serde_json::from_str(&out_str).unwrap();
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["providers"]["openrouter"]["api_key_present"], true);
    assert_eq!(doc["providers"]["openrouter"]["base_url"], "https://openrouter.ai/api/v1");
    assert!(doc["providers"].get("local-lm").is_none());

    // --validate text mode
    let val_text = run_fw(&["providers", "--config", &cfg_s, "--validate"], &[]);
    assert_eq!(val_text.status.code(), Some(0));
    assert!(String::from_utf8(val_text.stdout).unwrap().contains("OK (schema v1; 2 provider(s))"));

    // Secret passed to --provider is scrubbed in error envelope -> exit 2
    let bad_prov_arg = concat!("sk-", "proj-leakedtoken1234");
    let bad_prov = run_fw(
        &["providers", "--config", &cfg_s, "--provider", bad_prov_arg, "--json"],
        &[],
    );
    assert_eq!(bad_prov.status.code(), Some(2));
    let bad_str = String::from_utf8(bad_prov.stdout).unwrap();
    assert!(!bad_str.contains(bad_prov_arg));
    let bad_doc: Value = serde_json::from_str(&bad_str).unwrap();
    assert_eq!(bad_doc["errors"][0]["code"], "provider_not_found");
    assert_eq!(bad_doc["errors"][0]["path"], "providers.<redacted>");

    // Forbidden secret field fails all-or-nothing -> exit 2
    let bad_key = concat!("sk-", "proj-should-fail-closed-123456");
    let forbidden_cfg = json!({
        "providers": {
            "bad": {
                "auth_mode": "api_key",
                "protocol": "openai",
                "api_key": bad_key,
                "api_key_env": "MY_KEY"
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_vec(&forbidden_cfg).unwrap()).unwrap();
    let fail = run_fw(&["providers", "--config", &cfg_s, "--json"], &[]);
    assert_eq!(fail.status.code(), Some(2));
    let fail_str = String::from_utf8(fail.stdout).unwrap();
    assert!(!fail_str.contains(["sk-", "proj-should-fail-closed"].concat().as_str()));
    let fail_doc: Value = serde_json::from_str(&fail_str).unwrap();
    assert_eq!(fail_doc["ok"], false);
    assert!(fail_doc["providers"].as_object().unwrap().is_empty());
    assert_eq!(fail_doc["errors"][0]["code"], "forbidden_secret_field");

    // Conflicting --skill-dir and --config -> exit 2
    let conflict = run_fw(
        &["providers", "--config", &cfg_s, "--skill-dir", &tmp.path().to_string_lossy(), "--json"],
        &[],
    );
    assert_eq!(conflict.status.code(), Some(2));
}

#[test]
fn license_offline_ed25519_verification() {
    let tmp = TempDir::new("license");
    let skill = tmp.path().join("skill");
    fs::create_dir_all(&skill).unwrap();

    let lic_sk = SigningKey::from_bytes(&[11u8; 32]);
    let upd_sk = SigningKey::from_bytes(&[22u8; 32]);
    fs::write(
        skill.join("license_key.pub"),
        format!("{}\n", hex::encode(lic_sk.verifying_key().to_bytes())),
    )
    .unwrap();
    fs::write(
        skill.join("update_key.pub"),
        format!("{}\n", hex::encode(upd_sk.verifying_key().to_bytes())),
    )
    .unwrap();

    let mut payload = Map::new();
    payload.insert("schema".to_owned(), json!(1));
    payload.insert("customer".to_owned(), json!("Example Customer"));
    payload.insert("edition".to_owned(), json!("team"));
    payload.insert("seats".to_owned(), json!(10));
    payload.insert("expiry".to_owned(), json!("2027-06-01T00:00:00Z"));
    let msg = fw_cli::license::signing_bytes_v1(&payload).unwrap();
    let sig = lic_sk.sign(&msg);
    payload.insert("signature".to_owned(), json!(hex::encode(sig.to_bytes())));
    fs::write(skill.join("license.json"), serde_json::to_vec(&Value::Object(payload)).unwrap()).unwrap();

    let skill_s = skill.to_string_lossy().to_string();
    let ok = run_fw(&["license", "--skill-dir", &skill_s, "--now", NOW_ISO, "--json"], &[]);
    assert_eq!(ok.status.code(), Some(0));
    let ok_str = String::from_utf8(ok.stdout).unwrap();
    assert_commercial_neutral(&ok_str);
    let ok_doc: Value = serde_json::from_str(&ok_str).unwrap();
    assert_eq!(ok_doc["ok"], true);
    assert_eq!(ok_doc["valid"], true);
    assert_eq!(ok_doc["mode"], "licensed");
    assert_eq!(ok_doc["edition"], "team");
    assert_eq!(ok_doc["seats"], 10);

    // Expired license -> exit 4
    let exp = run_fw(
        &["license", "--skill-dir", &skill_s, "--now", "2027-06-01T00:00:00Z", "--json"],
        &[],
    );
    assert_eq!(exp.status.code(), Some(4));
    let exp_doc: Value = serde_json::from_slice(&exp.stdout).unwrap();
    assert_eq!(exp_doc["valid"], false);
    assert_eq!(exp_doc["mode"], "read_only_grace");
    assert_eq!(exp_doc["reason"], "license_expired");

    // Missing license -> exit 4
    fs::remove_file(skill.join("license.json")).unwrap();
    let miss = run_fw(&["license", "--skill-dir", &skill_s, "--now", NOW_ISO, "--json"], &[]);
    assert_eq!(miss.status.code(), Some(4));
    let miss_doc: Value = serde_json::from_slice(&miss.stdout).unwrap();
    assert_eq!(miss_doc["reason"], "license_missing");
}

#[test]
fn diagnostics_inspect_and_redacted_deterministic_zip_export() {
    let tmp = TempDir::new("diagnostics");
    let skill = tmp.path().join("skill");
    write_healthy_status_fixture(&skill);
    fs::write(skill.join("VERSION"), "0.1.0\n").unwrap();
    let cfg_key = concat!("sk-", "ant-api03-configsecret999999");
    fs::write(
        skill.join("config.json"),
        serde_json::to_vec_pretty(&json!({
            "api_key": cfg_key,
            "owner_email": "ops@example.com",
            "session_id": "sess_abcdef123456",
            "home_dir": r"C:\Users\example\workspace",
            "safe_setting": true
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        skill.join("daemon").join("events.jsonl"),
        concat!(
            "{\"at\":\"2026-12-04T16:59:00Z\",\"msg\":\"Bearer super_secret_token_abcdef123456\"}\n",
            concat!("raw line with /home/example-user/file and -----BEGIN ", "PRIVATE KEY----- SECRETKEYDATA -----END ", "PRIVATE KEY-----\n")
        ),
    )
    .unwrap();

    let skill_s = skill.to_string_lossy().to_string();

    // Read-only summary (no --export)
    let summary = run_fw(&["diagnostics", "--skill-dir", &skill_s, "--now", NOW_ISO, "--json"], &[]);
    assert_eq!(summary.status.code(), Some(0));
    let sum_str = String::from_utf8(summary.stdout).unwrap();
    assert_commercial_neutral(&sum_str);
    let sum_doc: Value = serde_json::from_str(&sum_str).unwrap();
    assert_eq!(sum_doc["ok"], true);
    assert_eq!(sum_doc["exported"], false);
    assert_eq!(sum_doc["telemetry"], "disabled");
    assert_eq!(sum_doc["read_only"], true);

    // Deterministic export to two zip files
    let zip1 = tmp.path().join("bundle1.zip");
    let zip2 = tmp.path().join("bundle2.zip");
    let exp1 = run_fw(
        &[
            "diagnostics",
            "--skill-dir",
            &skill_s,
            "--export",
            &zip1.to_string_lossy(),
            "--now",
            NOW_ISO,
            "--json",
        ],
        &[],
    );
    assert_eq!(exp1.status.code(), Some(0));
    let exp2 = run_fw(
        &[
            "diagnostics",
            "--skill-dir",
            &skill_s,
            "--export",
            &zip2.to_string_lossy(),
            "--now",
            NOW_ISO,
            "--json",
        ],
        &[],
    );
    assert_eq!(exp2.status.code(), Some(0));

    let doc1: Value = serde_json::from_slice(&exp1.stdout).unwrap();
    let doc2: Value = serde_json::from_slice(&exp2.stdout).unwrap();
    assert_eq!(doc1["ok"], true);
    assert_eq!(doc1["exported"], true);
    assert_eq!(doc1["sha256"], doc2["sha256"]);

    // Inspect ZIP contents for thorough redaction
    let bytes = fs::read(&zip1).unwrap();
    let entries = read_zip_entries(&bytes);
    assert!(entries.contains_key("manifest.json"));
    assert!(entries.contains_key("metadata.json"));
    assert!(entries.contains_key("files/config.json"));
    assert!(entries.contains_key("files/daemon/status.json"));
    assert!(entries.contains_key("files/daemon/events.jsonl"));
    assert!(entries.contains_key("files/VERSION"));

    for (name, content) in &entries {
        let text = String::from_utf8_lossy(content);
        assert!(!text.contains(["sk-", "ant-api03"].concat().as_str()), "secret leaked in {name}");
        assert!(!text.contains("ops@example.com"), "email leaked in {name}");
        assert!(!text.contains("sess_abcdef123456"), "session id leaked in {name}");
        assert!(!text.contains("super_secret_token"), "bearer token leaked in {name}");
        assert!(!text.contains("SECRETKEYDATA"), "PEM key leaked in {name}");
        assert!(!text.contains(r"C:\Users\example"), "Windows path leaked in {name}");
        assert!(!text.contains("/home/example-user"), "Unix path leaked in {name}");
        assert_commercial_neutral(&text);
    }

    // Export inside skill_dir is refused (fail closed, exit 4)
    let inside = skill.join("unsafe.zip");
    let refused = run_fw(
        &[
            "diagnostics",
            "--skill-dir",
            &skill_s,
            "--export",
            &inside.to_string_lossy(),
            "--json",
        ],
        &[],
    );
    assert_eq!(refused.status.code(), Some(4));
    assert!(!inside.exists());
    let ref_doc: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(ref_doc["ok"], false);
}

#[test]
fn help_outputs_are_commercial_neutral() {
    for args in [
        vec!["--help"],
        vec!["status", "--help"],
        vec!["pace", "--help"],
        vec!["providers", "--help"],
        vec!["license", "--help"],
        vec!["diagnostics", "--help"],
        vec!["version", "--help"],
    ] {
        let out = run_fw(&args, &[]);
        assert_eq!(out.status.code(), Some(0), "failed for {args:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert_commercial_neutral(&stdout);
    }
}
