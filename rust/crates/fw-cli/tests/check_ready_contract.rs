//! `fleet-watch status --check-ready [--max-snapshot-age SECONDS]` against the contract
//! cases shared with `usage_watch.py status --check-ready`
//! (`tests/fixtures/status_ready/cases.json`, also run by
//! `tests/test_usage_watch_check_ready.py`), so the two CLIs cannot drift apart.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const FRESH: &str = "2026-12-04T16:59:30+00:00";

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Skill {
    path: PathBuf,
}

impl Skill {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fw-cli-ready-contract-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("daemon")).unwrap();
        Self { path }
    }

    /// Write `daemon/status.json` as the case describes it, or leave it absent.
    fn prepare(&self, case: &Value) {
        let path = self.path.join("daemon").join("status.json");
        if let Some(text) = case.get("status_text") {
            fs::write(path, text.as_str().unwrap()).unwrap();
        } else if let Some(value) = case.get("status_json") {
            fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
        } else {
            let _ = fs::remove_file(path);
        }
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

fn contract() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../tests/fixtures/status_ready/cases.json");
    let bytes = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_slice(&bytes).unwrap()
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect()
}

fn run(skill: &Skill, now: &str, extra: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["status", "--check-ready", "--skill-dir", skill.dir(), "--now", now]);
    cmd.args(extra);
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("T3_") || upper.starts_with("PYTHON") || upper.starts_with("FW_") {
            cmd.env_remove(k);
        }
    }
    cmd.output().expect("run fleet-watch")
}

fn fresh_skill() -> Skill {
    let skill = Skill::new();
    skill.prepare(&serde_json::json!({"status_json": {"snapshot_at": FRESH}}));
    skill
}

#[test]
fn explicit_skill_dir_cannot_be_overridden_by_the_primary_profile() {
    let primary = fresh_skill();
    let isolated = Skill::new();
    let contract = contract();
    let now = contract["now"].as_str().unwrap();
    let mut cmd = Command::new(BIN);
    cmd.current_dir(&primary.path)
        .env("FW_SKILL_DIR", primary.dir())
        .args(["status", "--check-ready", "--json", "--now", now]);
    assert_eq!(cmd.output().unwrap().status.code(), Some(0));
    cmd.args(["--skill-dir", isolated.dir()]);
    assert_eq!(cmd.output().unwrap().status.code(), Some(5));
    let duplicate = cmd.args(["--skill-dir", primary.dir()]).output().unwrap();
    assert_eq!(duplicate.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&duplicate.stdout).unwrap();
    assert_eq!(error["error"]["code"], "invalid_arguments");
}

#[test]
fn every_shared_case_matches_in_json_and_text() {
    let contract = contract();
    let now = contract["now"].as_str().unwrap();
    let cases = contract["cases"].as_array().unwrap();
    assert!(cases.len() >= 40, "the shared contract lost cases: {}", cases.len());
    let skill = Skill::new();
    for case in cases {
        let name = case["name"].as_str().unwrap();
        let expect = &case["expect"];
        let exit = match case["exit"].as_i64() { Some(0) => 0, Some(1) => 5, _ => panic!("unexpected contract exit") };
        let args = strings(&case["args"]);
        skill.prepare(case);

        let mut json_args = vec!["--json"];
        json_args.extend_from_slice(&args);
        let out = run(&skill, now, &json_args);
        let stdout = String::from_utf8(out.stdout).unwrap();
        assert!(stdout.is_ascii(), "{name}: non-ASCII JSON: {stdout}");
        let doc: Value = serde_json::from_str(&stdout).unwrap_or_else(|e| panic!("{name}: {e}: {stdout}"));
        assert_eq!(out.status.code(), Some(exit), "{name}: {stdout}");
        assert_eq!(doc["data"].as_object().unwrap().len(), 7, "{name}: {stdout}");
        assert_eq!(doc["schema"], contract["schema"], "{name}");
        assert_eq!(doc["checked_at"], contract["now"], "{name}");
        assert_eq!(doc["ready"], expect["ready"], "{name}");
        assert_eq!(doc["ready_reason"], expect["ready_reason"], "{name}");
        assert_eq!(doc["snapshot_at"], expect["snapshot_at"], "{name}");
        // Numbers compare by value: 30 and 30.0 are the same reading.
        assert_eq!(doc["snapshot_age_s"].as_f64(), expect["snapshot_age_s"].as_f64(), "{name}");
        assert_eq!(doc["snapshot_age_s"].is_null(), expect["snapshot_age_s"].is_null(), "{name}");
        assert_eq!(doc["max_snapshot_age_s"].as_f64(), expect["max_snapshot_age_s"].as_f64(), "{name}");
        assert_eq!(doc["ready"].as_bool().unwrap(), exit == 0, "{name}: exit code and verdict disagree");

        let text = run(&skill, now, &args);
        let verdict = if exit == 0 { "ready" } else { "not ready" };
        assert_eq!(text.status.code(), Some(exit), "{name}");
        assert_eq!(
            String::from_utf8(text.stdout).unwrap(),
            format!("{verdict}: {}\n", expect["ready_reason"].as_str().unwrap()),
            "{name}"
        );
        assert!(text.stderr.is_empty(), "{name}");
    }
}

