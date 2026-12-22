//! Integration tests for `fleet-watch doctor` `context_precedence` check.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-22T12:00:00+00:00";
const FRESH: &str = "2026-12-22T11:59:30+00:00";

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct DocFixture {
    root: PathBuf,
}

impl DocFixture {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "fw-cli-ctx-prec-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("skill/daemon")).unwrap();
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(root.join("home/.claude")).unwrap();
        fs::create_dir_all(root.join("home/.codex")).unwrap();
        fs::write(
            root.join("skill/config.json"),
            json!({"integrations": {"t3": {"enabled": false}}, "service": {"mode": "auto"}})
                .to_string(),
        )
        .unwrap();
        fs::write(
            root.join("skill/daemon/status.json"),
            json!({"level": "OK", "meters": {}, "updated_at": FRESH, "snapshot_at": FRESH})
                .to_string(),
        )
        .unwrap();
        for name in ["fw-daemon", "fw-hook-shim", "fw-mcp"] {
            let path = root
                .join("bin")
                .join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
            fs::write(&path, b"stub").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        Self { root }
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn run_doctor_json(&self) -> (i32, Value) {
        let out = Command::new(BIN)
            .args([
                "doctor",
                "--json",
                "--skill-dir",
                self.root.join("skill").to_str().unwrap(),
                "--bin-dir",
                self.root.join("bin").to_str().unwrap(),
                "--now",
                NOW_ISO,
            ])
            .env("FW_DOCTOR_HOST_HOME", self.root.join("home"))
            .env("HOME", self.root.join("home"))
            .env("USERPROFILE", self.root.join("home"))
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CODEX_HOME")
            .env_remove("FW_COMPACT_CLI")
            .output()
            .unwrap();
        let stdout = String::from_utf8(out.stdout).unwrap();
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
        (out.status.code().unwrap(), doc)
    }
}

impl Drop for DocFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn precedence_check(doc: &Value) -> &Value {
    doc["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["component"] == "context_precedence")
        .unwrap_or_else(|| panic!("missing context_precedence check in {doc}"))
}

#[test]
fn doctor_blocks_legacy_antigravity_180k_clear_150k_t3_compact() {
    let fx = DocFixture::new("legacy-agy");
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "token_limit": 180_000,
                    "compact_mode": "t3_compact",
                    "compact_token_limit": 150_000,
                    "compact_schedule": null
                }
            }
        })
        .to_string(),
    );
    let (code, doc) = fx.run_doctor_json();
    assert_eq!(code, 1, "{doc}");
    assert_eq!(doc["outcome"], "blocked");
    let check = precedence_check(&doc);
    assert_eq!(check["state"], "blocked");
    assert_eq!(check["blocking"], true);
}

#[test]
fn doctor_blocks_legacy_claude_150k_clear_155k_compact() {
    let fx = DocFixture::new("legacy-claude");
    fx.write(
        "home/.claude/workflow.json",
        &json!({ "clear_threshold_tokens": 150_000 }).to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({ "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "155000" } }).to_string(),
    );
    let (code, doc) = fx.run_doctor_json();
    assert_eq!(code, 1, "{doc}");
    let check = precedence_check(&doc);
    assert_eq!(check["state"], "blocked");
    assert_eq!(check["reason"], "clear_compact_headroom_violated");
}

#[test]
fn doctor_passes_proposed_claude_120k_175k_and_codex_100k_160k() {
    let fx = DocFixture::new("proposed-ok");
    fx.write(
        "home/.claude/workflow.json",
        &json!({
            "claude": { "clear_threshold_tokens": 120_000 },
            "codex": { "clear_threshold_tokens": 100_000 }
        })
        .to_string(),
    );
    fx.write(
        "home/.claude/settings.json",
        &json!({ "env": { "CLAUDE_CODE_AUTO_COMPACT_WINDOW": "175000" } }).to_string(),
    );
    fx.write(
        "home/.codex/config.toml",
        "model_auto_compact_token_limit = 160000\n",
    );
    let (code, doc) = fx.run_doctor_json();
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["outcome"], "ready");
    let check = precedence_check(&doc);
    assert_eq!(check["state"], "ok");
    assert_eq!(check["reason"], "context_precedence_ok");
}

#[test]
fn doctor_reports_unknown_not_ok_for_antigravity_unknown_native_limit() {
    let fx = DocFixture::new("agy-unknown");
    fx.write(
        "skill/hooks-config.json",
        &json!({
            "enabled": true,
            "modules": {
                "auto_clear": {
                    "enabled": true,
                    "trigger": "token_only",
                    "token_limit": 150_000,
                    "compact_mode": "off",
                    "compact_token_limit": 0
                }
            }
        })
        .to_string(),
    );
    let (code, doc) = fx.run_doctor_json();
    assert_eq!(code, 0, "{doc}");
    assert_eq!(doc["outcome"], "degraded");
    let check = precedence_check(&doc);
    assert_eq!(check["state"], "unknown");
    assert_ne!(check["state"], "ok");
    assert_eq!(check["reason"], "antigravity_native_limit_unknown");
}
