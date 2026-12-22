//! Integration tests for `fleet-watch doctor [--plan]`.

use std::fs;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";
const FRESH: &str = "2026-12-04T16:59:30+00:00";
const STALE: &str = "2026-12-04T16:00:00+00:00";
const KEY_ENV: &str = "FW_DOCTOR_TEST_API_KEY";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn secret_value() -> String {
    // Built at runtime so the literal never sits in source as a scannable key.
    ["sk", "-ant-", "api03-", "doctorLeakCanary0123456789abcdef"].concat()
}

struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn empty() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("fw-cli-doctor-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("skill").join("daemon")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        Self { root }
    }

    /// Valid config, fresh snapshot, all three native binaries present.
    fn healthy() -> Self {
        let f = Self::empty();
        f.write_config(&json!({
            "integrations": {"t3": {"enabled": false}},
            "service": {"mode": "auto"},
            "providers": {
                "openrouter": {
                    "auth_mode": "api_key",
                    "protocol": "openai",
                    "base_url": "https://openrouter.ai/api/v1/",
                    "api_key_env": KEY_ENV,
                    "models": ["anthropic/claude-sonnet-4"]
                },
                "local-lm": {
                    "auth_mode": "local",
                    "protocol": "openai",
                    "base_url": "http://127.0.0.1:1234/v1"
                }
            }
        }));
        f.write_status(Some(FRESH), Some(FRESH));
        for name in ["fw-daemon", "fw-hook-shim", "fw-mcp"] {
            f.install_bin(name);
        }
        f
    }

    fn skill(&self) -> PathBuf {
        self.root.join("skill")
    }

    fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }

    fn write_config(&self, value: &Value) {
        self.write_config_raw(&serde_json::to_string_pretty(value).unwrap());
    }

    fn write_config_raw(&self, raw: &str) {
        fs::write(self.skill().join("config.json"), raw).unwrap();
    }

    fn write_status(&self, updated_at: Option<&str>, snapshot_at: Option<&str>) {
        let mut body = json!({"level": "OK", "meters": {}});
        if let Some(u) = updated_at {
            body["updated_at"] = json!(u);
        }
        if let Some(s) = snapshot_at {
            body["snapshot_at"] = json!(s);
        }
        fs::write(
            self.skill().join("daemon").join("status.json"),
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
    }

    fn write_status_raw(&self, raw: &str) {
        fs::write(self.skill().join("daemon").join("status.json"), raw).unwrap();
    }

    fn write_install_record(&self, value: &Value) {
        self.write_install_record_raw(&serde_json::to_string_pretty(value).unwrap());
    }

    fn write_install_record_raw(&self, raw: &str) {
        fs::write(self.skill().join("daemon").join("install.json"), raw).unwrap();
    }

    fn write_local_api(&self, value: &Value) {
        self.write_local_api_raw(&serde_json::to_string_pretty(value).unwrap());
    }

    fn write_local_api_raw(&self, raw: &str) {
        fs::write(self.skill().join("daemon").join("local-api.json"), raw).unwrap();
    }

    fn install_bin(&self, name: &str) {
        let path = self.bin_dir().join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        fs::write(&path, b"stub").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn base_args(&self) -> Vec<String> {
        vec![
            "doctor".into(),
            "--skill-dir".into(),
            self.skill().to_string_lossy().into_owned(),
            "--bin-dir".into(),
            self.bin_dir().to_string_lossy().into_owned(),
            "--now".into(),
            NOW_ISO.into(),
        ]
    }

    fn run(&self, extra: &[&str], key: Option<&str>) -> Output {
        let mut cmd = Command::new(BIN);
        cmd.args(self.base_args()).args(extra);
        cmd.env("FW_DOCTOR_HOST_HOME", self.root.join("isolated-home"));
        cmd.env_remove("FW_COMPACT_CLI");
        match key {
            Some(v) => cmd.env(KEY_ENV, v),
            None => cmd.env_remove(KEY_ENV),
        };
        cmd.output().unwrap()
    }

    fn json(&self, extra: &[&str], key: Option<&str>) -> (i32, Value, String) {
        let mut args = vec!["--json"];
        args.extend_from_slice(extra);
        let out = self.run(&args, key);
        let stdout = String::from_utf8(out.stdout).unwrap();
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
        (out.status.code().unwrap(), doc, stdout)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn check<'a>(doc: &'a Value, component: &str) -> &'a Value {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["component"] == component)
        .unwrap_or_else(|| panic!("no {component} check in {doc}"))
}

fn binary_check<'a>(doc: &'a Value, label: &str) -> &'a Value {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["component"] == "binary" && c["details"]["binary"] == label)
        .unwrap_or_else(|| panic!("no binary {label} in {doc}"))
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn assert_no_private_paths(stdout: &str, fx: &Fixture) {
    let root = fx.root.to_string_lossy();
    assert!(!stdout.contains(root.as_ref()), "path leaked: {stdout}");
    let escaped = root.replace('\\', "\\\\");
    assert!(!stdout.contains(&escaped), "path leaked: {stdout}");
}

