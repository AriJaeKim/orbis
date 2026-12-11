//! Opt-in compact `usage_statusline`: default-off byte identity, `--compact` flag,
//! `FW_COMPACT_STATUSLINE` env parity, unknown-never-zero, quiet/wrap/fail-closed handling
//! and a measured byte comparison. Fixtures are synthetic (no real paths or secrets).

use fw_hooks::usage_statusline::{self as sl, COMPACT_ENV, UNKNOWN_MARK};
use serde_json::{json, Value};
use std::fs;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

const DEFAULT_LINE: &str = "[Sonnet] ctx 22% | 5h 16% | 7d 44% | spend 3%\n";
const COMPACT_LINE: &str = "Sonnet ctx22% 5h16% 7d44% sp3%\n";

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
            let p = base.join(format!("fw-slc-{prefix}-{pid}-{nanos:08x}-{seq}"));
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

fn payload() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "session_id": "slc-sess",
        "model": {"display_name": "Sonnet"},
        "context_window": {"used_percentage": 22.5},
        "rate_limits": {
            "five_hour": {"used_percentage": 15.5},
            "seven_day": {"used_percentage": 44.0},
            "spend_limit": {"used_percentage": 3}
        }
    }))
    .unwrap()
}

fn render(compact: bool, quiet: bool, wrap: bool, stdin: &[u8], skill: &Path) -> Vec<u8> {
    let mut out = Vec::new();
    sl::run_io_with(
        skill,
        quiet,
        wrap,
        compact,
        Cursor::new(stdin.to_vec()),
        &mut out,
    );
    out
}

fn shim(args: &[&str], env: Option<&str>, stdin_bytes: &[u8]) -> (i32, Vec<u8>) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_fw-hook-shim"));
    cmd.args(args)
        .env_remove(COMPACT_ENV)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(v) = env {
        cmd.env(COMPACT_ENV, v);
    }
    let mut child = cmd.spawn().expect("spawn fw-hook-shim");
    {
        let mut s = child.stdin.take().unwrap();
        let _ = s.write_all(stdin_bytes);
    }
    let out = child.wait_with_output().expect("wait fw-hook-shim");
    (out.status.code().unwrap_or(-1), out.stdout)
}

fn assert_single_line_no_trailing_ws(out: &[u8]) {
    let s = std::str::from_utf8(out).unwrap();
    let body = s.strip_suffix('\n').expect("ends with newline");
    assert!(!body.contains('\n') && !body.contains('\r'), "{s:?}");
    assert_eq!(body, body.trim_end(), "trailing whitespace in {s:?}");
}

// ---------------------------------------------------------------------------
// Default-off byte identity
// ---------------------------------------------------------------------------

#[test]
fn default_off_library_is_byte_identical_to_legacy_run_io() {
    let skill = TempDir::new("lib-default");
    let mut legacy = Vec::new();
    sl::run_io(
        skill.path(),
        false,
        false,
        Cursor::new(payload()),
        &mut legacy,
    );
    assert_eq!(legacy, DEFAULT_LINE.as_bytes());
    assert_eq!(
        render(false, false, false, &payload(), skill.path()),
        legacy
    );
}

#[test]
fn default_off_cli_is_byte_identical_when_env_unset_or_false() {
    let skill = TempDir::new("cli-default");
    let dir = skill.path().to_str().unwrap();
    let args = ["--module", "usage_statusline", "--skill-dir", dir];
    for env in [None, Some(""), Some("0"), Some("false"), Some("off")] {
        let (code, out) = shim(&args, env, &payload());
        assert_eq!(code, 0, "env={env:?}");
        assert_eq!(out, DEFAULT_LINE.as_bytes(), "env={env:?}");
    }
}

// ---------------------------------------------------------------------------
// --compact flag and FW_COMPACT_STATUSLINE parity
// ---------------------------------------------------------------------------

#[test]
fn compact_cli_flag_renders_compact_line() {
    let skill = TempDir::new("cli-flag");
    let dir = skill.path().to_str().unwrap();
    let (code, out) = shim(
        &[
            "--module",
            "usage_statusline",
            "--skill-dir",
            dir,
            "--compact",
        ],
        None,
        &payload(),
    );
    assert_eq!(code, 0);
    assert_eq!(out, COMPACT_LINE.as_bytes());
    assert_single_line_no_trailing_ws(&out);
    // Meter save is unaffected by compact mode.
    assert!(skill.path().join("daemon").join(sl::METER_FILE).is_file());
}

#[test]
fn compact_env_switch_matches_cli_flag() {
    let skill = TempDir::new("cli-env");
    let dir = skill.path().to_str().unwrap();
    let args = ["--module", "usage_statusline", "--skill-dir", dir];
    for env in ["1", "true", "YES", "on"] {
        let (code, out) = shim(&args, Some(env), &payload());
        assert_eq!(code, 0, "env={env}");
        assert_eq!(out, COMPACT_LINE.as_bytes(), "env={env}");
    }
}