#[test]
fn shared_rejected_max_snapshot_age_values_exit_two_before_reading_status() {
    let contract = contract();
    let now = contract["now"].as_str().unwrap();
    let rejected = strings(&contract["rejected_max_snapshot_age"]);
    assert!(rejected.len() >= 15);
    // A ready snapshot and an absent one: a bad limit is an argument error either way, never a verdict.
    for skill in [fresh_skill(), Skill::new()] {
        for &bad in &rejected {
            for json in [false, true] {
                let mut args = vec!["--max-snapshot-age", bad];
                if json {
                    args.push("--json");
                }
                let out = run(&skill, now, &args);
                assert_eq!(out.status.code(), Some(2), "{bad:?} json={json}");
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(!stdout.contains("\"ready\""), "{bad:?}: {stdout}");
                assert!(!stdout.starts_with("ready"), "{bad:?}: {stdout}");
                let said = if json { stdout } else { String::from_utf8_lossy(&out.stderr) };
                assert!(said.contains("--max-snapshot-age"), "{bad:?} json={json}: {said}");
            }
        }
    }
}

#[test]
fn shared_accepted_max_snapshot_age_values_are_used_as_given() {
    let contract = contract();
    let now = contract["now"].as_str().unwrap();
    let skill = fresh_skill();
    for good in strings(&contract["accepted_max_snapshot_age"]) {
        let limit: f64 = good.trim().parse().unwrap();
        let out = run(&skill, now, &["--json", "--max-snapshot-age", good]);
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{good:?}: {e}"));
        assert_eq!(doc["max_snapshot_age_s"].as_f64(), Some(limit), "{good:?}");
        // The fixture snapshot is 30 s old at the contract clock.
        let ready = 30.0 <= limit;
        assert_eq!(doc["ready"].as_bool(), Some(ready), "{good:?}");
        assert_eq!(out.status.code(), Some(if ready { 0 } else { 5 }), "{good:?}");
    }
}

fn run_dir(dir: &Path, now: &str, extra: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(["status", "--check-ready", "--skill-dir"]);
    cmd.arg(dir);
    cmd.args(["--now", now]);
    cmd.args(extra);
    for (k, _) in std::env::vars() {
        let upper = k.to_ascii_uppercase();
        if upper.starts_with("T3_") || upper.starts_with("PYTHON") || upper.starts_with("FW_") {
            cmd.env_remove(k);
        }
    }
    cmd.output().expect("run fleet-watch")
}

struct LinkHolder {
    path: PathBuf,
    links: Vec<PathBuf>,
}

impl LinkHolder {
    fn new() -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fw-cli-ready-link-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self { path, links: Vec::new() }
    }

    fn create_dir_link(&mut self, link: &Path, target: &Path) {
        #[cfg(windows)]
        {
            // `cmd /C mklink /J` requires no admin privilege on Windows.
            let mk = Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .output()
                .expect("run mklink /J");
            assert!(
                mk.status.success(),
                "mklink /J failed: {}",
                String::from_utf8_lossy(&mk.stderr)
            );
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).expect("create dir symlink");
        }
        self.links.push(link.to_path_buf());
    }
}