#[test]
fn gemini_only_readiness_and_missing_cli_hint() {
    let fx = Fixture::healthy();
    let path = fx.skill().join("daemon/status.json");
    fs::write(
        &path,
        json!({"updated_at": FRESH, "snapshot_at": FRESH,
        "meters": {"gemini": {"ok": true, "as_of": FRESH}}})
        .to_string(),
    )
    .unwrap();
    let (code, doc, stdout) = fx.json(&[], Some(&secret_value()));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["outcome"], "ready");
    fs::write(
        path,
        json!({"updated_at": FRESH,
        "gemini_meter": {"reason": "cli_unavailable"}})
        .to_string(),
    )
    .unwrap();
    let (_, doc, _) = fx.json(&[], Some(&secret_value()));
    let daemon = check(&doc, "daemon");
    assert_eq!(daemon["state"], "blocked");
    assert!(daemon["fix"]["instruction"]
        .as_str()
        .unwrap()
        .contains("AGY_BIN"));
}

#[test]
fn healthy_fixture_is_ready() {
    let fx = Fixture::healthy();
    let secret = secret_value();
    let (code, doc, stdout) = fx.json(&[], Some(&secret));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["schema"], "fleet-watch.doctor/1");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["outcome"], "ready");
    assert_eq!(doc["mode"], "standalone");
    assert_eq!(doc["checked_at"], NOW_ISO);
    assert_eq!(check(&doc, "config")["reason"], "config_valid");
    assert_eq!(check(&doc, "providers")["reason"], "provider_auth_present");
    let daemon = check(&doc, "daemon");
    assert_eq!(daemon["state"], "ok");
    assert_eq!(daemon["details"]["snapshot_age_s"].as_f64(), Some(30.0));
    assert_eq!(daemon["details"]["heartbeat"], "running");
    assert_eq!(daemon["details"]["heartbeat_age_s"].as_f64(), Some(30.0));
    for label in ["fw-daemon", "fw-hooks", "fw-mcp"] {
        let b = binary_check(&doc, label);
        assert_eq!(b["state"], "ok", "{label}");
        assert_eq!(b["details"]["source"], "bin_dir");
    }
    assert_eq!(check(&doc, "state_dir")["reason"], "state_dir_writable");
    assert!(!stdout.contains(&secret));
    assert_no_private_paths(&stdout, &fx);
    // The writability probe leaves nothing behind.
    assert_eq!(dir_entries(&fx.skill().join("daemon")), vec!["status.json"]);
}

#[test]
fn healthy_text_output() {
    let fx = Fixture::healthy();
    let out = fx.run(&[], Some("x"));
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("doctor: ready\n"), "{text}");
    assert!(text.contains("[ok] daemon: ok"), "{text}");
    assert!(out.stderr.is_empty());
}

#[test]
fn missing_api_key_env_is_degraded_not_blocking() {
    let fx = Fixture::healthy();
    let (code, doc, _) = fx.json(&[], None);
    assert_eq!(code, 0);
    assert_eq!(doc["outcome"], "degraded");
    let p = check(&doc, "providers");
    assert_eq!(p["state"], "warn");
    assert_eq!(p["reason"], "provider_auth_missing");
    let rows = p["details"]["providers"].as_array().unwrap();
    let or = rows.iter().find(|r| r["id"] == "openrouter").unwrap();
    assert_eq!(or["auth"], "missing");
    assert_eq!(or["auth_env_var"], KEY_ENV);
    let local = rows.iter().find(|r| r["id"] == "local-lm").unwrap();
    assert_eq!(local["auth"], "not_required");
}

