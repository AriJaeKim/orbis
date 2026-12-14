//! `fleet-watch compact-output` subcommand backed by [`fw_core::output_compactor`].
//!
//! Supports two mutually exclusive modes:
//! - Command-wrap mode (`-- <cmd...>`): captures combined stdout+stderr into an exclusive
//!   or temporary raw log file, compacts the output for display, and preserves the child's
//!   exact exit code (`2` bad args, `1` log error, `127` spawn error, or child exit code).
//! - Filter mode (`--stdin` or `--input PATH`): reads text from stdin or a file and emits
//!   compacted output (or `--json` accounting) with exit code `0` (`1` on I/O error).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use fw_core::output_compactor::{
    compact_output_with, CompactedOutput, CompactorConfig, DEFAULT_ERROR_CONTEXT_LINES,
    DEFAULT_MAX_BYTES, DEFAULT_MIN_COLLAPSE_RUN, MAX_ERROR_CONTEXT_LINES,
};
use serde::Serialize;
use serde_json::json;

use crate::{
    ensure_trailing_newline, has_json_flag, invalid_args, json_strict, ok_out, redact,
    take_value, CliOutput, BINARY_NAME, CLI_SCHEMA_VERSION, EXIT_ERROR, EXIT_OK,
};

pub const DEFAULT_WRAP_MAX_BYTES: usize = 8192;
pub const DEFAULT_FILTER_MAX_BYTES: usize = DEFAULT_MAX_BYTES;
pub const DEFAULT_TAIL_LINES: usize = 8;
pub const MAX_TAIL_LINES: usize = 100;
pub const EXIT_SPAWN_FAILED: i32 = 127;

static TEMP_LOG_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize)]
struct WrapJsonEnvelope {
    schema_version: u32,
    ok: bool,
    exit_code: i32,
    raw_log: String,
    #[serde(flatten)]
    compacted: CompactedOutput,
}

#[derive(Serialize)]
struct FilterJsonEnvelope {
    schema_version: u32,
    ok: bool,
    #[serde(flatten)]
    compacted: CompactedOutput,
}

fn help_text() -> String {
    format!(
        "Usage:\n  \
         {BINARY_NAME} compact-output [--log PATH] [--lines N] [--max-bytes N] [--error-context N] [--no-strip-ansi] [--min-collapse-run N] [--json] -- <command...>\n  \
         {BINARY_NAME} compact-output (--stdin | --input PATH) [--lines N] [--max-bytes N] [--error-context N] [--no-strip-ansi] [--min-collapse-run N] [--json]\n\n\
         Compact noisy CLI, test, and build output using fw-core's deterministic output compactor.\n\n\
         Options:\n  \
         --log PATH              Write combined command output to a new file at PATH (command-wrap mode)\n  \
         --stdin                 Read input text from stdin (filter mode)\n  \
         --input PATH            Read input text from PATH (filter mode)\n  \
         --lines N               Optional final tail cap 0..=100 lines of compacted output (omit for full compacted output)\n  \
         --max-bytes N           Hard UTF-8 byte cap (default {DEFAULT_WRAP_MAX_BYTES} wrap, {DEFAULT_FILTER_MAX_BYTES} filter)\n  \
         --error-context N       Lines around middle errors (default {DEFAULT_ERROR_CONTEXT_LINES}, max {MAX_ERROR_CONTEXT_LINES})\n  \
         --no-strip-ansi         Preserve ANSI escape sequences\n  \
         --min-collapse-run N    Minimum consecutive collapsible lines (default {DEFAULT_MIN_COLLAPSE_RUN})\n  \
         --json                  Emit deterministic sorted ASCII JSON\n  \
         -h, --help              Show this help message\n"
    )
}

