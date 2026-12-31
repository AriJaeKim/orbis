//! Standalone headless Fleet Watch CLI (`fleet-watch`).
//!
//! Zero Python, zero Tkinter, zero T3 Code dependencies.
//! Strict exit codes:
//! - `0`: ok / healthy / valid
//! - `1`: unhealthy / validation / license / corrupt-or-missing-file / runtime error
//! - `2`: invalid CLI arguments

pub mod compact;
pub mod compact_output;
pub mod demo;
pub mod diagnostics;
#[cfg(feature = "host-auth")]
mod auth;
pub mod doctor;
pub mod doctor_format;
pub mod dry_run;
mod harness;
mod hooks;
mod hooks_doctor;
mod token_efficiency;
mod ops;
mod backlog;
mod colab;
mod onboard;
pub mod json_strict;
pub mod license;
pub mod pace;
pub mod path_safety;
pub mod providers;
pub mod ready;
pub mod redact;
mod skill_config;
pub mod status;
pub mod update;
pub mod watch;
pub mod zip_writer;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use chrono::{DateTime, FixedOffset, Utc};
use serde_json::json;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERROR: i32 = 1;
pub const EXIT_INVALID_ARGS: i32 = 2;

pub const CLI_SCHEMA_VERSION: u32 = 1;
pub const PRODUCT_NAME: &str = "Fleet Watch";
pub const BINARY_NAME: &str = "fleet-watch";
pub const PKG_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub(crate) fn ok_out(text: String) -> CliOutput {
    CliOutput {
        exit_code: EXIT_OK,
        stdout: ensure_trailing_newline(text),
        stderr: String::new(),
    }
}

fn ensure_trailing_newline(mut s: String) -> String {
    if !s.is_empty() && !s.ends_with('\n') {
        s.push('\n');
    }
    s
}

pub(crate) fn invalid_args(msg: &str, json_mode: bool) -> CliOutput {
    let scrubbed = redact::scrub(msg, None);
    if json_mode {
        let env = json!({
            "ok": false,
            "schema_version": CLI_SCHEMA_VERSION,
            "error": {
                "code": "invalid_arguments",
                "message": scrubbed,
            }
        });
        let text = json_strict::to_pretty_sorted_ascii_json(&env)
            .unwrap_or_else(|_| r#"{"ok":false,"schema_version":1}"#.to_owned());
        CliOutput {
            exit_code: EXIT_INVALID_ARGS,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: EXIT_INVALID_ARGS,
            stdout: String::new(),
            stderr: ensure_trailing_newline(format!("{BINARY_NAME}: {scrubbed}")),
        }
    }
}

/// Default skill directory: `FW_SKILL_DIR` / `FLEET_WATCH_SKILL_DIR`, then a working
/// directory that is itself a Fleet Watch folder, then the one default shared with
/// `fw-daemon` and `fw-mcp` ([`fw_core::skill_dir`]).
pub(crate) fn default_skill_dir() -> PathBuf {
    if let Some(dir) = fw_core::skill_dir::skill_dir_from_env() {
        return dir;
    }
    let cwd = std::env::current_dir().ok();
    if let Some(dir) = cwd.as_deref().and_then(fleet_watch_folder_in) {
        return dir;
    }
    fw_core::skill_dir::default_skill_dir()
        .or(cwd)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// `cwd` itself, or its `usage-ledger` child, when it already holds Fleet Watch data.
fn fleet_watch_folder_in(cwd: &Path) -> Option<PathBuf> {
    if cwd.join("daemon").is_dir() || cwd.join("config.json").is_file() {
        return Some(cwd.to_path_buf());
    }
    let nested = cwd.join("usage-ledger");
    nested.is_dir().then_some(nested)
}

pub(crate) fn resolve_now(raw: Option<&str>) -> Result<DateTime<FixedOffset>, String> {
    match raw {
        Some(text) => status::parse_zoned_iso(text).ok_or_else(|| {
            "--now must be an ISO 8601 timestamp with a UTC offset (e.g. 2026-12-05T12:00:00Z)".to_owned()
        }),
        None => Ok(Utc::now().fixed_offset()),
    }
}

pub(crate) fn take_value<'a>(args: &'a [String], idx: &mut usize, flag: &str) -> Result<&'a str, String> {
    // A wrapper's trailing default must never silently replace an explicit profile.
    if flag == "--skill-dir" && args[..*idx].iter().any(|arg| arg == flag) {
        return Err("duplicate --skill-dir".into());
    }
    if args.get(*idx + 1)
        .is_none_or(|v| v.trim().is_empty() || v.starts_with("--") || v == "-h")
    {
        return Err(format!("missing value for {flag}"));
    }
    *idx += 1;
    Ok(args[*idx].as_str())
}