#[test]
fn missing_default_config_uses_defaults() {
    let fx = Fixture::healthy();
    fs::remove_file(fx.skill().join("config.json")).unwrap();
    let (code, doc, _) = fx.json(&[], None);
    assert_eq!(code, 0);
    assert_eq!(doc["outcome"], "degraded");
    let c = check(&doc, "config");
    assert_eq!(c["state"], "warn");
    assert_eq!(c["reason"], "config_missing_defaults_apply");
    assert_eq!(c["blocking"], false);
    assert_eq!(check(&doc, "providers")["reason"], "no_providers_configured");
    assert_eq!(doc["mode"], "standalone");
}

#[test]
fn missing_explicit_config_blocks() {
    let fx = Fixture::healthy();
    let missing = fx.root.join("nope.json");
    let (code, doc, stdout) = fx.json(&["--config", missing.to_str().unwrap()], None);
    assert_eq!(code, 1);
    assert_eq!(doc["outcome"], "blocked");
    assert_eq!(check(&doc, "config")["reason"], "config_missing");
    assert_eq!(check(&doc, "providers")["state"], "unknown");
    assert!(doc["mode"].is_null());
    assert_no_private_paths(&stdout, &fx);
}

#[test]
fn missing_skill_dir_blocks() {
    let fx = Fixture::empty();
    let gone = fx.root.join("does-not-exist");
    let out = Command::new(BIN)
        .args(["doctor", "--json", "--now", NOW_ISO, "--skill-dir", gone.to_str().unwrap()])
        .args(["--bin-dir", fx.bin_dir().to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(check(&doc, "skill_dir")["reason"], "skill_dir_missing");
    assert_eq!(check(&doc, "state_dir")["state"], "blocked");
    assert!(!gone.exists(), "doctor must not create the skill dir");
}

#[test]
fn invalid_json_config_blocks() {
    for raw in ["{not json", "[]", r#"{"interval_s": 1, "interval_s": 2}"#, ""] {
        let fx = Fixture::healthy();
        fx.write_config_raw(raw);
        let (code, doc, _) = fx.json(&[], None);
        assert_eq!(code, 1, "{raw:?}");
        assert_eq!(doc["ok"], false);
        let c = check(&doc, "config");
        assert_eq!(c["state"], "blocked", "{raw:?}");
        assert_eq!(c["reason"], "config_invalid_json", "{raw:?}");
    }
}

#[test]
fn schema_invalid_config_blocks() {
    let fx = Fixture::healthy();
    fx.write_config(&json!({"integrations": {"t3": {"enabled": "yes"}}, "service": {"mode": "always"}}));
    let (code, doc, _) = fx.json(&[], None);
    assert_eq!(code, 1);
    let c = check(&doc, "config");
    assert_eq!(c["reason"], "config_schema_invalid");
    let errors: Vec<&str> = c["details"]["errors"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(errors, vec!["integrations_t3_enabled_not_bool", "service_mode_invalid"]);
}

#[test]
fn t3_mode_reported() {
    let fx = Fixture::healthy();
    fx.write_config(&json!({"integrations": {"t3": {"enabled": true}}}));
    let (_, doc, _) = fx.json(&[], None);
    assert_eq!(doc["mode"], "t3_integrated");
}

#[test]
fn stale_snapshot_blocks_even_with_fresh_heartbeat() {
    let fx = Fixture::healthy();
    fx.write_status(Some(FRESH), Some(STALE));
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    let d = check(&doc, "daemon");
    assert_eq!(d["reason"], "snapshot_stale");
    assert_eq!(d["details"]["heartbeat"], "running");
    assert_eq!(d["details"]["snapshot_age_s"].as_f64(), Some(3600.0));
    // A wider window accepts the same snapshot.
    let (code, doc, _) = fx.json(&["--max-snapshot-age", "7200"], Some("x"));
    assert_eq!(code, 0);
    assert_eq!(check(&doc, "daemon")["reason"], "ok");
}

#[test]
fn missing_snapshot_is_unknown_not_zero() {
    let fx = Fixture::healthy();
    fs::remove_file(fx.skill().join("daemon").join("status.json")).unwrap();
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    let d = check(&doc, "daemon");
    assert_eq!(d["reason"], "status_missing_or_unreadable");
    assert_eq!(d["details"]["heartbeat"], "unknown");
    assert!(d["details"]["snapshot_age_s"].is_null(), "{d}");
    assert!(d["details"]["heartbeat_age_s"].is_null(), "{d}");
    assert!(d["details"]["snapshot_at"].is_null());

    // snapshot_at absent with a live heartbeat: never falls back to updated_at.
    fx.write_status(Some(FRESH), None);
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    let d = check(&doc, "daemon");
    assert_eq!(d["reason"], "snapshot_at_missing");
    assert!(d["details"]["snapshot_age_s"].is_null());
    assert_eq!(d["details"]["heartbeat_age_s"].as_f64(), Some(30.0));
}

#[test]
fn missing_binaries() {
    let fx = Fixture::healthy();
    for name in ["fw-daemon", "fw-hook-shim", "fw-mcp"] {
        fs::remove_file(fx.bin_dir().join(format!("{name}{}", std::env::consts::EXE_SUFFIX))).unwrap();
    }
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    assert_eq!(binary_check(&doc, "fw-daemon")["reason"], "fw-daemon_missing");
    assert_eq!(binary_check(&doc, "fw-hooks")["state"], "warn");
    assert_eq!(binary_check(&doc, "fw-mcp")["state"], "warn");

    // Optional binaries become blocking once install.json records the Rust engine.
    fx.install_bin("fw-daemon");
    fs::write(
        fx.skill().join("daemon").join("install.json"),
        r#"{"hooks_engine": "rust", "rust_hook_bin": null, "mcp_engine": "python"}"#,
    )
    .unwrap();
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    assert_eq!(binary_check(&doc, "fw-hooks")["reason"], "fw-hooks_missing");
    assert_eq!(binary_check(&doc, "fw-mcp")["state"], "warn");
    fx.install_bin("fw-hooks");
    let (code, _, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 0, "{stdout}");
}

#[test]
fn secrets_are_redacted_in_json() {
    let fx = Fixture::healthy();
    let secret = secret_value();
    // Raw key in a forbidden provider field, an env-var name slot and an unrelated key.
    fx.write_config(&json!({
        "ntfy_topic": secret,
        "providers": {
            "leaky": {
                "auth_mode": "api_key",
                "protocol": "openai",
                "api_key_env": secret,
                "api_key": secret
            }
        }
    }));
    let (code, doc, stdout) = fx.json(&[], Some(&secret));
    assert_eq!(code, 1);
    let p = check(&doc, "providers");
    assert_eq!(p["reason"], "provider_registry_invalid");
    assert!(!p["details"]["errors"].as_array().unwrap().is_empty());
    assert!(!stdout.contains(&secret), "secret leaked: {stdout}");
    assert!(!stdout.contains("doctorLeakCanary"), "secret fragment leaked: {stdout}");
    assert_no_private_paths(&stdout, &fx);

    // Plan output carries no secret either.
    let (_, _, plan_stdout) = fx.json(&["--plan"], Some(&secret));
    assert!(!plan_stdout.contains("doctorLeakCanary"), "{plan_stdout}");

    // A provider id that is itself a secret is masked in the valid path too.
    fx.write_config(&json!({"providers": {"p": {"auth_mode": "local", "protocol": "openai",
        "base_url": "http://127.0.0.1:1/v1", "display_name": secret}}}));
    let (_, _, stdout) = fx.json(&[], Some(&secret));
    assert!(!stdout.contains("doctorLeakCanary"), "{stdout}");
}

#[test]
fn plan_default_is_base_only_and_readonly() {
    let fx = Fixture::healthy();
    let before = dir_entries(&fx.skill().join("daemon"));
    let (code, doc, stdout) = fx.json(&["--plan"], Some("x"));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["schema"], "fleet-watch.setup-plan/1");
    assert_eq!(doc["state"], "preview_only");
    assert_eq!(doc["mutates"], false);
    assert_eq!(doc["requires_confirmation"], true);
    assert_eq!(doc["selected"], json!(["saved_reader"]));
    assert_eq!(
        doc["available"],
        json!(["watcher", "statusline", "advisory_hooks", "collaboration", "mcp"])
    );
    assert_eq!(doc["doctor_outcome"], "ready");
    let ids: Vec<&str> = doc["steps"].as_array().unwrap().iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, vec!["config", "provider:local-lm", "provider:openrouter", "saved_reader"]);
    assert_eq!(doc["input_hash"].as_str().unwrap().len(), 64);
    assert_no_private_paths(&stdout, &fx);
    // --plan never probes or writes.
    assert_eq!(dir_entries(&fx.skill().join("daemon")), before);
}

#[test]
fn plan_is_deterministic_and_selection_sensitive() {
    let fx = Fixture::healthy();
    let (_, a, _) = fx.json(&["--plan", "--select", "mcp,watcher"], Some("x"));
    let (_, b, _) = fx.json(&["--plan", "--select", "watcher,mcp"], Some("x"));
    assert_eq!(a, b);
    assert_eq!(a["selected"], json!(["saved_reader", "watcher", "mcp"]));
    let (_, c, _) = fx.json(&["--plan"], Some("x"));
    assert_ne!(a["input_hash"], c["input_hash"]);
    let steps = a["steps"].as_array().unwrap();
    let watcher = steps.iter().find(|s| s["id"] == "watcher").unwrap();
    assert_eq!(watcher["action"], "none");
    assert_eq!(watcher["reason"], "daemon_snapshot_fresh");
    let mcp = steps.iter().find(|s| s["id"] == "mcp").unwrap();
    assert_eq!(mcp["action"], "register_mcp_server");
    assert_eq!(mcp["requires_confirmation"], true);
}

#[test]
fn plan_lists_fix_steps_for_gaps() {
    let fx = Fixture::healthy();
    fs::remove_file(fx.bin_dir().join(format!("fw-mcp{}", std::env::consts::EXE_SUFFIX))).unwrap();
    fx.write_status(Some(STALE), Some(STALE));
    let (code, doc, _) = fx.json(&["--plan", "--select", "watcher,mcp"], None);
    assert_eq!(code, 0);
    assert_eq!(doc["doctor_outcome"], "blocked");
    let steps = doc["steps"].as_array().unwrap();
    let by_id = |id: &str| steps.iter().find(|s| s["id"] == id).unwrap_or_else(|| panic!("{id}: {doc}"));
    assert_eq!(by_id("provider:openrouter")["action"], "set_auth_env_var");
    assert_eq!(by_id("provider:openrouter")["auth_env_var"], KEY_ENV);
    assert_eq!(by_id("watcher")["action"], "register_daemon_service");
    assert_eq!(by_id("install:fw-mcp")["action"], "install_native_binary");
    assert!(!doc["available"].as_array().unwrap().contains(&json!("mcp")));
}

#[test]
fn plan_blocked_on_invalid_config() {
    let fx = Fixture::healthy();
    fx.write_config_raw("{broken");
    let (code, doc, _) = fx.json(&["--plan"], None);
    assert_eq!(code, 1);
    assert_eq!(doc["state"], "blocked");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["mutates"], false);
    assert_eq!(doc["steps"][0]["action"], "repair_config");
}