fn error_out(
    exit_code: i32,
    code: &str,
    message: &str,
    as_json: bool,
    raw_log: Option<&Path>,
    child_exit_code: Option<i32>,
) -> CliOutput {
    let scrubbed = redact::scrub(message, None);
    if as_json {
        let mut obj = serde_json::Map::new();
        obj.insert("schema_version".to_owned(), json!(CLI_SCHEMA_VERSION));
        obj.insert("ok".to_owned(), json!(false));
        if let Some(rc) = child_exit_code {
            obj.insert("exit_code".to_owned(), json!(rc));
        } else {
            obj.insert("exit_code".to_owned(), json!(exit_code));
        }
        if let Some(p) = raw_log {
            obj.insert("raw_log".to_owned(), json!(p.to_string_lossy().into_owned()));
        }
        obj.insert(
            "error".to_owned(),
            json!({
                "code": code,
                "message": scrubbed,
            }),
        );
        let text = json_strict::to_pretty_sorted_ascii_json(&serde_json::Value::Object(obj))
            .unwrap_or_else(|_| r#"{"ok":false,"schema_version":1}"#.to_owned());
        CliOutput {
            exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        let stdout = raw_log
            .map(|p| format!("Raw log: {}\n", p.display()))
            .unwrap_or_default();
        CliOutput {
            exit_code,
            stdout,
            stderr: ensure_trailing_newline(format!("Error: {scrubbed}")),
        }
    }
}

fn to_abs_path(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn create_raw_log(log_path: Option<&Path>) -> io::Result<(File, PathBuf)> {
    match log_path {
        Some(path) => {
            let abs = to_abs_path(path)?;
            let file = OpenOptions::new().write(true).create_new(true).open(&abs)?;
            Ok((file, abs))
        }
        None => {
            let dir = std::env::temp_dir();
            let pid = std::process::id();
            loop {
                let seq = TEMP_LOG_SEQ.fetch_add(1, Ordering::Relaxed);
                let candidate = dir.join(format!("fleet-watch-{pid}-{seq}.log"));
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(file) => return Ok((file, candidate)),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(err) => return Err(err),
                }
            }
        }
    }
}

fn exit_code_from_status(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

/// Execute `fleet-watch compact-output`.
pub fn run(args: &[String]) -> CliOutput {
    run_with_stdin(args, None)
}

fn run_with_stdin(args: &[String], stdin_override: Option<&[u8]>) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut log_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut use_stdin = false;
    let mut tail_lines: Option<usize> = None;
    let mut max_bytes: Option<usize> = None;
    let mut strip_ansi = true;
    let mut min_collapse_run = DEFAULT_MIN_COLLAPSE_RUN;
    let mut error_context_lines = DEFAULT_ERROR_CONTEXT_LINES;
    let mut command: Option<Vec<String>> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => return ok_out(help_text()),
            "--json" => as_json = true,
            "--no-strip-ansi" => strip_ansi = false,
            "--stdin" => use_stdin = true,
            "--log" => match take_value(args, &mut i, "--log") {
                Ok(v) => log_path = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--input" => match take_value(args, &mut i, "--input") {
                Ok(v) => input_path = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--lines" => match take_value(args, &mut i, "--lines") {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if n <= MAX_TAIL_LINES => tail_lines = Some(n),
                    _ => {
                        return invalid_args(
                            "--lines must be an integer between 0 and 100",
                            json_hint,
                        )
                    }
                },
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--error-context" => match take_value(args, &mut i, "--error-context") {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if n <= MAX_ERROR_CONTEXT_LINES => error_context_lines = n,
                    _ => return invalid_args(
                        &format!("--error-context must be an integer between 0 and {MAX_ERROR_CONTEXT_LINES}"),
                        json_hint,
                    ),
                },
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--max-bytes" => match take_value(args, &mut i, "--max-bytes") {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) if n >= 1 => max_bytes = Some(n),
                    _ => {
                        return invalid_args("--max-bytes must be a positive integer", json_hint)
                    }
                },
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--min-collapse-run" => match take_value(args, &mut i, "--min-collapse-run") {
                Ok(v) => match v.parse::<usize>() {
                    Ok(n) => min_collapse_run = n,
                    Err(_) => {
                        return invalid_args(
                            "--min-collapse-run must be a non-negative integer",
                            json_hint,
                        )
                    }
                },
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--" => {
                command = Some(args[i + 1..].to_vec());
                break;
            }
            other if other.starts_with('-') => {
                return invalid_args(
                    &format!("unknown option for compact-output: {other}"),
                    json_hint,
                )
            }
            other => {
                return invalid_args(
                    &format!("unexpected argument '{other}' (use -- before command)"),
                    json_hint,
                )
            }
        }
        i += 1;
    }

    if use_stdin && input_path.is_some() {
        return invalid_args("--stdin and --input cannot be combined", json_hint);
    }
    let filter_mode = use_stdin || input_path.is_some();
    if filter_mode && command.is_some() {
        return invalid_args("cannot combine --stdin/--input with a command", json_hint);
    }
    if filter_mode && log_path.is_some() {
        return invalid_args("--log is only valid in command-wrap mode", json_hint);
    }
    if !filter_mode && command.is_none() {
        return invalid_args(
            "supply --stdin, --input PATH, or -- <command...>",
            json_hint,
        );
    }

    if let Some(cmd_args) = command {
        if cmd_args.is_empty() {
            return invalid_args("missing command after --", json_hint);
        }
        let config = CompactorConfig {
            max_bytes: Some(max_bytes.unwrap_or(DEFAULT_WRAP_MAX_BYTES)),
            strip_ansi,
            min_collapse_run,
            error_context_lines,
        };
        return run_wrap_mode(cmd_args, log_path.as_deref(), config, tail_lines, as_json);
    }

    let config = CompactorConfig {
        max_bytes: Some(max_bytes.unwrap_or(DEFAULT_FILTER_MAX_BYTES)),
        strip_ansi,
        min_collapse_run,
        error_context_lines,
    };
    run_filter_mode(input_path.as_deref(), stdin_override, config, tail_lines, as_json)
}

