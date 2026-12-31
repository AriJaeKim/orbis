//! Integration tests for `fleet-watch watch`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";
const STALE_ISO: &str = "2026-12-04T22:00:00+00:00";

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("fw-watch-test-{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn skill(&self) -> PathBuf {
        let p = self.0.join("skill");
        fs::create_dir_all(p.join("daemon")).unwrap();
        p
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_fw(args: &[&str]) -> Output {
    let mut cmd = Command::new(BIN);
    cmd.args(args);
    for (k, _) in std::env::vars() {
        let u = k.to_ascii_uppercase();
        if u.starts_with("T3_") || u.starts_with("PYTHON") || u.starts_with("FW_") || u == "NO_COLOR" {
            cmd.env_remove(k);
        }
    }
    cmd.output().expect("execute fleet-watch")
}

fn write_status(skill: &Path) {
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
                "ok": true, "stale": false,
                "as_of": "2026-12-04T16:58:00+00:00",
                "checked_at": "2026-12-04T16:58:30+00:00",
                "five_hour": {"pct": 61, "resets_at": "2026-12-04T19:00:00+00:00"},
                "seven_day": {"pct": 42.5, "resets_at": "2026-12-11T13:00:00+00:00"}
            },
            "gemini": null
        }
    });
    fs::write(skill.join("daemon").join("status.json"), serde_json::to_vec_pretty(&status).unwrap()).unwrap();
}

