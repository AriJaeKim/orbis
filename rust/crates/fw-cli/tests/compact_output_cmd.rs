//! Integration tests for `fleet-watch compact-output` (command-wrap and filter modes).

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_fleet-watch");
static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "fw-compact-cmd-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run_cli(args: &[&str]) -> Output {
    Command::new(BIN).args(args).output().expect("run fleet-watch")
}

fn run_cli_stdin(args: &[&str], input: &[u8]) -> Output {
    let mut child = Command::new(BIN)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn fleet-watch");
    child
        .stdin
        .as_mut()
        .expect("stdin")
        .write_all(input)
        .expect("write stdin");
    child.wait_with_output().expect("wait fleet-watch")
}

fn shell_cmd(script: &str) -> Vec<&str> {
    if cfg!(windows) {
        vec!["cmd", "/C", script]
    } else {
        vec!["sh", "-c", script]
    }
}

fn assert_pure_ascii_json(text: &str) -> Value {
    assert!(
        text.is_ascii(),
        "expected pure-ASCII JSON output, got: {text}"
    );
    serde_json::from_str(text).unwrap_or_else(|e| panic!("invalid JSON ({e}): {text}"))
}

#[test]
fn wrap_mode_preserves_raw_log_and_reports_nonzero_exit_code() {
    let dir = TempDir::new("wrap-nonzero");
    let log_path = dir.path().join("run.log");
    let log_str = log_path.to_str().unwrap();

    let script = if cfg!(windows) {
        "echo test alpha ... ok& echo test beta ... ok& echo FAIL: boom 1>&2& exit 7"
    } else {
        "echo 'test alpha ... ok'; echo 'test beta ... ok'; echo 'FAIL: boom' >&2; exit 7"
    };

    let mut args = vec!["compact-output", "--log", log_str, "--"];
    args.extend(shell_cmd(script));
    let out = run_cli(&args);

    assert_eq!(out.status.code(), Some(5));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(&format!("Raw log: {}", log_path.display())));
    assert!(stdout.contains("Process status: NONZERO | exit code: 7"));
    assert!(stdout.contains("[collapsed 2 passing test lines]"));
    assert!(stdout.contains("FAIL: boom"));

    let raw = fs::read_to_string(&log_path).expect("raw log written");
    assert!(raw.contains("test alpha ... ok"));
    assert!(raw.contains("test beta ... ok"));
    assert!(raw.contains("FAIL: boom"));
}

#[test]
fn token_budget_limits_wrapped_text_without_changing_the_raw_log_or_exit_code() {
    let dir = TempDir::new("wrap-token-limit");
    let path = dir.path().join("raw.log");
    let mut args = vec![
        "compact-output", "--json", "--max-tokens", "4", "--log", path.to_str().unwrap(), "--",
    ];
    args.extend(shell_cmd(if cfg!(windows) {
        "echo complete-output& exit 7"
    } else {
        "echo complete-output; exit 7"
    }));
    let out = run_cli(&args);
    assert_eq!(out.status.code(), Some(5));
    let doc = assert_pure_ascii_json(&String::from_utf8_lossy(&out.stdout));
    assert_eq!(doc["exit_code"], 7);
    assert_eq!(doc["was_truncated"], true);
    assert!(doc["text"].as_str().unwrap().len() <= 4);
    assert!(fs::read_to_string(path).unwrap().contains("complete-output"));
}

#[test]
fn wrap_mode_prints_raw_log_path_while_the_child_is_still_running() {
    let dir = TempDir::new("banner-first");
    // The child waits (bounded) for `go`, which is created only after the path is read.
    let script = if cfg!(windows) {
        "(for /L %i in (1,1,30) do @if not exist go ping -n 2 127.0.0.1 >nul) & if exist go echo released"
    } else {
        "i=0; while [ ! -e go ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done; [ -e go ] && echo released"
    };
    let mut args = vec!["compact-output", "--log", "run.log", "--"];
    args.extend(shell_cmd(script));
    let mut child = Command::new(BIN)
        .args(args)
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn fleet-watch");
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout"));

    let mut first = String::new();
    stdout.read_line(&mut first).expect("read raw log line");
    fs::write(dir.path().join("go"), b"").unwrap();
    let mut rest = String::new();
    stdout.read_to_string(&mut rest).expect("read summary");

    assert_eq!(child.wait().expect("wait").code(), Some(0));
    assert!(first.starts_with("Raw log: ") && first.trim_end().ends_with("run.log"));
    assert!(rest.contains("released"), "path arrived only after the child: {rest}");
    assert!(!rest.contains("Raw log:"), "path printed twice: {rest}");
}