fn apply_tail_lines(compacted: &mut CompactedOutput, tail_lines: Option<usize>) {
    let Some(limit) = tail_lines else {
        return;
    };
    let before_bytes = compacted.text.len();
    if limit == 0 {
        if before_bytes > 0 {
            compacted.text.clear();
            compacted.compacted_bytes = 0;
            compacted.truncated_bytes = compacted.truncated_bytes.saturating_add(before_bytes);
            compacted.was_truncated = true;
            if compacted.original_bytes > 0 {
                compacted.reduction_pct = Some(100.0);
            }
        }
        return;
    }
    let lines: Vec<&str> = compacted.text.lines().collect();
    if lines.len() <= limit {
        return;
    }
    let had_trailing_nl = compacted.text.ends_with('\n');
    let mut kept = lines[lines.len() - limit..].join("\n");
    if had_trailing_nl {
        kept.push('\n');
    }
    let after_bytes = kept.len();
    compacted.text = kept;
    compacted.compacted_bytes = after_bytes;
    compacted.truncated_bytes = compacted
        .truncated_bytes
        .saturating_add(before_bytes.saturating_sub(after_bytes));
    compacted.was_truncated = true;
    if compacted.original_bytes > 0 {
        compacted.reduction_pct =
            Some(((compacted.original_bytes.saturating_sub(after_bytes)) as f64 / compacted.original_bytes as f64) * 100.0);
    }
}