#[test]
fn plan_text_output() {
    let fx = Fixture::healthy();
    let out = fx.run(&["--plan"], Some("x"));
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("setup plan (preview_only, nothing changed): selected saved_reader\n"), "{text}");
    assert!(text.contains("input_hash "));
}

#[test]
fn invalid_arguments_exit_2() {
    let fx = Fixture::healthy();
    for extra in [
        vec!["--bogus"],
        vec!["--select", "watcher"],
        vec!["--plan", "--select", "gui"],
        vec!["--max-snapshot-age", "0"],
        vec!["--now", "yesterday"],
        vec!["--skill-dir"],
    ] {
        let mut args = vec!["--json"];
        args.extend(extra.iter().copied());
        let out = fx.run(&args, None);
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["error"]["code"], "invalid_arguments");
    }
}

#[test]
fn help_lists_doctor() {
    let out = Command::new(BIN).arg("--help").output().unwrap();
    assert!(String::from_utf8(out.stdout).unwrap().contains("doctor"));
    let out = Command::new(BIN).args(["doctor", "--help"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("--plan") && text.contains("--bin-dir"), "{text}");
}

#[test]
fn capability_saved_status_ready_and_registered_mcp_missing_blocks() {
    let fx = Fixture::healthy();
    fx.write_install_record(&json!({"mcp_engine": "rust", "rust_mcp_bin": null}));
    fs::remove_file(fx.bin_dir().join(format!("fw-mcp{}", std::env::consts::EXE_SUFFIX))).unwrap();

    let (code, doc, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 1, "{stdout}");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["outcome"], "blocked");
    assert_eq!(doc["capabilities"]["saved_status"]["state"], "ready");
    assert_eq!(doc["capabilities"]["saved_status"]["reason"], "ok");
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "blocked");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "fw-mcp_missing");
    assert_no_private_paths(&stdout, &fx);

    let out = fx.run(&[], Some("x"));
    assert_eq!(out.status.code(), Some(1));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains("capabilities:\n"), "{text}");
    assert!(text.contains("  [ready] saved_status: ok\n"), "{text}");
    assert!(text.contains("  [blocked] native_mcp: fw-mcp_missing"), "{text}");
}