#[test]
fn wrap_mode_existing_log_fails_closed_with_exit_five_without_running_child() {
    let dir = TempDir::new("existing-log");
    let log_path = dir.path().join("existing.log");
    let marker_path = dir.path().join("child-ran.txt");
    fs::write(&log_path, b"do-not-overwrite").unwrap();

    let script = if cfg!(windows) {
        format!("echo ran > \"{}\"", marker_path.display())
    } else {
        format!("echo ran > '{}'", marker_path.display())
    };
    let log_str = log_path.to_str().unwrap();
    let mut args = vec!["compact-output", "--log", log_str, "--"];
    let sc = shell_cmd(&script);
    args.extend(sc);
    let out = run_cli(&args);

    assert_eq!(out.status.code(), Some(5));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("Error: cannot create raw log:"));
    assert_eq!(fs::read_to_string(&log_path).unwrap(), "do-not-overwrite");
    assert!(!marker_path.exists(), "child should not have executed");
}

#[test]
fn wrap_mode_missing_executable_reports_spawn_failure() {
    let dir = TempDir::new("missing-exe");
    let log_path = dir.path().join("missing.log");
    let log_str = log_path.to_str().unwrap();

    let out = run_cli(&[
        "compact-output",
        "--log",
        log_str,
        "--",
        "definitely-nonexistent-fleet-watch-binary-xyz",
    ]);

    assert_eq!(out.status.code(), Some(5));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("Raw log:"));
    assert!(stderr.contains("Error: cannot launch command (exit code: 127):"));
}

#[test]
fn wrap_mode_json_emits_sorted_ascii_and_temp_log() {
    let out = run_cli(&[
        "compact-output",
        "--json",
        "--max-bytes",
        "4096",
        "--",
        BIN,
        "--version",
    ]);

    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let doc = assert_pure_ascii_json(&stdout);
    assert_eq!(doc["schema_version"], 1);
    assert_eq!(doc["ok"], true);
    assert_eq!(doc["exit_code"], 0);
    let raw_log = doc["raw_log"].as_str().expect("raw_log path");
    let raw_path = PathBuf::from(raw_log);
    assert!(raw_path.exists(), "temp raw log should exist at {raw_log}");
    let _ = fs::remove_file(&raw_path);
    assert!(doc["text"].as_str().unwrap().contains("Fleet Watch"));
    assert!(doc["original_bytes"].as_u64().unwrap() > 0);
}

#[test]
fn filter_mode_stdin_and_input_strip_ansi_and_roundtrip_json() {
    let payload = "test one ... ok\n\x1b[31merror[E0001]: bad \u{2716}\x1b[0m\ntest two ... ok\ntest three ... ok\n";

    let stdin_out = run_cli_stdin(&["compact-output", "--stdin", "--json"], payload.as_bytes());
    assert_eq!(stdin_out.status.code(), Some(0));
    let stdin_json = assert_pure_ascii_json(&String::from_utf8_lossy(&stdin_out.stdout));
    assert_eq!(stdin_json["ok"], true);
    assert_eq!(stdin_json["schema_version"], 1);
    assert_eq!(stdin_json["collapsed_lines"], 2);
    assert_eq!(stdin_json["collapsed_groups"], 1);
    assert!(stdin_json["ansi_bytes_stripped"].as_u64().unwrap() > 0);
    assert!(stdin_json["text"]
        .as_str()
        .unwrap()
        .contains("error[E0001]: bad \u{2716}"));

    let dir = TempDir::new("filter-input");
    let input_path = dir.path().join("sample.log");
    fs::write(&input_path, payload.as_bytes()).unwrap();

    let file_out = run_cli(&[
        "compact-output",
        "--input",
        input_path.to_str().unwrap(),
        "--max-bytes",
        "45",
    ]);
    assert_eq!(file_out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&file_out.stdout);
    assert!(text.len() <= 46, "expected <= 46 bytes, got {}: {text}", text.len());
    assert!(text.contains("truncated"), "expected truncation marker in: {text}");
}

#[test]
fn filter_mode_missing_input_exits_five() {
    let dir = TempDir::new("missing-input");
    let missing = dir.path().join("does-not-exist.log");
    let out = run_cli(&["compact-output", "--input", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8_lossy(&out.stderr).contains("Error: cannot read input:"));
}