pub(crate) fn has_json_flag(args: &[String]) -> bool {
    args.iter().any(|a| a == "--json")
}

fn global_help() -> String {
    format!(
        "{PRODUCT_NAME} ({BINARY_NAME}) {PKG_VERSION} — standalone headless CLI\n\
         \n\
         Usage:\n\
           {BINARY_NAME} <command> [options]\n\
         \n\
         Commands:\n\
           watch        Live terminal/NDJSON view of status and pace\n\
           status       Inspect watcher snapshot and optional --check-health status\n\
           pace         Evaluate provider pacing from saved balance input\n\
           providers    Inspect and validate the BYO-subscription/BYOK/local provider registry\n\
           license      Verify offline signed license status\n\
           diagnostics  Inspect or export a read-only, redacted diagnostics bundle\n\
           auth         Manage local browser login and recovery codes\n\
           demo         Zero-key synthetic Demo mode preview (no disk writes)\n\
           doctor       Plain-English preflight check (`orbis doctor`); --dry-run / --plan preview setup\n\
           token-efficiency  Inspect, apply or restore provider token settings\n\
           hooks        Install or preview client hook registrations\n\
           update       Inspect update state or verify an update\n\
           harness      Check native harness status or submit a prompt\n\
           colab        Manage Colab OAuth, inspect status and verify teardown\n\
           backlog      Claim, renew, release or complete a shared task lease\n\
           onboard      Set up this computer for linked read-only work\n\
           ops          Query or trigger daemon operational routes (cutover, dispatch, t3, local-llm, thread-output)\n\
           compact-output  Wrap a command or filter output with deterministic compaction\n\
           version     Print Fleet Watch version and runtime metadata\n\
         \n\
         Exit codes:\n\
           0  OK / healthy / valid\n\
           1  Unhealthy / validation / license / missing-or-corrupt file / runtime error\n\
           2  Invalid CLI arguments\n"
    )
}

fn run_version(args: &[String]) -> CliOutput {
    let mut as_json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => as_json = true,
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} version [--json]\n\nPrint Fleet Watch version and runtime info."
                ));
            }
            other => return invalid_args(&format!("unknown option for version: {other}"), has_json_flag(args)),
        }
    }
    if as_json {
        let payload = json!({
            "schema_version": CLI_SCHEMA_VERSION,
            "ok": true,
            "product": PRODUCT_NAME,
            "binary": BINARY_NAME,
            "version": PKG_VERSION,
            "runtime": "rust",
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH, "architecture": fw_core::windows_host::architecture(),
        });
        let text = json_strict::to_pretty_sorted_json(&payload).unwrap_or_default();
        ok_out(text)
    } else {
        ok_out(format!(
            "{PRODUCT_NAME} {PKG_VERSION} ({BINARY_NAME}, rust, {}/{})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    }
}

fn run_status_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut check_health = false;
    let mut check_ready = false;
    let mut max_snapshot_age: Option<f64> = None;
    let mut compact_flag = false;
    let mut skill_dir: Option<PathBuf> = None;
    let mut now_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--check-health" => check_health = true,
            "--check-ready" => check_ready = true,
            ready::MAX_SNAPSHOT_AGE_FLAG => {
                let parsed = take_value(args, &mut i, ready::MAX_SNAPSHOT_AGE_FLAG)
                    .and_then(ready::parse_max_snapshot_age);
                match parsed {
                    Ok(v) => max_snapshot_age = Some(v),
                    Err(e) => return invalid_args(&e, json_hint),
                }
            }
            compact::COMPACT_FLAG => compact_flag = true,
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} status [--json] [--check-health | --check-ready [--max-snapshot-age SECONDS]] [--compact] [--skill-dir DIR] [--now ISO]\n\n\
                     Inspect the saved watcher snapshot and meter states (exit 1 on unhealthy or corrupt/missing files).\n\
                     --check-ready is a strict readiness probe: exit 0 only if status.json has a valid zoned snapshot_at\n\
                     no older than --max-snapshot-age (default {:.0} s, finite and > 0), else exit 1.\n\
                     --compact (or FW_COMPACT_CLI=1) prints one line: minified JSON with --json, else a terse summary.",
                    ready::READY_DEFAULT_MAX_AGE_S
                ));
            }
            other => return invalid_args(&format!("unknown option for status: {other}"), json_hint),
        }
        i += 1;
    }

    if max_snapshot_age.is_some() && !check_ready {
        return invalid_args("--max-snapshot-age needs --check-ready", json_hint);
    }
    if check_ready && check_health {
        return invalid_args("--check-ready and --check-health cannot be combined", json_hint);
    }

    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, as_json),
    };
    let dir = skill_dir.unwrap_or_else(path_safety::default_dashboard_dir);
    if check_ready {
        let max_age = max_snapshot_age.unwrap_or(ready::READY_DEFAULT_MAX_AGE_S);
        let outcome = ready::run_ready(&dir, now_dt, max_age);
        // Text and JSON both go to stdout for either verdict so probes can parse the reason.
        let text = if !as_json {
            outcome.text_output
        } else if compact::requested(compact_flag) {
            compact::json_line(&outcome.json_output)
        } else {
            json_strict::to_pretty_sorted_ascii_json(&outcome.json_output).unwrap_or_default()
        };
        return CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        };
    }
    let mut outcome = status::run_status(&dir, now_dt, check_health);
    let compact = compact::requested(compact_flag);
    if compact {
        outcome.text_output = compact::status_text(&outcome.json_output);
    }
    if as_json {
        // Pure-ASCII JSON (`\uXXXX` escapes) so redirected stdout parses under any console
        // code page (e.g. Windows CP1252) and round-trips Unicode values exactly.
        let text = if compact {
            compact::json_line(&outcome.json_output)
        } else {
            json_strict::to_pretty_sorted_ascii_json(&outcome.json_output).unwrap_or_default()
        };
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else if outcome.exit_code == EXIT_OK || check_health {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(outcome.text_output),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: String::new(),
            stderr: ensure_trailing_newline(outcome.text_output),
        }
    }
}

