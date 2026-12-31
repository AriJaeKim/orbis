//! Opt-in `--compact` / `FW_COMPACT_CLI=1` output mode for `status` and `pace`.
//!
//! Invariants covered:
//! - default-off: outputs without the opt-in are byte-identical to the goldens captured
//!   from the pre-compact binary (`tests/golden/*.txt`);
//! - compact JSON is single-line and parses to exactly the default JSON document;
//! - compact text is one line and keeps level, health, pace/burn state, resets and ages;
//! - unknown readings render as `?` / `unknown(...)`, never as `0`;
//! - corrupt or missing inputs still fail closed with the same exit codes;
//! - compact output is measurably smaller than the default output.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";
const NOW_EPOCH: f64 = 1_796_403_600.0;
const DAY_S: f64 = 86_400.0;
const COMPACT_ENV: &str = "FW_COMPACT_CLI";
const BLESS_ENV: &str = "FW_CLI_BLESS_GOLDEN";

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fw-cli-compact-{prefix}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Run `fleet-watch` with inherited FW_*/T3_*/PYTHON* variables stripped.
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

/// Exit code plus both streams, in the layout stored under `tests/golden/`.
fn transcript(out: &Output) -> String {
    format!(
        "exit={}\n--stdout--\n{}--stderr--\n{}",
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    )
}

fn golden_path(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
        .join(format!("{name}.txt"))
}