fn run_wrap_mode(
    cmd_args: Vec<String>,
    log_path: Option<&Path>,
    config: CompactorConfig,
    tail_lines: Option<usize>,
    as_json: bool,
) -> CliOutput {
    let (stdout_file, abs_log) = match create_raw_log(log_path) {
        Ok(pair) => pair,
        Err(err) => {
            return error_out(
                EXIT_ERROR,
                "log_create_failed",
                &format!("cannot create raw log: {err}"),
                as_json,
                None,
                None,
            );
        }
    };
    let stderr_file = match stdout_file.try_clone() {
        Ok(f) => f,
        Err(err) => {
            return error_out(
                EXIT_ERROR,
                "log_create_failed",
                &format!("cannot create raw log: {err}"),
                as_json,
                None,
                None,
            );
        }
    };

    let mut cmd = Command::new(&cmd_args[0]);
    cmd.args(&cmd_args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file));

    let status = match cmd.status() {
        Ok(s) => s,
        Err(err) => {
            return error_out(
                EXIT_SPAWN_FAILED,
                "spawn_failed",
                &format!("cannot launch command (exit code: {EXIT_SPAWN_FAILED}): {err}"),
                as_json,
                Some(&abs_log),
                Some(EXIT_SPAWN_FAILED),
            );
        }
    };
    let child_code = exit_code_from_status(status);

    let raw_bytes = match fs::read(&abs_log) {
        Ok(b) => b,
        Err(err) => {
            let exit_code = if child_code == 0 {
                EXIT_ERROR
            } else {
                child_code
            };
            return error_out(
                exit_code,
                "log_read_failed",
                &format!("cannot summarize raw log (child exit code: {child_code}): {err}"),
                as_json,
                Some(&abs_log),
                Some(child_code),
            );
        }
    };

    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let mut compacted = compact_output_with(&raw_text, config);
    apply_tail_lines(&mut compacted, tail_lines);

    if as_json {
        let envelope = WrapJsonEnvelope {
            schema_version: CLI_SCHEMA_VERSION,
            ok: child_code == 0,
            exit_code: child_code,
            raw_log: abs_log.to_string_lossy().into_owned(),
            compacted,
        };
        let val = serde_json::to_value(&envelope).unwrap_or_else(|_| json!({ "ok": false }));
        let text = json_strict::to_pretty_sorted_ascii_json(&val).unwrap_or_default();
        CliOutput {
            exit_code: child_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        let status_label = if child_code == 0 { "OK" } else { "NONZERO" };
        let mut out = format!(
            "Raw log: {}\nProcess status: {status_label} | exit code: {child_code}\n",
            abs_log.display()
        );
        if !compacted.text.is_empty() {
            out.push_str(&compacted.text);
        }
        CliOutput {
            exit_code: child_code,
            stdout: ensure_trailing_newline(out),
            stderr: String::new(),
        }
    }
}