fn run_pace_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut compact_flag = false;
    let mut skill_dir: Option<PathBuf> = None;
    let mut now_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            compact::COMPACT_FLAG => compact_flag = true,
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} pace [--json] [--compact] [--skill-dir DIR] [--now ISO]\n\n\
                     Evaluate advisory provider pacing from saved daemon/balance_input.json.\n\
                     --compact (or FW_COMPACT_CLI=1) prints one line: minified JSON with --json, else a terse summary."
                ));
            }
            other => return invalid_args(&format!("unknown option for pace: {other}"), json_hint),
        }
        i += 1;
    }

    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, as_json),
    };
    let dir = skill_dir.unwrap_or_else(path_safety::default_dashboard_dir);
    let mut outcome = pace::run_pace(&dir, now_dt);
    let compact = compact::requested(compact_flag);
    if compact {
        outcome.text_output = compact::pace_text(&outcome.json_output);
    }
    if as_json {
        let text = if compact {
            compact::json_line(&outcome.json_output)
        } else {
            json_strict::to_pretty_sorted_json(&outcome.json_output).unwrap_or_default()
        };
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else if outcome.exit_code == EXIT_OK {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(outcome.text_output),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: String::new(),
            stderr: ensure_trailing_newline(outcome.text_output),
        }
    }
}

fn run_providers_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut validate_only = false;
    let mut provider_id: Option<String> = None;
    let mut skill_dir: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--validate" => validate_only = true,
            "--provider" => match take_value(args, &mut i, "--provider") {
                Ok(v) => provider_id = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--config" => match take_value(args, &mut i, "--config") {
                Ok(v) => config_path = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} providers [--validate] [--provider ID] [--json] [--skill-dir DIR | --config PATH]\n\n\
                     Inspect and validate the versioned provider registry in config.json."
                ));
            }
            other => return invalid_args(&format!("unknown option for providers: {other}"), json_hint),
        }
        i += 1;
    }

    if skill_dir.is_some() && config_path.is_some() {
        return invalid_args("pass --skill-dir or --config, not both", as_json);
    }

    let resolved_skill = if config_path.is_none() {
        Some(skill_dir.unwrap_or_else(default_skill_dir))
    } else {
        None
    };

    let outcome = providers::run_providers(
        config_path.as_deref(),
        resolved_skill.as_deref(),
        provider_id.as_deref(),
        validate_only,
    );

    if as_json {
        let text = serde_json::to_string_pretty(&outcome.envelope).unwrap_or_default();
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(outcome.text_output),
            stderr: String::new(),
        }
    }
}

fn run_license_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut skill_dir: Option<PathBuf> = None;
    let mut license_file: Option<PathBuf> = None;
    let mut pub_key: Option<PathBuf> = None;
    let mut update_key: Option<PathBuf> = None;
    let mut now_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--license-file" | "--license" => match take_value(args, &mut i, "--license-file") {
                Ok(v) => license_file = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--pub-key" | "--pubkey" => match take_value(args, &mut i, "--pub-key") {
                Ok(v) => pub_key = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--update-key" => match take_value(args, &mut i, "--update-key") {
                Ok(v) => update_key = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} license [--json] [--skill-dir DIR] [--license-file PATH] [--pub-key PATH] [--update-key PATH] [--now ISO]\n\n\
                     Verify an offline Ed25519-signed Fleet Watch license file."
                ));
            }
            other => return invalid_args(&format!("unknown option for license: {other}"), json_hint),
        }
        i += 1;
    }

    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, as_json),
    };
    let dir = skill_dir.unwrap_or_else(default_skill_dir);
    let lic_path = license_file.unwrap_or_else(|| dir.join("license.json"));
    let pub_path = pub_key.unwrap_or_else(|| dir.join("license_key.pub"));
    let updater_key = match update_key {
        Some(path) => license::read_pubkey_hex(&path),
        None => license::installed_update_key(&dir),
    };

    let outcome = license::verify_license(&lic_path, &pub_path, updater_key, now_dt);
    if as_json {
        let text = json_strict::to_pretty_sorted_json(&outcome.json_output).unwrap_or_default();
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(outcome.text_output),
            stderr: String::new(),
        }
    }
}