impl Drop for LinkHolder {
    fn drop(&mut self) {
        // Remove junctions/links directly before removing the containing directory.
        for link in self.links.drain(..) {
            #[cfg(windows)]
            let _ = fs::remove_dir(&link);
            #[cfg(unix)]
            let _ = fs::remove_file(&link);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn status_and_pace_follow_only_the_default_ledger_link() {
    let real = fresh_skill();
    let mut home = LinkHolder::new();
    #[cfg(unix)]
    {
        home.path = home.path.canonicalize().unwrap();
    }
    let link = home.path.join(".claude").join("skills").join("usage-ledger");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    home.create_dir_link(&link, &real.path);
    let now = contract()["now"].as_str().unwrap().to_owned();
    let written = chrono::DateTime::parse_from_rfc3339(&now).unwrap().timestamp();
    fs::write(
        real.path.join("daemon/balance_input.json"),
        serde_json::json!({"written_at": written, "candidates": []}).to_string(),
    )
    .unwrap();

    for command in ["status", "pace"] {
        let mut cmd = Command::new(BIN);
        cmd.current_dir(&home.path)
            .env(fw_core::skill_dir::HOME_ENV, &home.path)
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("FW_SKILL_DIR")
            .env_remove("FLEET_WATCH_SKILL_DIR")
            .args([command, "--json", "--now", &now]);
        if command == "status" {
            cmd.arg("--check-health");
        }
        let read = |cmd: &mut Command| -> Value {
            serde_json::from_slice(&cmd.output().unwrap().stdout).unwrap()
        };
        let implicit = read(&mut cmd);
        let error = if command == "status" { "error_code" } else { "error" };
        assert!(implicit[error].is_null(), "{command}: {implicit}");
        if command == "status" {
            assert_eq!(implicit["snapshot_age_s"], 30.0);
        } else {
            assert_eq!(implicit["ok"], true);
        }
        let override_dir = read(cmd.env("FW_SKILL_DIR", &link));
        assert_eq!(override_dir[error], "skill_dir_unsafe_path");
        let explicit = read(cmd.env_remove("FW_SKILL_DIR").arg("--skill-dir").arg(&link));
        assert_eq!(explicit[error], "skill_dir_unsafe_path");
    }
}

#[test]
fn rejects_linked_or_junction_skill_dir() {
    let contract = contract();
    let now = contract["now"].as_str().unwrap();
    let real_skill = fresh_skill();

    // Sanity check: the real skill directory is ready.
    let ok_out = run(&real_skill, now, &["--json"]);
    assert_eq!(ok_out.status.code(), Some(0));

    let mut holder = LinkHolder::new();
    let link_skill = holder.path.join("skill-link");
    holder.create_dir_link(&link_skill, &real_skill.path);

    let out_json = run_dir(&link_skill, now, &["--json"]);
    let doc: Value = serde_json::from_slice(&out_json.stdout).expect("parse json");
    assert_eq!(out_json.status.code(), Some(5));
    assert_eq!(doc["ready"], Value::Bool(false));
    assert_eq!(doc["ready_reason"], "status_missing_or_unreadable");
    assert!(out_json.stderr.is_empty());

    let out_text = run_dir(&link_skill, now, &[]);
    assert_eq!(out_text.status.code(), Some(5));
    assert_eq!(
        String::from_utf8(out_text.stdout).unwrap(),
        "not ready: status_missing_or_unreadable\n"
    );
    assert!(out_text.stderr.is_empty());

    // Also test a linked/junction ancestor containing a real nested skill folder.
    let real_parent = holder.path.join("real-parent");
    let nested = real_parent.join("nested-skill");
    fs::create_dir_all(nested.join("daemon")).unwrap();
    fs::write(
        nested.join("daemon").join("status.json"),
        serde_json::to_vec(&serde_json::json!({"snapshot_at": FRESH})).unwrap(),
    )
    .unwrap();
    let link_parent = holder.path.join("parent-link");
    holder.create_dir_link(&link_parent, &real_parent);

    let out_ancestor = run_dir(&link_parent.join("nested-skill"), now, &["--json"]);
    let doc_anc: Value = serde_json::from_slice(&out_ancestor.stdout).expect("parse ancestor json");
    assert_eq!(out_ancestor.status.code(), Some(5));
    assert_eq!(doc_anc["ready"], Value::Bool(false));
    assert_eq!(doc_anc["ready_reason"], "status_missing_or_unreadable");
}