#[test]
fn compact_flag_still_rejected_for_modules_without_compact() {
    let skill = TempDir::new("cli-reject");
    let dir = skill.path().to_str().unwrap();
    let (code, out) = shim(
        &[
            "--module",
            "dispatch_gate_hook",
            "--skill-dir",
            dir,
            "--compact",
        ],
        None,
        b"{}",
    );
    assert_eq!(code, 2);
    assert!(out.is_empty());
}

// ---------------------------------------------------------------------------
// Unknown never zero
// ---------------------------------------------------------------------------

#[test]
fn compact_unknown_is_never_rendered_as_zero() {
    let skill = TempDir::new("unknown");
    let input = serde_json::to_vec(&json!({
        "model": {"display_name": "Sonnet"},
        "context_window": {"context_window_size": 0},
        "rate_limits": {
            "five_hour": {"used_percentage": null},
            "seven_day": {"used_percentage": "soon"},
            "spend_limit": []
        }
    }))
    .unwrap();
    let out = String::from_utf8(render(true, false, false, &input, skill.path())).unwrap();
    assert_eq!(
        out,
        format!("Sonnet ctx{m} 5h{m} 7d{m} sp{m}\n", m = UNKNOWN_MARK)
    );
    assert!(!out.contains("0%"), "{out:?}");

    // A real zero stays zero, distinct from unknown.
    let zero = serde_json::to_vec(&json!({
        "rate_limits": {"five_hour": {"used_percentage": 0}}
    }))
    .unwrap();
    assert_eq!(render(true, false, false, &zero, skill.path()), b"5h0%\n");

    // Absent blocks are omitted, exactly as the default line omits them.
    let absent = serde_json::to_vec(&json!({"model": "Sonnet"})).unwrap();
    assert_eq!(
        render(true, false, false, &absent, skill.path()),
        b"Sonnet\n"
    );
}

// ---------------------------------------------------------------------------
// --quiet, --wrap, fail closed
// ---------------------------------------------------------------------------

#[test]
fn compact_honors_quiet() {
    let skill = TempDir::new("quiet");
    assert!(render(true, true, false, &payload(), skill.path()).is_empty());
    assert!(skill.path().join("daemon").join(sl::METER_FILE).is_file());
}

#[test]
fn compact_wrap_without_wrapped_command_falls_back_to_compact_line() {
    let skill = TempDir::new("wrap-fallback");
    assert_eq!(
        render(true, false, true, &payload(), skill.path()),
        COMPACT_LINE.as_bytes()
    );
}

#[test]
fn compact_wrap_passes_wrapped_command_output_through() {
    let skill = TempDir::new("wrap-pass");
    fs::write(
        skill.path().join(sl::WRAP_FILE),
        serde_json::to_vec(&json!({"statusLine": {"command": "echo WRAPPED"}})).unwrap(),
    )
    .unwrap();
    let out = String::from_utf8(render(true, false, true, &payload(), skill.path())).unwrap();
    assert!(out.starts_with("WRAPPED"), "{out:?}");
}

#[test]
fn compact_fails_closed_on_corrupt_or_unreadable_input() {
    let skill = TempDir::new("corrupt");
    let big = vec![b' '; sl::MAX_STDIN + 2];
    let cases: [&[u8]; 6] = [
        b"",
        b"   \n",
        b"{not json",
        b"[1,2,3]",
        b"\xff\xfe\x00",
        &big,
    ];
    for input in cases {
        assert!(
            render(true, false, false, input, skill.path()).is_empty(),
            "input len {}",
            input.len()
        );
        assert!(render(false, false, false, input, skill.path()).is_empty());
    }
    // Corrupt meter cache on disk does not break rendering.
    let daemon = skill.path().join("daemon");
    fs::create_dir_all(&daemon).unwrap();
    fs::write(daemon.join(sl::METER_FILE), b"{corrupt").unwrap();
    assert_eq!(
        render(true, false, false, &payload(), skill.path()),
        COMPACT_LINE.as_bytes()
    );
}

// ---------------------------------------------------------------------------
// Measured byte comparison
// ---------------------------------------------------------------------------

#[test]
fn compact_measured_byte_reduction() {
    let skill = TempDir::new("bytes");
    let default = render(false, false, false, &payload(), skill.path());
    let compact = render(true, false, false, &payload(), skill.path());
    assert_eq!(default.len(), 46);
    assert_eq!(compact.len(), 31);
    assert_eq!(default.len() - compact.len(), 15);

    // Context-free payload (rate limits only) also shrinks.
    let limits_only: Value = json!({"rate_limits": {
        "five_hour": {"used_percentage": 15.5},
        "seven_day": {"used_percentage": 44.0}
    }});
    let bytes = serde_json::to_vec(&limits_only).unwrap();
    let d = render(false, false, false, &bytes, skill.path());
    let c = render(true, false, false, &bytes, skill.path());
    assert_eq!(d, b"5h 16% | 7d 44%\n");
    assert_eq!(c, b"5h16% 7d44%\n");
}