fn run_filter_mode(
    input_path: Option<&Path>,
    stdin_override: Option<&[u8]>,
    config: CompactorConfig,
    tail_lines: Option<usize>,
    as_json: bool,
) -> CliOutput {
    let raw_bytes = match (input_path, stdin_override) {
        (Some(path), _) => fs::read(path),
        (None, Some(bytes)) => Ok(bytes.to_vec()),
        (None, None) => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf).map(|_| buf)
        }
    };

    let raw_bytes = match raw_bytes {
        Ok(b) => b,
        Err(err) => {
            return error_out(
                EXIT_ERROR,
                "input_read_failed",
                &format!("cannot read input: {err}"),
                as_json,
                None,
                None,
            );
        }
    };

    let raw_text = String::from_utf8_lossy(&raw_bytes);
    let mut compacted = compact_output_with(&raw_text, config);
    apply_tail_lines(&mut compacted, tail_lines);

    if as_json {
        let envelope = FilterJsonEnvelope {
            schema_version: CLI_SCHEMA_VERSION,
            ok: true,
            compacted,
        };
        let val = serde_json::to_value(&envelope).unwrap_or_else(|_| json!({ "ok": false }));
        let text = json_strict::to_pretty_sorted_ascii_json(&val).unwrap_or_default();
        CliOutput {
            exit_code: EXIT_OK,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: EXIT_OK,
            stdout: ensure_trailing_newline(compacted.text),
            stderr: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EXIT_INVALID_ARGS;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn missing_inputs_and_missing_command_exit_two() {
        let out = run(&args(&[]));
        assert_eq!(out.exit_code, EXIT_INVALID_ARGS);

        let after_dash = run(&args(&["--"]));
        assert_eq!(after_dash.exit_code, EXIT_INVALID_ARGS);
        assert!(after_dash.stderr.contains("missing command after --"));
    }

    #[test]
    fn conflicting_modes_and_flags_exit_two() {
        let both_inputs = run(&args(&["--stdin", "--input", "foo.txt"]));
        assert_eq!(both_inputs.exit_code, EXIT_INVALID_ARGS);

        let stdin_and_cmd = run(&args(&["--stdin", "--", "echo", "hi"]));
        assert_eq!(stdin_and_cmd.exit_code, EXIT_INVALID_ARGS);

        let stdin_and_log = run(&args(&["--stdin", "--log", "out.log"]));
        assert_eq!(stdin_and_log.exit_code, EXIT_INVALID_ARGS);
    }

    #[test]
    fn lines_and_max_bytes_bounds_checked() {
        let too_many_lines = run(&args(&["--stdin", "--lines", "101"]));
        assert_eq!(too_many_lines.exit_code, EXIT_INVALID_ARGS);

        let bad_lines = run(&args(&["--stdin", "--lines", "-1"]));
        assert_eq!(bad_lines.exit_code, EXIT_INVALID_ARGS);

        let zero_bytes = run(&args(&["--stdin", "--max-bytes", "0"]));
        assert_eq!(zero_bytes.exit_code, EXIT_INVALID_ARGS);

        let json_err = run(&args(&["--json", "--bogus"]));
        assert_eq!(json_err.exit_code, EXIT_INVALID_ARGS);
        let parsed: serde_json::Value = serde_json::from_str(&json_err.stdout).unwrap();
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["error"]["code"], "invalid_arguments");
    }

    #[test]
    fn filter_mode_stdin_override_compacts_and_emits_json() {
        let sample = b"test a ... ok\ntest b ... ok\ntest c ... ok\n";
        let out = run_with_stdin(&args(&["--stdin", "--json"]), Some(sample));
        assert_eq!(out.exit_code, EXIT_OK);
        let parsed: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["schema_version"], CLI_SCHEMA_VERSION);
        assert_eq!(parsed["collapsed_lines"], 3);
        assert_eq!(parsed["collapsed_groups"], 1);
    }

    #[test]
    fn middle_diagnostics_obey_context_and_byte_caps() {
        let noise = "progress ...\n".repeat(1000);
        let sample = format!("begin\n{noise}before\nFAIL: missing key\nafter\n{noise}exit 1\n");
        for context in ["0", "1"] {
            let flags = args(&["--stdin", "--max-bytes", "256", "--error-context", context, "--json"]);
            let out = run_with_stdin(&flags, Some(sample.as_bytes()));
            assert_eq!(out.exit_code, EXIT_OK);
            let parsed: serde_json::Value = serde_json::from_str(&out.stdout).unwrap();
            let text = parsed["text"].as_str().unwrap();
            assert!(text.starts_with("begin\n") && text.ends_with("exit 1\n"));
            assert!(text.len() <= 256 && text.contains("FAIL: missing key"));
            assert_eq!(text.contains("before\nFAIL: missing key\nafter"), context == "1");
            assert_eq!(text.matches("[truncated ").count(), 2);
        }
        let invalid = run(&args(&["--stdin", "--error-context", "9"]));
        assert_eq!(invalid.exit_code, EXIT_INVALID_ARGS);
    }

    #[test]
    fn lines_option_caps_tail_lines_including_zero() {
        let sample = b"err line 1\nerr line 2\nerr line 3\nerr line 4\n";
        let two = run_with_stdin(&args(&["--stdin", "--lines", "2"]), Some(sample));
        assert_eq!(two.exit_code, EXIT_OK);
        assert_eq!(two.stdout, "err line 3\nerr line 4\n");

        let zero = run_with_stdin(&args(&["--stdin", "--lines", "0", "--json"]), Some(sample));
        assert_eq!(zero.exit_code, EXIT_OK);
        let parsed: serde_json::Value = serde_json::from_str(&zero.stdout).unwrap();
        assert_eq!(parsed["text"], "");
        assert_eq!(parsed["compacted_bytes"], 0);
        assert_eq!(parsed["was_truncated"], true);
    }

    #[test]
    fn help_exits_zero() {
        let out = run(&args(&["--help"]));
        assert_eq!(out.exit_code, EXIT_OK);
        assert!(out.stdout.contains("compact-output"));
    }
}