fn parse_positive_usize(raw: &str, flag: &str) -> Result<usize, String> {
    let n: usize = raw
        .parse()
        .map_err(|_| format!("{flag} must be a positive integer"))?;
    if n == 0 {
        return Err(format!("{flag} must be a positive integer"));
    }
    Ok(n)
}

fn run_diagnostics_cmd(args: &[String]) -> CliOutput {
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut skill_dir: Option<PathBuf> = None;
    let mut export_path: Option<PathBuf> = None;
    let mut now_raw: Option<String> = None;
    let mut trace = None;
    let mut bundle_option = false;
    let mut cfg = diagnostics::DiagnosticsConfig::default();

    let mut i = 0;
    while i < args.len() {
        bundle_option |= !matches!(args[i].as_str(), "--trace" | "--skill-dir");
        match args[i].as_str() {
            "--json" => as_json = true,
            "--trace" => match take_value(args, &mut i, "--trace") {
                Ok(v) if trace.is_none() => trace = Some(v),
                _ => return invalid_args("expected one --trace ID or latest", json_hint),
            },
            "--export" | "--out" | "--output" => {
                let flag = args[i].as_str();
                match take_value(args, &mut i, flag) {
                    Ok(v) => export_path = Some(PathBuf::from(v)),
                    Err(e) => return invalid_args(&e, json_hint),
                }
            }
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--max-file-bytes" => match take_value(args, &mut i, "--max-file-bytes")
                .and_then(|v| parse_positive_usize(v, "--max-file-bytes"))
            {
                Ok(n) => cfg.max_file_bytes = n,
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--max-tail-bytes" => match take_value(args, &mut i, "--max-tail-bytes")
                .and_then(|v| parse_positive_usize(v, "--max-tail-bytes"))
            {
                Ok(n) => cfg.max_tail_bytes = n,
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--max-tail-lines" => match take_value(args, &mut i, "--max-tail-lines")
                .and_then(|v| parse_positive_usize(v, "--max-tail-lines"))
            {
                Ok(n) => cfg.max_tail_lines = n,
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} diagnostics [--json] [--export PATH] [--skill-dir DIR] [--max-file-bytes N] [--max-tail-bytes N] [--max-tail-lines N]\n\
                     {BINARY_NAME} diagnostics --trace ID|latest [--skill-dir DIR]\n\n\
                     Inspect Fleet Watch state read-only or export a redacted deterministic .zip bundle."
                ));
            }
            other => return invalid_args(&format!("unknown option for diagnostics: {other}"), json_hint),
        }
        i += 1;
    }

    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, as_json),
    };
    let dir = skill_dir.unwrap_or_else(default_skill_dir);
    if let Some(id) = trace {
        if bundle_option {
            return invalid_args("--trace accepts only --skill-dir", as_json);
        }
        return match diagnostics::render_trace(&dir, id) {
            Ok(text) => ok_out(text),
            Err(message) => CliOutput {
                exit_code: EXIT_ERROR,
                stdout: String::new(),
                stderr: format!("{message}\n"),
            },
        };
    }
    let outcome = diagnostics::run_diagnostics(&dir, export_path.as_deref(), now_dt, &cfg);

    if as_json {
        let text = json_strict::to_pretty_sorted_json(&outcome.json_output).unwrap_or_default();
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(text),
            stderr: String::new(),
        }
    } else if outcome.exit_code == EXIT_OK {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: ensure_trailing_newline(outcome.text_output),
            stderr: String::new(),
        }
    } else {
        CliOutput {
            exit_code: outcome.exit_code,
            stdout: String::new(),
            stderr: ensure_trailing_newline(outcome.text_output),
        }
    }
}