#[test]
fn capability_corrupt_saved_snapshot_blocks_saved_status() {
    for raw in ["{not valid json", "[]", r#"{"snapshot_at": "a", "snapshot_at": "b"}"#, ""] {
        let fx = Fixture::healthy();
        fx.write_install_record(&json!({"mcp_engine": "rust"}));
        fx.write_status_raw(raw);

        let (code, doc, stdout) = fx.json(&[], Some("x"));
        assert_eq!(code, 1, "{raw:?}: {stdout}");
        assert_eq!(doc["capabilities"]["saved_status"]["state"], "blocked", "{raw:?}");
        assert_eq!(doc["capabilities"]["saved_status"]["reason"], "status_invalid_json", "{raw:?}");
        // native_mcp depends only on its own prerequisites, so it stays ready.
        assert_eq!(doc["capabilities"]["native_mcp"]["state"], "ready", "{raw:?}");
        assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "ok", "{raw:?}");
        assert_no_private_paths(&stdout, &fx);
    }
}

#[test]
fn capability_unknown_mcp_registration_reports_unknown() {
    // Missing install.json -> unknown, never coerced to ready.
    let fx = Fixture::healthy();
    let (code, doc, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["outcome"], "ready");
    assert_eq!(doc["capabilities"]["saved_status"]["state"], "ready");
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "unknown");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "install_record_missing");
    assert_no_private_paths(&stdout, &fx);

    // install.json without mcp_engine key.
    fx.write_install_record(&json!({"hooks_engine": "rust"}));
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 0);
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "unknown");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "mcp_registration_missing");

    // install.json with unrecognized mcp_engine value.
    fx.write_install_record(&json!({"mcp_engine": "experimental"}));
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 0);
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "unknown");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "mcp_registration_unknown");

    // Corrupt install.json.
    fx.write_install_record_raw("{corrupt");
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 0);
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "unknown");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "install_record_invalid_json");

    // Explicit non-rust mcp_engine -> blocked, not unknown.
    fx.write_install_record(&json!({"mcp_engine": "python"}));
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 0);
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "blocked");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "mcp_engine_not_rust");
}

