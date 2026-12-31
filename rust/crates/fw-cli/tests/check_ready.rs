//! Integration tests for `fleet-watch status --check-ready [--max-snapshot-age SECONDS]`.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";
const FRESH: &str = "2026-12-04T16:59:30+00:00";
const KEYS: [&str; 7] = [
    "checked_at",
    "max_snapshot_age_s",
    "ready",
    "ready_reason",
    "schema",
    "snapshot_age_s",
    "snapshot_at",
];

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Skill {
    path: PathBuf,
}

impl Skill {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fw-cli-ready-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("daemon")).unwrap();
        Self { path }
    }

    fn status_path(&self) -> PathBuf {
        self.path.join("daemon").join("status.json")
    }

    fn write(&self, snapshot_at: Option<Value>) {
        let mut body = json!({"updated_at": NOW_ISO, "level": "OK", "meters": {}});
        if let Some(v) = snapshot_at {
            body["snapshot_at"] = v;
        }
        fs::write(self.status_path(), serde_json::to_vec(&body).unwrap()).unwrap();
    }

    fn dir(&self) -> &str {
        self.path.to_str().unwrap()
    }
}

impl Drop for Skill {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args);
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("T3_") || upper.starts_with("PYTHON") || upper.starts_with("FW_") {
            cmd.env_remove(k);
        }
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.output().expect("run fleet-watch")
}

fn ready_json(skill: &Skill, extra: &[&str]) -> (i32, Value, String) {
    let mut args = vec!["status", "--check-ready", "--json", "--skill-dir", skill.dir(), "--now", NOW_ISO];
    args.extend_from_slice(extra);
    let out = run(&args, &[]);
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.is_ascii(), "non-ASCII JSON: {stdout}");
    let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    (out.status.code().unwrap(), doc, stdout)
}

fn verdict(doc: &Value) -> (bool, &str) {
    (doc["ready"].as_bool().unwrap(), doc["ready_reason"].as_str().unwrap())
}

#[test]
fn fresh_snapshot_is_ready_with_exact_keys() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let (code, doc, _) = ready_json(&skill, &[]);
    assert_eq!(code, 0);
    let keys: BTreeSet<&str> = doc["data"].as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(keys, KEYS.into_iter().collect());
    assert_eq!(verdict(&doc), (true, "ok"));
    assert_eq!(doc["snapshot_age_s"].as_f64(), Some(30.0));
    assert_eq!(doc["max_snapshot_age_s"].as_f64(), Some(300.0));
    assert_eq!(doc["schema"], "fleet-watch.status-ready/1");
    assert_eq!(doc["checked_at"], NOW_ISO);
    assert_eq!(doc["snapshot_at"], FRESH);
}

#[test]
fn stale_snapshot_fails_despite_fresh_heartbeat() {
    let skill = Skill::new();
    skill.write(Some(json!("2026-12-04T16:50:00+00:00")));
    let (code, doc, _) = ready_json(&skill, &[]);
    assert_eq!((code, verdict(&doc)), (5, (false, "snapshot_stale")));
    let (code, doc, _) = ready_json(&skill, &["--max-snapshot-age", "900"]);
    assert_eq!((code, verdict(&doc)), (0, (true, "ok")));
}

#[test]
fn missing_snapshot_at_never_falls_back_to_updated_at() {
    let skill = Skill::new();
    skill.write(None);
    let (code, doc, _) = ready_json(&skill, &[]);
    assert_eq!((code, verdict(&doc)), (5, (false, "snapshot_at_missing")));
}

#[test]
fn bad_snapshot_at_values_fail_closed() {
    let skill = Skill::new();
    let cases = [
        (json!("garbage"), "snapshot_at_invalid"),
        (json!("2026-12-04T16:59:00"), "snapshot_at_invalid"),
        (json!("2026-12-04T17:05:00+00:00"), "snapshot_at_in_future"),
        (json!(123), "snapshot_at_missing"),
        (json!(null), "snapshot_at_missing"),
    ];
    for (bad, reason) in cases {
        skill.write(Some(bad.clone()));
        let (code, doc, _) = ready_json(&skill, &[]);
        assert_eq!((code, verdict(&doc)), (5, (false, reason)), "{bad}");
    }
}

#[test]
fn small_future_skew_is_tolerated() {
    let skill = Skill::new();
    skill.write(Some(json!("2026-12-04T17:00:02+00:00")));
    let (code, doc, _) = ready_json(&skill, &[]);
    assert_eq!((code, verdict(&doc)), (0, (true, "ok")));
    assert_eq!(doc["snapshot_age_s"].as_f64(), Some(-2.0));
}

#[test]
fn missing_or_corrupt_status_fails_closed() {
    let skill = Skill::new();
    let (code, doc, _) = ready_json(&skill, &[]);
    assert_eq!((code, verdict(&doc)), (5, (false, "status_missing_or_unreadable")));
    for body in ["{not json", "[]", "", "{\"snapshot_at\": NaN}"] {
        fs::write(skill.status_path(), body).unwrap();
        let (code, doc, _) = ready_json(&skill, &[]);
        assert_eq!((code, verdict(&doc)), (5, (false, "status_missing_or_unreadable")), "{body:?}");
    }
    let missing_dir = skill.path.join("does-not-exist");
    let out = run(
        &["status", "--check-ready", "--skill-dir", missing_dir.to_str().unwrap(), "--now", NOW_ISO],
        &[],
    );
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "not ready: status_missing_or_unreadable");
}