fn run_doctor_cmd(args: &[String]) -> CliOutput {
    use fw_hooks::doctor::ReportMode;
    let mut mode = ReportMode::Full;
    let json_hint = has_json_flag(args);
    let mut as_json = false;
    let mut plan = false;
    let mut dry_run = false;
    let mut soak_check = false;
    let mut selected: Option<Vec<String>> = None;
    let mut skill_dir: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut bin_dirs: Vec<PathBuf> = Vec::new();
    let mut max_snapshot_age: Option<f64> = None;
    let mut now_raw: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--json" => as_json = true,
            "--plan" => plan = true,
            "--dry-run" => dry_run = true,
            "--soak-check" => soak_check = true,
            "--compact" if mode == ReportMode::Full => mode = ReportMode::Compact,
            "--summary" if mode == ReportMode::Full => mode = ReportMode::Summary,
            "--select" => match take_value(args, &mut i, "--select").and_then(doctor::parse_selection) {
                Ok(v) => selected = Some(v),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--skill-dir" => match take_value(args, &mut i, "--skill-dir") {
                Ok(v) => skill_dir = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--config" => match take_value(args, &mut i, "--config") {
                Ok(v) => config_path = Some(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "--bin-dir" => match take_value(args, &mut i, "--bin-dir") {
                Ok(v) => bin_dirs.push(PathBuf::from(v)),
                Err(e) => return invalid_args(&e, json_hint),
            },
            ready::MAX_SNAPSHOT_AGE_FLAG => {
                match take_value(args, &mut i, ready::MAX_SNAPSHOT_AGE_FLAG).and_then(ready::parse_max_snapshot_age) {
                    Ok(v) => max_snapshot_age = Some(v),
                    Err(e) => return invalid_args(&e, json_hint),
                }
            }
            "--now" => match take_value(args, &mut i, "--now") {
                Ok(v) => now_raw = Some(v.to_owned()),
                Err(e) => return invalid_args(&e, json_hint),
            },
            "-h" | "--help" => {
                return ok_out(format!(
                    "Usage: {BINARY_NAME} doctor [--json] [--compact | --summary | --dry-run | --plan [--select LIST] | --soak-check]\n\
                     [--skill-dir DIR] [--config PATH] [--bin-dir DIR]... [--max-snapshot-age SECONDS] [--now ISO]\n\n\
                     Plain-English preflight diagnostics (also documented as `orbis doctor`): config, provider auth names,\n\
                     daemon heartbeat, local-api.json + /v1/health reachability, native binaries, and state dir permissions.\n\
                     Exit 0 when ready (warnings allowed), 1 when a blocking check fails.\n\
                     --dry-run previews key paths, HTTP settings, and optional hooks without modifying anything on disk.\n\
                     --plan previews a deterministic setup plan; --select picks optional components ({}).\n\
                     --soak-check probes local loopback endpoints, auth gates, idle latency, and RSS bounds.",
                    doctor::OPTIONAL.join(",")
                ));
            }
            other => return invalid_args(&format!("unknown option for doctor: {other}"), json_hint),
        }
        i += 1;
    }

    if mode != ReportMode::Full && (plan || dry_run || soak_check) {
        return invalid_args("--compact and --summary require a standard doctor report", json_hint);
    }
    if (plan && soak_check) || (dry_run && (plan || soak_check)) {
        return invalid_args("--dry-run, --plan, and --soak-check cannot be combined", json_hint);
    }
    if selected.is_some() && !plan && !dry_run {
        return invalid_args("--select needs --plan or --dry-run", json_hint);
    }
    let now_dt = match resolve_now(now_raw.as_deref()) {
        Ok(dt) => dt,
        Err(e) => return invalid_args(&e, json_hint),
    };
    let skill_dir = match skill_dir {
        Some(dir) => dir,
        None if dry_run => match fw_core::skill_dir::default_skill_dir() {
            Some(dir) => dir,
            None => return invalid_args("specify --skill-dir", json_hint),
        },
        None => default_skill_dir(),
    };
    let inputs = doctor::DoctorInputs {
        skill_dir,
        config_path,
        bin_dirs,
        max_snapshot_age_s: max_snapshot_age.unwrap_or(ready::READY_DEFAULT_MAX_AGE_S),
        now: now_dt,
        selected,
    };
    let outcome = if dry_run {
        dry_run::run_dry_run(&inputs)
    } else if plan {
        doctor::run_plan(&inputs)
    } else if soak_check {
        doctor::run_soak_check(&inputs)
    } else {
        doctor::run_doctor(&inputs).with_mode(mode)
    };
    // Both verdicts go to stdout so probes can parse the reasons, like status --check-ready.
    let text = if as_json {
        json_strict::to_pretty_sorted_ascii_json(&outcome.json_output).unwrap_or_default()
    } else {
        outcome.text_output
    };
    CliOutput {
        exit_code: outcome.exit_code,
        stdout: ensure_trailing_newline(text),
        stderr: String::new(),
    }
}