#[test]
fn capability_fully_ready_control() {
    let fx = Fixture::healthy();
    fx.write_install_record(&json!({"mcp_engine": "rust"}));

    let (code, doc, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["outcome"], "ready");
    assert_eq!(doc["capabilities"]["saved_status"]["state"], "ready");
    assert_eq!(doc["capabilities"]["saved_status"]["reason"], "ok");
    assert_eq!(doc["capabilities"]["native_mcp"]["state"], "ready");
    assert_eq!(doc["capabilities"]["native_mcp"]["reason"], "ok");
    assert_no_private_paths(&stdout, &fx);

    let out = fx.run(&[], Some("x"));
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.starts_with("doctor: ready\n"), "{text}");
    assert!(text.contains("capabilities:\n"), "{text}");
    assert!(text.contains("  [ready] saved_status: ok\n"), "{text}");
    assert!(text.contains("  [ready] native_mcp: ok"), "{text}");
    assert!(out.stderr.is_empty());
}

fn spawn_one_shot_health_server(status_line: &str, body: &str) -> (u16, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 256];
            while !req_buf.windows(4).any(|w| w == b"\r\n\r\n") && req_buf.len() < 4096 {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req_buf.extend_from_slice(&chunk[..n]),
                }
            }
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });
    (port, handle)
}