#[test]
fn invalid_max_snapshot_age_exits_two() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    for bad in ["0", "-5", "nan", "inf", "-inf", "abc", ""] {
        let out = run(
            &["status", "--check-ready", "--skill-dir", skill.dir(), "--now", NOW_ISO, "--max-snapshot-age", bad],
            &[],
        );
        assert_eq!(out.status.code(), Some(2), "{bad:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("--max-snapshot-age"), "{bad:?}");
    }
    let out = run(&["status", "--check-ready", "--skill-dir", skill.dir(), "--max-snapshot-age"], &[]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(
        &["status", "--check-ready", "--json", "--skill-dir", skill.dir(), "--max-snapshot-age", "nan"],
        &[],
    );
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["error"]["code"], "invalid_arguments");
}

#[test]
fn custom_max_snapshot_age_tightens_and_accepts_fractions() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let (code, doc, _) = ready_json(&skill, &["--max-snapshot-age", "10"]);
    assert_eq!((code, verdict(&doc)), (5, (false, "snapshot_stale")));
    assert_eq!(doc["max_snapshot_age_s"].as_f64(), Some(10.0));
    let (code, doc, _) = ready_json(&skill, &["--max-snapshot-age", "30.5"]);
    assert_eq!((code, verdict(&doc)), (0, (true, "ok")));
}

#[test]
fn flag_combinations_rejected() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let combos: [&[&str]; 3] = [
        &["--max-snapshot-age", "60"],
        &["--check-ready", "--check-health"],
        &["--check-health", "--check-ready", "--json"],
    ];
    for extra in combos {
        let mut args = vec!["status", "--skill-dir", skill.dir(), "--now", NOW_ISO];
        args.extend_from_slice(extra);
        let out = run(&args, &[]);
        assert_eq!(out.status.code(), Some(2), "{extra:?}");
    }
}

#[test]
fn text_output_both_verdicts_on_stdout() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let out = run(&["status", "--check-ready", "--skill-dir", skill.dir(), "--now", NOW_ISO], &[]);
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "ready: ok\n");
    assert!(out.stderr.is_empty());
    skill.write(Some(json!("2026-12-04T16:00:00+00:00")));
    let out = run(&["status", "--check-ready", "--skill-dir", skill.dir(), "--now", NOW_ISO], &[]);
    assert_eq!(out.status.code(), Some(5));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "not ready: snapshot_stale\n");
    assert!(out.stderr.is_empty());
}

#[test]
fn compact_json_via_flag_and_env_is_single_line_and_identical() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let (_, pretty, _) = ready_json(&skill, &[]);
    let base = ["status", "--check-ready", "--json", "--skill-dir", skill.dir(), "--now", NOW_ISO];
    let mut flag_args = base.to_vec();
    flag_args.push("--compact");
    for out in [run(&flag_args, &[]), run(&base, &[("FW_COMPACT_CLI", "1")])] {
        assert_eq!(out.status.code(), Some(0));
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.is_ascii());
        assert_eq!(text.trim_end().lines().count(), 1, "{text}");
        let doc: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(doc, pretty);
    }
}

#[test]
fn unicode_snapshot_at_is_ascii_escaped_and_round_trips() {
    let skill = Skill::new();
    let raw = "2026-12-04T16:59:30+00:00\u{2716}";
    skill.write(Some(json!(raw)));
    let (code, doc, stdout) = ready_json(&skill, &[]);
    assert_eq!((code, verdict(&doc)), (5, (false, "snapshot_at_invalid")));
    assert!(stdout.contains("\\u2716"), "{stdout}");
    assert_eq!(doc["snapshot_at"], raw);
}

#[test]
fn default_status_and_check_health_unchanged_without_check_ready() {
    let skill = Skill::new();
    skill.write(Some(json!(FRESH)));
    let plain = run(&["status", "--json", "--skill-dir", skill.dir(), "--now", NOW_ISO], &[]);
    assert_eq!(plain.status.code(), Some(0));
    let doc: Value = serde_json::from_slice(&plain.stdout).unwrap();
    assert!(doc.get("ready").is_none());
    assert!(doc.get("ready_reason").is_none());
    assert!(doc.get("health").is_none());

    let health = run(
        &["status", "--json", "--check-health", "--skill-dir", skill.dir(), "--now", NOW_ISO],
        &[],
    );
    let hdoc: Value = serde_json::from_slice(&health.stdout).unwrap();
    assert!(hdoc.get("ready").is_none());
    assert!(hdoc.get("health").is_some());
}

#[test]
fn help_mentions_check_ready() {
    let out = run(&["status", "--help"], &[]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("--check-ready") && text.contains("--max-snapshot-age"));
    assert!(text.contains("default 300 s"));
}