/// Dispatch CLI invocation (excluding argv[0] program name).
pub fn run_args(args: &[String]) -> CliOutput {
    if args.is_empty() {
        return invalid_args(
            "missing subcommand (expected: status, pace, watch, providers, license, update, diagnostics, auth, doctor, hooks, harness, backlog, colab, onboard, compact-output, version)",
            false,
        );
    }
    match args[0].as_str() {
        "-h" | "--help" => ok_out(global_help()),
        "-V" | "--version" => run_version(&args[1..]),
        "version" => run_version(&args[1..]),
        "status" => run_status_cmd(&args[1..]),
        "pace" => run_pace_cmd(&args[1..]),
        "watch" => {
            // Buffered path: only bounded runs (--once / --iterations) can return; `main`
            // uses `run_os_args_streaming` for live output.
            let mut buf = Vec::new();
            let mut res = watch::run_watch(&args[1..], &mut buf, false, true, &mut std::thread::sleep);
            if res.exit_code == EXIT_OK && !buf.is_empty() {
                res.stdout = String::from_utf8_lossy(&buf).into_owned();
            }
            res
        }
        "providers" => run_providers_cmd(&args[1..]),
        "license" => run_license_cmd(&args[1..]),
        "update" => update::run_update_cmd(&args[1..]),
        "diagnostics" => run_diagnostics_cmd(&args[1..]),
        #[cfg(feature = "host-auth")]
        "auth" => auth::run(&args[1..]),
        "demo" => demo::run(&args[1..]),
        "doctor" => run_doctor_cmd(&args[1..]),
        "token-efficiency" => token_efficiency::run(&args[1..]),
        "hooks" => hooks::run(&args[1..]),
        "harness" => harness::run(&args[1..]),
        "ops" => ops::run(&args[1..]),
        "colab" => colab::run(&args[1..]),
        "backlog" => backlog::run(&args[1..]),
        "onboard" => onboard::run(&args[1..]),
        "compact-output" => compact_output::run(&args[1..]),
        other => invalid_args(
            &format!("unknown subcommand '{other}' (expected: status, pace, watch, providers, license, update, diagnostics, auth, doctor, hooks, \
              harness, ops, backlog, colab, onboard, compact-output, version)"),
            has_json_flag(args),
        ),
    }
}

fn utf8_args<I>(iter: I) -> Result<Vec<String>, CliOutput>
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = Vec::new();
    for raw in iter.into_iter().skip(1) {
        match raw.into_string() {
            Ok(s) => args.push(s),
            Err(_) => return Err(invalid_args("CLI arguments must be valid UTF-8", false)),
        }
    }
    Ok(args)
}

/// Entry point helper converting `OsString` arguments into UTF-8 strings safely.
pub fn run_os_args<I>(iter: I) -> CliOutput
where
    I: IntoIterator<Item = OsString>,
{
    match utf8_args(iter) {
        Ok(args) => run_args(&args),
        Err(out) => out,
    }
}

/// Like [`run_os_args`], but `watch` streams its frames to `out` as they are produced
/// (the returned `CliOutput` then carries only help / argument errors), and `compact-output`
/// in text wrap mode writes its `Raw log:` line to `out` before the command starts.
pub fn run_os_args_streaming<I>(iter: I, out: &mut dyn std::io::Write) -> CliOutput
where
    I: IntoIterator<Item = OsString>,
{
    match utf8_args(iter) {
        Ok(args) if args.first().map(String::as_str) == Some("watch") => watch::run_streaming(&args[1..], out),
        Ok(args) if args.first().map(String::as_str) == Some("compact-output") => compact_output::run_streaming(&args[1..], out),
        Ok(args) => run_args(&args),
        Err(o) => o,
    }
}