fn write_balance(skill: &Path) {
    let now_epoch = 1_796_403_600.0; // 2026-12-04T17:00:00Z
    let day = 86_400.0;
    let meter = |window: &str, used: f64, left: f64| {
        json!({
            "observed_at": now_epoch - 300.0, "usage_percent": used, "reset_at": now_epoch + left,
            "window_minutes": if window == "weekly" { 10080.0 } else { 300.0 },
            "provider": "anthropic", "account": "acct_a", "meter": "m_a", "window": window,
            "usage_upper_pct": used + 1.0, "window_is_fixed": true, "usage_state": "known",
            "freshness": "fresh", "task_cost_upper_pct": 1.0
        })
    };
    let doc = json!({
        "v": 1, "channel": "local", "task_id": "t1", "owner": "Owner",
        "written_at": now_epoch - 60.0, "max_age_seconds": 1800,
        "candidates": [{
            "agent": "slot_a", "provider": "anthropic", "plan": "pro",
            "task_fits": true, "model_fits": true, "scope_complete": true,
            "meters": [meter("five_hour", 20.0, 3600.0), meter("weekly", 40.0, 3.0 * day)]
        }]
    });
    fs::write(skill.join("daemon").join("balance_input.json"), serde_json::to_vec(&doc).unwrap()).unwrap();
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

#[test]
fn once_text_renders_status_and_pace_and_exits_zero() {
    let tmp = TempDir::new("once");
    let skill = tmp.skill();
    write_status(&skill);
    write_balance(&skill);
    let s = skill.to_str().unwrap();
    let out = run_fw(&["watch", "--once", "--skill-dir", s, "--now", NOW_ISO]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.starts_with("Fleet Watch live | frame 1 | 2026-12-04T17:00:00+00:00\n"), "{text}");
    assert!(text.contains("Level: HOLD | watcher running"), "{text}");
    assert!(text.contains("Weekly: 42% used"), "{text}");
    assert!(text.contains("Pace:\n  Claude: wk 40%"), "{text}");
    assert!(!text.contains("! Snapshot"), "fresh snapshot must not warn: {text}");
    assert!(!text.contains('\x1b'), "piped output must have no ANSI: {text}");
    assert!(out.stderr.is_empty());
}

#[test]
fn once_json_is_single_ndjson_line_matching_status_and_pace() {
    let tmp = TempDir::new("json");
    let skill = tmp.skill();
    write_status(&skill);
    write_balance(&skill);
    let s = skill.to_str().unwrap();
    let out = run_fw(&["watch", "--once", "--json", "--skill-dir", s, "--now", NOW_ISO]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert_eq!(text.lines().count(), 1);
    assert!(text.is_ascii());
    let doc: Value = serde_json::from_str(text.trim_end()).unwrap();
    assert_eq!(doc["type"], "watch_frame");
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["frame"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["stale"], false);

    let status = run_fw(&["status", "--json", "--skill-dir", s, "--now", NOW_ISO]);
    let pace = run_fw(&["pace", "--json", "--skill-dir", s, "--now", NOW_ISO]);
    assert_eq!(doc["status"], serde_json::from_slice::<Value>(&status.stdout).unwrap()["data"]);
    assert_eq!(doc["pace"], serde_json::from_slice::<Value>(&pace.stdout).unwrap()["data"]);
}

#[test]
fn iterations_two_emits_two_frames_then_exits_zero() {
    let tmp = TempDir::new("iter");
    let skill = tmp.skill();
    write_status(&skill);
    write_balance(&skill);
    let s = skill.to_str().unwrap();

    let json = run_fw(&["watch", "--iterations", "2", "--interval", "0.01", "--json", "--skill-dir", s, "--now", NOW_ISO]);
    assert_eq!(json.status.code(), Some(0));
    let text = stdout(&json);
    let frames: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(frames.len(), 2);
    assert_eq!(frames[0]["frame"], 1);
    assert_eq!(frames[1]["frame"], 2);

    let plain = run_fw(&["watch", "--iterations", "2", "--interval", "0.01", "--plain", "--skill-dir", s, "--now", NOW_ISO]);
    assert_eq!(plain.status.code(), Some(0));
    let t = stdout(&plain);
    assert_eq!(t.matches("Fleet Watch live | frame").count(), 2);
    assert_eq!(t.matches("\n----\n").count(), 1);
    assert!(t.contains("frame 1") && t.contains("frame 2"));
}

#[test]
fn missing_snapshot_reports_unknown_never_zero() {
    let tmp = TempDir::new("missing");
    let gone = tmp.0.join("nope");
    let g = gone.to_str().unwrap();

    let out = run_fw(&["watch", "--once", "--skill-dir", g, "--now", NOW_ISO]);
    assert_eq!(out.status.code(), Some(0), "viewer exits 0 even with no snapshot");
    let text = stdout(&out);
    assert!(text.contains("! Snapshot is missing, stale or unknown"), "{text}");
    assert!(text.contains("Level: ? | watcher unknown"), "{text}");
    assert!(text.contains("Weekly: ? used (even pace ?), ? left, reset ?"), "{text}");
    assert!(text.contains("Pace unavailable (skill_dir_missing)"), "{text}");
    assert!(!text.contains("0%"), "unknown must not render as 0%: {text}");

    let j = run_fw(&["watch", "--once", "--json", "--skill-dir", g, "--now", NOW_ISO]);
    assert_eq!(j.status.code(), Some(0));
    let doc: Value = serde_json::from_str(stdout(&j).trim_end()).unwrap();
    assert_eq!(doc["data"]["ok"], false);
    assert_eq!(doc["stale"], true);
    assert!(doc["status"]["weekly_pct"].is_null());
    assert!(doc["status"]["session_pct"].is_null());
    assert!(doc["status"]["weekly_left_m"].is_null());
    assert_eq!(doc["pace"]["available"], false);
    assert_eq!(doc["pace"]["error"], "skill_dir_missing");
}

#[test]
fn stale_snapshot_is_flagged_and_not_presented_as_current() {
    let tmp = TempDir::new("stale");
    let skill = tmp.skill();
    write_status(&skill);
    let s = skill.to_str().unwrap();
    let out = run_fw(&["watch", "--once", "--skill-dir", s, "--now", STALE_ISO]);
    assert_eq!(out.status.code(), Some(0));
    let text = stdout(&out);
    assert!(text.contains("! Snapshot is missing, stale or unknown"), "{text}");
    assert!(text.contains("watcher not running"), "{text}");
    assert!(text.contains("Last recorded watcher advice (not current)"), "{text}");
    // The fallback must reject stale status readings when balance input is absent.
    assert!(text.contains("Pace unavailable (pace_no_usable_meters)"), "{text}");

    let j = run_fw(&["watch", "--once", "--json", "--skill-dir", s, "--now", STALE_ISO]);
    let doc: Value = serde_json::from_str(stdout(&j).trim_end()).unwrap();
    assert_eq!(doc["stale"], true);
    assert_eq!(doc["status"]["watcher"], "not running");
}

#[test]
fn invalid_interval_is_rejected_with_exit_two() {
    let tmp = TempDir::new("badint");
    let s = tmp.skill();
    let s = s.to_str().unwrap();
    for bad in ["0", "-1", "nan", "NaN", "inf", "abc", "86401", ""] {
        let out = run_fw(&["watch", "--once", "--interval", bad, "--skill-dir", s]);
        assert_eq!(out.status.code(), Some(2), "interval {bad:?}");
        assert!(out.stdout.is_empty(), "text-mode errors go to stderr");
        assert!(String::from_utf8_lossy(&out.stderr).contains("--interval"), "{bad:?}");
    }
    let out = run_fw(&["watch", "--once", "--json", "--interval", "0"]);
    assert_eq!(out.status.code(), Some(2));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["data"]["ok"], false);
    assert_eq!(doc["error"]["code"], "invalid_arguments");

    let missing_val = run_fw(&["watch", "--interval"]);
    assert_eq!(missing_val.status.code(), Some(2));
}

#[test]
fn invalid_iteration_and_flag_combinations_exit_two() {
    for args in [
        vec!["watch", "--iterations", "0"],
        vec!["watch", "--iterations", "abc"],
        vec!["watch", "--once", "--iterations", "2"],
        vec!["watch", "--bogus"],
        vec!["watch", "--once", "--now", "not-a-time"],
    ] {
        let out = run_fw(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn output_is_deterministic_with_fixed_now() {
    let tmp = TempDir::new("det");
    let skill = tmp.skill();
    write_status(&skill);
    write_balance(&skill);
    let s = skill.to_str().unwrap();
    for extra in [vec![], vec!["--json"], vec!["--plain"], vec!["--no-color"]] {
        let mut args = vec!["watch", "--iterations", "2", "--interval", "0.01", "--skill-dir", s, "--now", NOW_ISO];
        args.extend(extra.iter().copied());
        let a = run_fw(&args);
        let b = run_fw(&args);
        assert_eq!(a.status.code(), Some(0));
        assert_eq!(a.stdout, b.stdout, "{extra:?}");
    }
}

#[test]
fn color_flags_never_emit_ansi_when_piped() {
    let tmp = TempDir::new("color");
    let skill = tmp.skill();
    write_status(&skill);
    let s = skill.to_str().unwrap();
    for flag in ["--no-color", "--plain"] {
        let out = run_fw(&["watch", "--once", flag, "--skill-dir", s, "--now", NOW_ISO]);
        assert_eq!(out.status.code(), Some(0));
        assert!(!stdout(&out).contains('\x1b'));
    }
}

#[test]
fn help_and_global_help_list_watch() {
    let out = run_fw(&["watch", "--help"]);
    assert_eq!(out.status.code(), Some(0));
    assert!(stdout(&out).contains("--iterations"));
    let g = run_fw(&["--help"]);
    assert!(stdout(&g).contains("watch"));
}

#[test]
fn global_help_keeps_status_aligned_after_watch() {
    let g = stdout(&run_fw(&["--help"]));
    assert!(g.contains("status and pace\nstatus       Inspect"));
    assert!(!g.contains("pace\n "));
}

#[test]
fn run_args_watch_help_returns_help_stdout() {
    let r = fw_cli::run_args(&["watch".to_string(), "--help".to_string()]);
    assert_eq!(r.exit_code, 0);
    assert!(r.stdout.contains("--iterations"));
}