fn closed_loopback_port() -> u16 {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

#[test]
fn local_api_healthy_live_daemon_is_ready_and_redacts_token() {
    let fx = Fixture::healthy();
    let body = r#"{"schema_version":1,"ok":true,"service":"fw-daemon","version":"0.1.0"}"#;
    let (http_port, handle) = spawn_one_shot_health_server("200 OK", body);
    let token_canary = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4";
    let instance_canary = "0123456789abcdef0123456789abcdef";
    fx.write_local_api(&json!({
        "port": 41234,
        "http_port": http_port,
        "token": token_canary,
        "instance": instance_canary,
    }));

    let (code, doc, stdout) = fx.json(&[], Some("x"));
    handle.join().unwrap();

    assert_eq!(code, 0, "{stdout}");
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["outcome"], "ready");
    assert_eq!(doc["summary"]["fail"], 0);
    assert_eq!(doc["summary"]["warn"], 0);
    assert_eq!(doc["summary"]["unknown"], 0);
    assert!(doc["summary"]["pass"].as_u64().unwrap() >= 8);
    let api = check(&doc, "local_api");
    assert_eq!(api["state"], "ok");
    assert_eq!(api["reason"], "local_api_healthy");
    assert_eq!(api["details"]["present"], true);
    assert_eq!(api["details"]["http_configured"], true);
    assert_eq!(api["details"]["health_reachable"], true);
    assert_eq!(api["details"]["http_status"], 200);
    assert_eq!(api["details"]["service"], "fw-daemon");
    assert_eq!(api["details"]["version"], "0.1.0");
    assert!(!stdout.contains(token_canary), "bearer token leaked: {stdout}");
    assert!(!stdout.contains(instance_canary), "instance id leaked: {stdout}");
    assert_no_private_paths(&stdout, &fx);
}

#[test]
fn local_api_unreachable_daemon_blocks() {
    let fx = Fixture::healthy();
    let dead_port = closed_loopback_port();
    fx.write_local_api(&json!({
        "port": 41234,
        "http_port": dead_port,
        "token": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
        "instance": "0123456789abcdef0123456789abcdef",
    }));

    let (code, doc, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 1, "{stdout}");
    assert_eq!(doc["ok"], false);
    assert_eq!(doc["outcome"], "blocked");
    assert_eq!(doc["summary"]["fail"], 1);
    let api = check(&doc, "local_api");
    assert_eq!(api["state"], "blocked");
    assert_eq!(api["reason"], "local_api_unreachable");
    assert_eq!(api["blocking"], true);
    assert_eq!(api["details"]["health_reachable"], false);
    assert!(api["details"]["http_status"].is_null());
    assert_no_private_paths(&stdout, &fx);
}