#[allow(dead_code)]
fn _path_ref_check(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::Value;

    const NOW_ISO: &str = "2026-12-04T17:00:00+00:00";
    const UNICODE_ERROR: &str = "meter fehlgeschlagen in Z\u{fc}rich \u{2014} \u{65e5}\u{672c}\u{8a9e} \u{1F600} caf\u{e9}";

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(super) struct TempSkill {
        pub(super) path: PathBuf,
    }

    impl TempSkill {
        pub(super) fn new(tag: &str) -> Self {
            loop {
                let id = COUNTER.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "fw-cli-unit-{tag}-{}-{id}", std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => {
                        fs::create_dir(path.join("daemon")).expect("create temp daemon dir");
                        return Self { path };
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("create temp skill dir: {e}"),
                }
            }
        }

        fn status_path(&self) -> PathBuf {
            self.path.join("daemon").join("status.json")
        }

        fn write_status(&self, status: &Value) {
            fs::write(self.status_path(), serde_json::to_vec_pretty(status).unwrap()).unwrap();
        }

        fn dir_arg(&self) -> String {
            self.path.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempSkill {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn healthy_status() -> Value {
        json!({
            "updated_at": "2026-12-04T16:59:00+00:00",
            "snapshot_at": "2026-12-04T16:59:00+00:00",
            "interval_s": 120,
            "level": "OK",
            "pace_line": "USAGE PACE Fri 16:59 | weekly ~42.5%",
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
                "codex": {
                    "ok": true,
                    "stale": false,
                    "as_of": "2026-12-04T16:57:00+00:00",
                    "checked_at": "2026-12-04T16:58:00+00:00",
                    "primary": {"pct": 12, "resets_at": "2026-12-04T20:00:00+00:00", "window_min": 300}
                },
                "gemini": null
            }
        })
    }

    fn run(args: &[&str]) -> CliOutput {
        let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        run_args(&owned)
    }

    #[test]
    fn doctor_does_not_consume_dry_run_as_an_option_value() {
        for flag in ["--config", "--skill-dir", "--bin-dir", "--select", "--now", "--max-snapshot-age"] {
            let out = run(&["doctor", flag, "--dry-run"]);
            assert_eq!(out.exit_code, EXIT_INVALID_ARGS, "{flag}");
            assert!(out.stderr.contains("missing value"), "{}", out.stderr);
        }
    }

    fn status_json_health(skill: &TempSkill) -> CliOutput {
        let dir = skill.dir_arg();
        run(&["status", "--json", "--check-health", "--skill-dir", &dir, "--now", NOW_ISO])
    }

    fn assert_pure_ascii_json(out: &CliOutput) -> Value {
        assert!(
            out.stdout.bytes().all(|b| b.is_ascii()),
            "stdout must be pure ASCII:\n{}",
            out.stdout
        );
        assert!(out.stdout.ends_with('\n'));
        assert!(out.stderr.is_empty(), "stderr must stay empty in --json mode: {}", out.stderr);
        json_strict::parse_strict(out.stdout.as_bytes()).expect("stdout must be strict JSON")
    }

    #[test]
    fn check_health_json_healthy_exits_zero() {
        let skill = TempSkill::new("healthy");
        skill.write_status(&healthy_status());
        let out = status_json_health(&skill);
        assert_eq!(out.exit_code, EXIT_OK);
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["health"], "healthy");
        assert_eq!(doc["schema"], 1);
        assert_eq!(doc["schema_version"], 1);
        assert_eq!(doc["watcher"], "running");
        assert_eq!(doc["level"], "OK");
        assert_eq!(doc["error"], Value::Null);
        assert_eq!(doc["meters"][0]["name"], "Codex");
        assert_eq!(doc["meters"][0]["live"], true);
        assert_eq!(doc["meters"][1]["name"], "Gemini");
        assert_eq!(doc["meters"][1]["live"], false);
        assert!(doc.get("error_code").is_none());
    }

    #[test]
    fn check_health_json_matches_library_outcome() {
        let skill = TempSkill::new("parity");
        skill.write_status(&healthy_status());
        let out = status_json_health(&skill);
        let now = status::parse_zoned_iso(NOW_ISO).unwrap();
        let lib = status::run_status(&skill.path, now, true);
        assert_eq!(out.exit_code, lib.exit_code);
        assert_eq!(assert_pure_ascii_json(&out), lib.json_output);
    }

    #[test]
    fn check_health_json_degraded_unicode_error_exits_one_and_round_trips() {
        let skill = TempSkill::new("degraded");
        let mut status = healthy_status();
        status["error"] = json!(UNICODE_ERROR);
        status["meters"]["\u{fc}berwatch"] = json!({"ok": false, "error": "\u{2716} keine Verbindung"});
        skill.write_status(&status);

        let out = status_json_health(&skill);
        assert_eq!(out.exit_code, EXIT_ERROR);
        // Escapes are lowercase \uXXXX with surrogate pairs above the BMP (Python ensure_ascii).
        for escaped in [r"\u00fc", r"\u2014", r"\u65e5", r"\ud83d\ude00", r"\u2716"] {
            assert!(out.stdout.contains(escaped), "missing {escaped} in:\n{}", out.stdout);
        }
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["health"], "degraded");
        assert_eq!(doc["error"], UNICODE_ERROR);
        let names: Vec<&str> = doc["meters"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|m| m["source"].as_str())
            .collect();
        assert!(names.contains(&"\u{fc}berwatch"));
        let uber = doc["meters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["source"] == "\u{fc}berwatch")
            .unwrap();
        assert_eq!(uber["note"], "\u{2716} keine Verbindung");
        assert_eq!(uber["live"], false);
    }

    #[test]
    fn check_health_json_stale_exits_one_with_escaped_middle_dot() {
        let skill = TempSkill::new("stale");
        let mut status = healthy_status();
        status["updated_at"] = json!("2026-12-04T15:00:00+00:00");
        status["snapshot_at"] = json!("2026-12-04T15:00:00+00:00");
        skill.write_status(&status);

        let out = status_json_health(&skill);
        assert_eq!(out.exit_code, EXIT_ERROR);
        assert!(out.stdout.contains(r"\u00b7"));
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["health"], "stale");
        assert_eq!(doc["watcher"], "not running");
        assert_eq!(doc["snapshot_text"], "Older watcher snapshot \u{b7} updated 2 h ago");
    }

    #[test]
    fn check_health_json_unknown_without_timestamp_exits_one() {
        let skill = TempSkill::new("unknown");
        let mut status = healthy_status();
        status.as_object_mut().unwrap().remove("updated_at");
        skill.write_status(&status);
        let out = status_json_health(&skill);
        assert_eq!(out.exit_code, EXIT_ERROR);
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["health"], "unknown");
    }

    #[test]
    fn check_health_json_missing_or_malformed_files_exit_one() {
        let skill = TempSkill::new("missing");
        let out = status_json_health(&skill);
        assert_eq!(out.exit_code, EXIT_ERROR);
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["health"], "unknown");
        assert_eq!(doc["error_code"], "status_missing");

        fs::write(skill.status_path(), b"{\"level\": \"OK\",").unwrap();
        let bad = status_json_health(&skill);
        assert_eq!(bad.exit_code, EXIT_ERROR);
        assert_eq!(assert_pure_ascii_json(&bad)["error_code"], "status_malformed");

        let gone = skill.path.join("no-such-dir-\u{e9}");
        let gone_arg = gone.to_string_lossy().into_owned();
        let none = run(&["status", "--json", "--check-health", "--skill-dir", &gone_arg, "--now", NOW_ISO]);
        assert_eq!(none.exit_code, EXIT_ERROR);
        assert_eq!(assert_pure_ascii_json(&none)["error_code"], "skill_dir_missing");
    }

    #[test]
    fn plain_json_without_check_health_stays_exit_zero_and_ascii() {
        let skill = TempSkill::new("plain");
        let mut status = healthy_status();
        status["error"] = json!(UNICODE_ERROR);
        skill.write_status(&status);
        let dir = skill.dir_arg();
        let out = run(&["status", "--json", "--skill-dir", &dir, "--now", NOW_ISO]);
        assert_eq!(out.exit_code, EXIT_OK);
        let doc = assert_pure_ascii_json(&out);
        assert!(doc.get("health").is_none());
        assert!(doc.get("ok").is_none());
        assert_eq!(doc["error"], UNICODE_ERROR);

        fs::remove_file(skill.status_path()).unwrap();
        let miss = run(&["status", "--json", "--skill-dir", &dir, "--now", NOW_ISO]);
        assert_eq!(miss.exit_code, EXIT_OK);
        assert!(assert_pure_ascii_json(&miss).get("error_code").is_none());
    }

    #[test]
    fn human_output_is_unchanged_raw_utf8() {
        let skill = TempSkill::new("human");
        let mut status = healthy_status();
        status["error"] = json!(UNICODE_ERROR);
        skill.write_status(&status);
        let dir = skill.dir_arg();
        let now = status::parse_zoned_iso(NOW_ISO).unwrap();

        let health = run(&["status", "--check-health", "--skill-dir", &dir, "--now", NOW_ISO]);
        assert_eq!(health.exit_code, EXIT_ERROR);
        assert!(health.stderr.is_empty());
        let lib = status::run_status(&skill.path, now, true);
        assert_eq!(health.stdout, format!("{}\n", lib.text_output));
        assert!(health.stdout.contains("Health: degraded"));
        assert!(health.stdout.contains(&format!("Problem: {UNICODE_ERROR}")));
        assert!(!health.stdout.contains(r"\u"));

        let plain = run(&["status", "--skill-dir", &dir, "--now", NOW_ISO]);
        assert_eq!(plain.exit_code, EXIT_OK);
        let lib_plain = status::run_status(&skill.path, now, false);
        assert_eq!(plain.stdout, format!("{}\n", lib_plain.text_output));
        assert!(!plain.stdout.contains("Health:"));
        assert!(plain.stdout.starts_with("Level: OK | watcher running\n"));
    }

    #[test]
    fn invalid_args_json_is_ascii_and_round_trips() {
        let out = run(&["status", "--json", "--b\u{f6}gus"]);
        assert_eq!(out.exit_code, EXIT_INVALID_ARGS);
        assert!(out.stdout.contains(r"\u00f6"));
        let doc = assert_pure_ascii_json(&out);
        assert_eq!(doc["ok"], false);
        assert_eq!(doc["error"]["code"], "invalid_arguments");
        assert_eq!(doc["error"]["message"], "unknown option for status: --b\u{f6}gus");

        let text = run(&["status", "--b\u{f6}gus"]);
        assert_eq!(text.exit_code, EXIT_INVALID_ARGS);
        assert!(text.stdout.is_empty());
        assert!(text.stderr.contains("--b\u{f6}gus"));
    }
}