/// Skill dir with a status snapshot (some meters unknown) and a pace input
/// (two known providers, one stale provider in burn mode).
fn write_skill(root: &Path) -> PathBuf {
    let skill = root.join("skill");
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
    fs::write(
        daemon.join("status.json"),
        serde_json::to_vec_pretty(&status).unwrap(),
    )
    .unwrap();
    let claude = json!({
        "observed_at": "2026-12-04T16:58:00+00:00",
        "written_at": "2026-12-04T16:58:01+00:00",
        "rate_limits": {
            "five_hour": {"used_percentage": 61, "resets_at": "2026-12-04T19:00:00+00:00"},
            "seven_day": {"used_percentage": 42.5, "resets_at": "2026-12-11T13:00:00+00:00"}
        }
    });
    fs::write(
        daemon.join("claude_meter.json"),
        serde_json::to_vec_pretty(&claude).unwrap(),
    )
    .unwrap();

    let meter = |window: &str, used: f64, provider: &str, left: f64, age: f64| {
        json!({
            "observed_at": NOW_EPOCH - age,
            "usage_percent": used,
            "reset_at": NOW_EPOCH + left,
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
    let candidate = |provider: &str, meters: Vec<Value>| {
        json!({
            "agent": format!("slot_{provider}"),
            "provider": provider,
            "plan": match provider {
                "anthropic" => "pro",
                "gemini" => "antigravity",
                "openai" => "prolite",
                _ => unreachable!(),
            },
            "task_fits": true,
            "model_fits": true,
            "scope_complete": true,
            "meters": meters
        })
    };
    let balance = json!({
        "v": 1,
        "channel": "local",
        "task_id": "t1",
        "owner": "Owner",
        "written_at": NOW_EPOCH - 60.0,
        "max_age_seconds": 1800,
        "candidates": [
            candidate("anthropic", vec![
                meter("five_hour", 20.0, "anthropic", 3600.0, 300.0),
                meter("weekly", 40.0, "anthropic", 3.0 * DAY_S, 300.0),
            ]),
            candidate("gemini", vec![
                meter("five_hour", 10.0, "gemini", 3600.0, 300.0),
                meter("weekly", 80.0, "gemini", 5.0 * DAY_S, 300.0),
            ]),
            candidate("openai", vec![
                meter("weekly", 22.0, "openai", 5.0 * DAY_S, 3600.0),
            ]),
        ]
    });
    fs::write(
        daemon.join("balance_input.json"),
        serde_json::to_vec(&balance).unwrap(),
    )
    .unwrap();
    fs::write(
        skill.join("config.json"),
        br#"{"burn_mode":{"openai":true}}"#,
    )
    .unwrap();
    skill
}

/// Default-mode invocations whose bytes must not change. `{skill}` / `{missing}` are substituted.
const GOLDEN_CASES: &[(&str, &[&str])] = &[
    (
        "status_text",
        &["status", "--skill-dir", "{skill}", "--now", NOW_ISO],
    ),
    (
        "status_json",
        &[
            "status",
            "--json",
            "--skill-dir",
            "{skill}",
            "--now",
            NOW_ISO,
        ],
    ),
    (
        "status_health_text",
        &[
            "status",
            "--check-health",
            "--skill-dir",
            "{skill}",
            "--now",
            NOW_ISO,
        ],
    ),
    (
        "status_health_json",
        &[
            "status",
            "--check-health",
            "--json",
            "--skill-dir",
            "{skill}",
            "--now",
            NOW_ISO,
        ],
    ),
    (
        "status_missing_text",
        &[
            "status",
            "--check-health",
            "--skill-dir",
            "{missing}",
            "--now",
            NOW_ISO,
        ],
    ),
    (
        "status_missing_json",
        &[
            "status",
            "--check-health",
            "--json",
            "--skill-dir",
            "{missing}",
            "--now",
            NOW_ISO,
        ],
    ),
    (
        "pace_text",
        &["pace", "--skill-dir", "{skill}", "--now", NOW_ISO],
    ),
    (
        "pace_json",
        &["pace", "--json", "--skill-dir", "{skill}", "--now", NOW_ISO],
    ),
    (
        "pace_missing_text",
        &["pace", "--skill-dir", "{missing}", "--now", NOW_ISO],
    ),
    (
        "pace_missing_json",
        &[
            "pace",
            "--json",
            "--skill-dir",
            "{missing}",
            "--now",
            NOW_ISO,
        ],
    ),
];

fn case_args(template: &[&str], skill: &str, missing: &str) -> Vec<String> {
    template
        .iter()
        .map(|a| match *a {
            "{skill}" => skill.to_owned(),
            "{missing}" => missing.to_owned(),
            other => other.to_owned(),
        })
        .collect()
}

fn run_case(args: &[String], env: &[(&str, &str)]) -> Output {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_fw(&refs, env)
}

#[test]
fn default_off_outputs_are_byte_identical_to_goldens() {
    let tmp = TempDir::new("golden");
    let skill = write_skill(&tmp.path);
    let skill_s = skill.to_string_lossy().to_string();
    let missing_s = tmp.path.join("absent").to_string_lossy().to_string();
    let bless = std::env::var(BLESS_ENV).is_ok_and(|v| v.trim() == "1");

    for (name, template) in GOLDEN_CASES {
        let args = case_args(template, &skill_s, &missing_s);
        let unset = transcript(&run_case(&args, &[]));
        for off in ["0", "", " false ", "NO", "Off", "unknown"] {
            let other = transcript(&run_case(&args, &[(COMPACT_ENV, off)]));
            assert_eq!(
                unset, other,
                "{name}: {COMPACT_ENV}={off:?} changed default output"
            );
        }
        let path = golden_path(name);
        if bless {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, unset.as_bytes()).unwrap();
            continue;
        }
        let expected = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read golden {}: {e}", path.display()))
            .replace("\r\n", "\n");
        assert_eq!(
            unset, expected,
            "{name}: default output drifted from golden"
        );
    }
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

#[test]
fn compact_json_is_single_line_and_semantically_identical() {
    let tmp = TempDir::new("json");
    let skill = write_skill(&tmp.path);
    let skill_s = skill.to_string_lossy().to_string();
    let missing_s = tmp.path.join("absent").to_string_lossy().to_string();

    for cmd in [
        vec!["status", "--json"],
        vec!["status", "--json", "--check-health"],
        vec!["pace", "--json"],
    ] {
        for dir in [&skill_s, &missing_s] {
            let mut args: Vec<&str> = cmd.clone();
            args.extend(["--skill-dir", dir.as_str(), "--now", NOW_ISO]);
            let default = run_fw(&args, &[]);
            let mut flag_args = args.clone();
            flag_args.push("--compact");
            let by_flag = run_fw(&flag_args, &[]);
            let by_env = run_fw(&args, &[(COMPACT_ENV, "1")]);
            for on in [" yEs ", "True", "ON"] {
                assert_eq!(run_fw(&args, &[(COMPACT_ENV, on)]).stdout, by_flag.stdout);
            }

            assert_eq!(
                default.status.code(),
                by_flag.status.code(),
                "{args:?}: exit code changed"
            );
            assert_eq!(
                by_flag.stdout, by_env.stdout,
                "{args:?}: flag and env disagree"
            );
            assert_eq!(by_flag.status.code(), by_env.status.code());

            let compact = stdout_of(&by_flag);
            assert!(compact.ends_with('\n'));
            let body = compact.strip_suffix('\n').unwrap();
            assert!(!body.contains('\n'), "{args:?}: compact JSON spans lines");
            let a: Value = serde_json::from_str(body).unwrap();
            // Minified re-serialization is byte-equal: no insignificant whitespace anywhere.
            assert_eq!(
                serde_json::to_string(&a).unwrap(),
                body,
                "{args:?}: insignificant whitespace"
            );
            let b: Value = serde_json::from_slice(&default.stdout).unwrap();
            assert_eq!(a, b, "{args:?}: compact JSON differs from default JSON");
        }
    }
}

#[test]
fn compact_text_status_keeps_signals_and_never_zeroes_unknowns() {
    let tmp = TempDir::new("status");
    let skill = write_skill(&tmp.path);
    let skill_s = skill.to_string_lossy().to_string();

    let out = run_fw(
        &[
            "status",
            "--compact",
            "--check-health",
            "--skill-dir",
            &skill_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = stdout_of(&out);
    let line = text.strip_suffix('\n').unwrap();
    assert!(
        !line.contains('\n'),
        "compact status must be one line: {text}"
    );
    assert_eq!(
        line,
        "HOLD watcher=running health=healthy age=60s wk=42.5%/even40% left=150.2M \
         reset=2026-12-11T13:00:00+00:00 ses=61% win=14:00-19:00 left=?/47.7M \
         | Claude 5h=61% wk=42.5% r=2026-12-04T19:00:00+00:00 \
         | Codex 5h=12% wk=? r=2026-12-04T20:00:00+00:00 \
         | Gemini off(not connected yet)"
    );
    // session_left_m is null and Codex weekly pct is corrupt: both unknown, never 0.
    assert!(line.contains("left=?/"));
    assert!(line.contains("wk=?"));
    assert!(!line.contains("wk=0") && !line.contains("left=0"));
}

#[test]
fn compact_text_pace_keeps_pace_burn_reset_age_and_unknowns() {
    let tmp = TempDir::new("pace");
    let skill = write_skill(&tmp.path);
    fs::write(skill.join("config.json"), "\u{feff}{\"burn_mode\":{\"openai\":true}}").unwrap();
    let skill_s = skill.to_string_lossy().to_string();

    let out = run_fw(
        &[
            "pace",
            "--compact",
            "--skill-dir",
            &skill_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(0));
    let text = stdout_of(&out);
    let line = text.strip_suffix('\n').unwrap();
    assert!(
        !line.contains('\n'),
        "compact pace must be one line: {text}"
    );
    let parts: Vec<&str> = line.split(" | ").collect();
    assert_eq!(parts.len(), 3, "{line}");
    assert!(parts[0].starts_with("Claude under wk40/41% even"), "{line}");
    assert!(
        parts[0].contains("reset=2026-12-07T17:00Z/3d00h age=5m"),
        "{line}"
    );
    assert!(parts[1].starts_with("Gemini over wk80/81% even"), "{line}");
    assert!(
        parts[1].contains("reset=2026-12-09T17:00Z/5d00h age=5m"),
        "{line}"
    );
    // Stale provider stays unknown with its real age and keeps the burn flag.
    assert_eq!(parts[2], "Codex unknown(stale) age=60m BURN");
    for p in &parts {
        assert!(!p.contains("wk0") && !p.contains("age=0"), "{line}");
    }
}

#[test]
fn compact_unknown_snapshot_and_fail_closed_paths() {
    let tmp = TempDir::new("failclosed");
    let missing_s = tmp.path.join("absent").to_string_lossy().to_string();

    // status, non-health: fail-closed snapshot keeps exit 0 and reports unknown.
    let st = run_fw(
        &[
            "status",
            "--compact",
            "--skill-dir",
            &missing_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(st.status.code(), Some(0));
    assert_eq!(
        stdout_of(&st),
        "level=? watcher=unknown age=? wk=?/even? left=? reset=? ses=? win=? left=?/? | meters=none\n"
    );

    // status --check-health: exit 1, routed like the default text output (stdout).
    let sth = run_fw(
        &[
            "status",
            "--compact",
            "--check-health",
            "--skill-dir",
            &missing_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(sth.status.code(), Some(1));
    assert!(stdout_of(&sth).contains("health=unknown"));

    // pace: missing input fails closed on stderr with exit 1.
    let pc = run_fw(
        &[
            "pace",
            "--compact",
            "--skill-dir",
            &missing_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(pc.status.code(), Some(1));
    assert!(pc.stdout.is_empty());
    assert_eq!(
        String::from_utf8(pc.stderr).unwrap(),
        "pace unavailable(skill_dir_missing)\n"
    );

    // Corrupt pace input also fails closed.
    let skill = tmp.path.join("corrupt");
    fs::create_dir_all(skill.join("daemon")).unwrap();
    fs::write(
        skill.join("daemon").join("balance_input.json"),
        b"{not json",
    )
    .unwrap();
    let skill_s = skill.to_string_lossy().to_string();
    let bad = run_fw(
        &[
            "pace",
            "--compact",
            "--json",
            "--skill-dir",
            &skill_s,
            "--now",
            NOW_ISO,
        ],
        &[],
    );
    assert_eq!(bad.status.code(), Some(1));
    let doc: Value = serde_json::from_slice(&bad.stdout).unwrap();
    assert_eq!(doc["error"], "pace_input_malformed");
    assert_eq!(doc["ok"], false);
}

#[test]
fn compact_flag_rejected_on_other_subcommands() {
    for cmd in ["providers", "license", "diagnostics", "version"] {
        let out = run_fw(&[cmd, "--compact"], &[]);
        assert_eq!(out.status.code(), Some(2), "{cmd} should reject --compact");
    }
}

#[test]
fn compact_output_is_measurably_smaller() {
    let tmp = TempDir::new("bytes");
    let skill = write_skill(&tmp.path);
    let skill_s = skill.to_string_lossy().to_string();

    // (mode, commands, minimum total reduction %). JSON keeps the full schema, so it
    // only sheds whitespace; text drops prose and table padding.
    let groups: [(&str, &[&[&str]], f64); 2] = [
        (
            "text",
            &[&["status"], &["status", "--check-health"], &["pace"]],
            40.0,
        ),
        (
            "json",
            &[
                &["status", "--json"],
                &["status", "--check-health", "--json"],
                &["pace", "--json"],
            ],
            20.0,
        ),
    ];
    for (mode, cmds, min_pct) in groups {
        let mut total_default = 0usize;
        let mut total_compact = 0usize;
        let mut report = Vec::new();
        for cmd in cmds {
            let mut args = cmd.to_vec();
            args.extend(["--skill-dir", skill_s.as_str(), "--now", NOW_ISO]);
            let default = run_fw(&args, &[]).stdout.len();
            let compact = run_fw(&args, &[(COMPACT_ENV, "1")]).stdout.len();
            assert!(
                compact < default,
                "{cmd:?}: compact {compact} >= default {default}"
            );
            total_default += default;
            total_compact += compact;
            report.push(format!("{}: {default} -> {compact}", cmd.join(" ")));
        }
        let saved = 100.0 * (total_default - total_compact) as f64 / total_default as f64;
        eprintln!(
            "compact {mode} bytes: {} | total {total_default} -> {total_compact} (-{saved:.1}%)",
            report.join("; ")
        );
        assert!(
            saved >= min_pct,
            "{mode}: expected >={min_pct}% reduction, got {saved:.1}%"
        );
    }
}

#[test]
fn pace_warns_only_for_an_invalid_config_and_preserves_json() {
    let tmp = TempDir::new("pace-config");
    let skill = write_skill(&tmp.path);
    let path = skill.join("config.json");
    let args = [
        "pace",
        "--json",
        "--skill-dir",
        skill.to_str().unwrap(),
        "--now",
        NOW_ISO,
    ];
    fs::remove_file(&path).unwrap();
    let missing = run_fw(&args, &[]);
    assert!(missing.status.success());
    assert!(missing.stderr.is_empty());
    fs::write(&path, r#"{"private-key":0,"private-key":1}"#).unwrap();
    let invalid = run_fw(&args, &[]);
    assert!(invalid.status.success());
    assert_eq!(missing.stdout, invalid.stdout);
    let warning = String::from_utf8(invalid.stderr).unwrap();
    assert!(warning.contains("file=config.json reason=parse"));
    assert!(!warning.contains("private-key"));
}