#[test]
fn local_api_unhealthy_status_and_invalid_body_block() {
    let fx = Fixture::healthy();
    let (port_503, h1) = spawn_one_shot_health_server("503 Service Unavailable", r#"{"ok":false}"#);
    fx.write_local_api(&json!({
        "port": 41234,
        "http_port": port_503,
        "token": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
        "instance": "0123456789abcdef0123456789abcdef",
    }));
    let (code, doc, stdout) = fx.json(&[], Some("x"));
    h1.join().unwrap();
    assert_eq!(code, 1, "{stdout}");
    let api = check(&doc, "local_api");
    assert_eq!(api["reason"], "local_api_unhealthy_status");
    assert_eq!(api["details"]["http_status"], 503);

    let (port_bad, h2) = spawn_one_shot_health_server(
        "200 OK",
        r#"{"schema_version":1,"ok":true,"service":"other-service"}"#,
    );
    fx.write_local_api(&json!({
        "port": 41234,
        "http_port": port_bad,
        "token": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
        "instance": "0123456789abcdef0123456789abcdef",
    }));
    let (code, doc, stdout) = fx.json(&[], Some("x"));
    h2.join().unwrap();
    assert_eq!(code, 1, "{stdout}");
    let api = check(&doc, "local_api");
    assert_eq!(api["reason"], "local_api_invalid_health_response");
    assert_eq!(api["details"]["http_status"], 200);
}

#[test]
fn local_api_corrupt_or_invalid_schema_blocks_and_line_only_is_ok() {
    let fx = Fixture::healthy();
    fx.write_local_api_raw("{not json");
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    assert_eq!(check(&doc, "local_api")["reason"], "local_api_invalid_json");

    fx.write_local_api(&json!({"port": 0, "token": "short", "instance": "bad"}));
    let (code, doc, _) = fx.json(&[], Some("x"));
    assert_eq!(code, 1);
    assert_eq!(check(&doc, "local_api")["reason"], "local_api_invalid_schema");

    // Valid line-only local-api.json (no http_port) is ok without probing HTTP.
    fx.write_local_api(&json!({
        "port": 41234,
        "token": "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4",
        "instance": "0123456789abcdef0123456789abcdef",
    }));
    let (code, doc, stdout) = fx.json(&[], Some("x"));
    assert_eq!(code, 0, "{stdout}");
    assert_eq!(check(&doc, "local_api")["reason"], "local_api_http_disabled");
    assert_eq!(check(&doc, "local_api")["details"]["http_configured"], false);
}

/// Runs `doctor` with no `--skill-dir`, an empty working directory and a controlled
/// environment, so only the shared default can find the data folder.
fn doctor_default_dir(fx: &Fixture, envs: &[(&str, &Path)]) -> Value {
    let cwd = fx.root.join("elsewhere");
    fs::create_dir_all(&cwd).unwrap();
    let mut cmd = Command::new(BIN);
    cmd.current_dir(&cwd)
        .args(["doctor", "--json", "--now", NOW_ISO])
        .args(["--bin-dir", fx.bin_dir().to_str().unwrap()])
        .env_remove("FW_SKILL_DIR")
        .env_remove("FLEET_WATCH_SKILL_DIR")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env("HOME", fx.root.join("no-home"))
        .env("USERPROFILE", fx.root.join("no-home"));
    for (key, value) in envs {
        cmd.env(key, value);
    }
    let out = cmd.output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

#[test]
fn default_skill_dir_is_the_claude_usage_ledger_folder_fw_daemon_writes() {
    let fx = Fixture::empty();
    let config_root = fx.root.join("claude-config");
    // The folder `fw-daemon --run` uses by default: <config>/skills/usage-ledger/daemon.
    fs::create_dir_all(config_root.join("skills").join("usage-ledger").join("daemon")).unwrap();
    let doc = doctor_default_dir(&fx, &[("CLAUDE_CONFIG_DIR", &config_root)]);
    assert_eq!(check(&doc, "skill_dir")["state"], "ok", "{doc}");
    assert_eq!(check(&doc, "state_dir")["state"], "ok", "{doc}");
}

#[test]
fn default_skill_dir_honors_both_environment_overrides() {
    for var in ["FW_SKILL_DIR", "FLEET_WATCH_SKILL_DIR"] {
        let fx = Fixture::empty();
        let skill = fx.root.join("skill");
        let doc = doctor_default_dir(&fx, &[(var, &skill)]);
        assert_eq!(check(&doc, "skill_dir")["state"], "ok", "{var}: {doc}");
        assert_eq!(check(&doc, "state_dir")["state"], "ok", "{var}: {doc}");
    }
}

#[test]
fn dry_run_uses_daemon_directory_even_with_cwd_config() {
    let fixture = Fixture::empty();
    let root = &fixture.root;
    let canonical = root.join("skills/usage-ledger");
    let override_dir = root.join("skill");
    for (dir, port) in [(root, 8001), (&canonical, 8002), (&override_dir, 8003)] {
        fs::create_dir_all(dir).unwrap();
        let cfg = json!({"daemon_http": {"enabled": true, "port": port}});
        fs::write(dir.join("config.json"), cfg.to_string()).unwrap();
    }
    let mut cmd = Command::new(BIN);
    cmd.current_dir(root)
        .env_remove("FW_SKILL_DIR")
        .env_remove("FLEET_WATCH_SKILL_DIR")
        .env("CLAUDE_CONFIG_DIR", root)
        .args(["doctor", "--dry-run", "--json"]);
    let check = |cmd: &mut Command, port| {
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let data: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(data["ports"][0]["bind"], format!("127.0.0.1:{port}"));
    };
    check(&mut cmd, 8002);
    check(cmd.env("FW_SKILL_DIR", &override_dir), 8003);
    check(cmd.arg("--skill-dir").arg(root), 8001);
}
