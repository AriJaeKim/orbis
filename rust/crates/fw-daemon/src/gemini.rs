//! Gemini quota from the dedicated Antigravity CLI usage subcommand.
//! Older builds that only support print-mode prompts are left alone.
use crate::{clock::Zone, storage};
use fw_meters::{
    ChildGuard, MAX_QUOTA_RESPONSE_BYTES, Meter, MeterError, MeterLimits, MeterSource,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

#[cfg(test)]
use crate::ports::cadence::CLI_CADENCE_S;
/// Slightly above the CLI's own print timeout, so it ends cleanly first.
const CLI_TIMEOUT: Duration = Duration::from_secs(65);
const QUOTA_MAX_AGE: Duration = Duration::from_secs(60);
/// For the background meter only: a cold antivirus scan or the first launch after an
/// update can exceed 5 s. Request paths pass their own shorter limit.
const HELP_TIMEOUT: Duration = Duration::from_secs(30);
const HELP_MAX_BYTES: usize = 4 * 1024 * 1024;
/// Consecutive failed runs before the probe backs off.
const BACKOFF_THRESHOLD: u32 = 2;
const BACKOFF_S: f64 = 1800.0;
const STATE_SCHEMA_VERSION: u64 = 2;
const STATE_MAX_BYTES: usize = 1024 * 1024;

mod diagnostics;
use diagnostics::StderrTail;

const BACKOFF_REASONS: [&str; 3] = ["cli_timeout", "cli_failed", "cli_output_overflow"];

pub(crate) use crate::ports::cadence::cadence;

fn reason(code: &str) -> Value {
    json!({ "reason": code })
}

fn existing_file(path: PathBuf) -> Option<PathBuf> {
    (path.is_absolute() && path.is_file()).then_some(path)
}

/// The agy binary: `$AGY_BIN` when set (and nothing else then), otherwise the
/// Windows install under `%LOCALAPPDATA%`, then absolute PATH directories.
fn cli_path_from(
    agy_bin: Option<OsString>,
    local_app_data: Option<OsString>,
    path: Option<OsString>,
) -> Option<PathBuf> {
    if let Some(explicit) = agy_bin {
        let text = explicit.to_string_lossy();
        let trimmed = text.trim();
        return (!trimmed.is_empty())
            .then(|| existing_file(PathBuf::from(trimmed)))
            .flatten();
    }
    if !cfg!(windows) {
        return None;
    }
    local_app_data
        .and_then(|local| existing_file(PathBuf::from(local).join("agy/bin/agy.exe")))
        .or_else(|| env::split_paths(&path?).find_map(|dir| existing_file(dir.join("agy.exe"))))
}

#[cfg(target_os = "macos")]
fn macos_cli_path(explicit: Option<OsString>, path: Option<OsString>) -> Option<PathBuf> {
    if explicit.is_some() {
        return cli_path_from(explicit, None, None);
    }
    let crate::web_host_routes::ResolvedCliTarget::Direct(exe) =
        crate::web_host_routes::resolve_cli_target("agy", path.as_deref())?;
    Some(exe)
}

pub(crate) fn cli_path() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    return macos_cli_path(env::var_os("AGY_BIN"), env::var_os("PATH"));
    #[cfg(not(target_os = "macos"))]
    cli_path_from(
        env::var_os("AGY_BIN"),
        env::var_os("LOCALAPPDATA"),
        env::var_os("PATH"),
    )
}

/// Where the Python collector keeps what it learned about each agy binary.
fn state_file_from(
    local_app_data: Option<OsString>,
    xdg_state: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let set = |v: Option<OsString>| v.filter(|s| !s.is_empty()).map(PathBuf::from);
    match set(local_app_data).or_else(|| set(xdg_state)) {
        Some(base) => Some(
            base.join("claude-usage-watch")
                .join("gemini_cli_state.json"),
        ),
        None => Some(
            set(home)?
                .join(".claude-usage-watch")
                .join("gemini_cli_state.json"),
        ),
    }
}

fn state_file() -> Option<PathBuf> {
    state_file_from(
        env::var_os("LOCALAPPDATA"),
        env::var_os("XDG_STATE_HOME"),
        env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")),
    )
}

/// One build of the CLI: a replaced binary is checked again from scratch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    path: PathBuf,
    mtime_ns: u128,
    size: u64,
}

impl Identity {
    pub(crate) fn of(exe: &Path) -> Option<Self> {
        let meta = fs::metadata(exe).ok()?;
        Some(Self {
            path: exe.to_path_buf(),
            mtime_ns: meta
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_nanos(),
            size: meta.len(),
        })
    }

    /// The key the Python collector files this binary under (`os.path.normcase`).
    fn key(&self) -> String {
        let text = self.path.to_string_lossy();
        if cfg!(windows) {
            text.replace('/', "\\").to_lowercase()
        } else {
            text.into_owned()
        }
    }
}

/// The reason the Python collector recorded for not running this same binary now:
/// a rejection, or a failure back-off that has not run out.
fn recorded_block(state: &Value, id: &Identity, now: f64) -> Option<&'static str> {
    let entry = state["entries"][id.key()].as_object()?;
    let same = entry
        .get("mtime_ns")
        .and_then(Value::as_u64)
        .map(u128::from)
        == Some(id.mtime_ns)
        && entry.get("size").and_then(Value::as_u64) == Some(id.size);
    if !same {
        return None;
    }
    // An older schema could record a false rejection; only the current one counts.
    if state["version"].as_u64() == Some(STATE_SCHEMA_VERSION)
        && entry.get("rejected") == Some(&Value::Bool(true))
    {
        return Some("cli_not_slash_command");
    }
    let until = entry.get("backoff_until").and_then(Value::as_f64)?;
    let why = entry.get("backoff_reason").and_then(Value::as_str)?;
    let why = BACKOFF_REASONS.into_iter().find(|r| *r == why)?;
    (until - now > 0.0 && until - now <= BACKOFF_S + 60.0).then_some(why)
}

fn supports_usage_subcommand(help: &str) -> bool {
    help.contains("--output-format")
        && help
            .lines()
            .skip_while(|line| line.trim_end() != "Available subcommands:")
            .skip(1)
            .take_while(|line| line.starts_with([' ', '\t']))
            .any(|line| line.split_whitespace().next() == Some("usage"))
}

/// Normalized quota and optional account identifier from official `agy usage --output-format json`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsageReport {
    gemini: Option<Meter>,
    claude: Option<Meter>,
    pub(crate) account: Option<String>,
}

/// The two ways the collector touches the CLI, so tests can stand in for it.
pub(crate) trait Cli {
    /// Run `--help`: whether it exited 0, and its stdout and stderr together.
    fn help(&mut self, exe: &Path) -> Result<(bool, String), &'static str>;
    /// Run `agy usage --output-format json` and normalize its answer.
    fn usage(&mut self, exe: &Path, now: f64) -> Result<UsageReport, MeterError>;
    /// What the last failed run looked like, once.
    fn take_diagnostics(&mut self) -> Option<Value> {
        None
    }
}

impl Cli for SystemCli {
    fn help(&mut self, exe: &Path) -> Result<(bool, String), &'static str> {
        self.diagnostics = None;
        if !is_valid_cli_executable(exe) {
            return Err("cli_unavailable");
        }
        let mut command = agy_command(exe);
        crate::t3_provider::discover("agy", None).map_err(|_| "cli_unavailable")?;
        command.arg("--help");
        let (started, stderr) = (Instant::now(), StderrTail::default());
        let result = command_output(command, self.help_timeout, true, HELP_MAX_BYTES, &stderr);
        let error = match &result {
            Ok((true, _)) => None,
            Ok((false, _)) => Some("cli_failed"),
            Err(why) => Some(*why),
        };
        self.diagnostics =
            error.map(|why| diagnostics::failure(exe, "help", why, started, &stderr));
        let (ok, output) = result?;
        Ok((ok, String::from_utf8_lossy(&output).into_owned()))
    }

    fn usage(&mut self, exe: &Path, now: f64) -> Result<UsageReport, MeterError> {
        self.diagnostics = None;
        if !now.is_finite() || !(1.0..=253_402_300_799.0).contains(&now) {
            return Err(MeterError::InvalidClock);
        }
        if !is_valid_cli_executable(exe) {
            return Err(MeterError::Unavailable);
        }
        let mut command = agy_command(exe);
        command.args(["usage", "--output-format", "json"]);
        let (started, stderr) = (Instant::now(), StderrTail::default());
        let result =
            crate::t3_provider::configure_auth_only(&mut command, "agy", self.quota.as_ref())
                .map_err(|_| MeterError::Unavailable)
                .and_then(|_home| run_usage(command, now, &stderr));
        self.diagnostics = result
            .as_ref()
            .err()
            .map(|why| diagnostics::failure(exe, "usage", &why.to_string(), started, &stderr));
        result
    }

    fn take_diagnostics(&mut self) -> Option<Value> {
        self.diagnostics.take()
    }
}

#[derive(Deserialize)]
struct UsageEnvelope {
    status: Option<String>,
    finished_reason: Option<String>,
    num_turns: Option<u64>,
    conversation_id: Option<String>,
    usage: Option<ZeroUsage>,
    command: Option<EnvelopeCommand>,
}

impl UsageEnvelope {
    fn is_usage_command(&self) -> bool {
        self.num_turns == Some(0)
            && self
                .conversation_id
                .as_deref()
                .unwrap_or_default()
                .is_empty()
            && self.usage.as_ref().is_some_and(ZeroUsage::is_zero)
            && self.command.as_ref().and_then(|cmd| cmd.name.as_deref()) == Some("usage")
    }
}

#[derive(Deserialize)]
struct ZeroUsage {
    total_tokens: Option<u64>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    thinking_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
}

impl ZeroUsage {
    fn is_zero(&self) -> bool {
        self.total_tokens == Some(0)
            && [
                self.input_tokens,
                self.output_tokens,
                self.thinking_tokens,
                self.cache_read_tokens,
            ]
            .into_iter()
            .flatten()
            .all(|n| n == 0)
    }
}

#[cfg(test)]
mod diagnostics_tests;
include!("gemini/command.rs");

#[cfg(test)]
mod tests {
    include!("gemini/tests.rs");

    #[cfg(any(unix, windows))]
    #[test]
    fn command_output_rejects_oversized_stalling_cli_promptly() {
        use std::io::{self, Write};

        const MODE_ENV: &str = "FW_TEST_GEMINI_OUTPUT_MODE";
        if let Ok(mode) = env::var(MODE_ENV) {
            if mode == "stdout" {
                io::stdout().write_all(&[b'x'; 2048]).unwrap();
            } else if mode == "stderr" {
                io::stderr().write_all(&[b'x'; 2048]).unwrap();
            } else {
                io::stdout().write_all(&[b'x'; 768]).unwrap();
                io::stderr().write_all(&[b'x'; 768]).unwrap();
            }
            io::stdout().flush().unwrap();
            io::stderr().flush().unwrap();
            thread::sleep(Duration::from_secs(12));
            return;
        }

        for (mode, merge_stderr) in [
            ("stdout", false),
            ("stderr", true),
            ("combined", true),
            ("stderr", false),
            ("combined", false),
        ] {
            let mut command = Command::new(env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "gemini::tests::command_output_rejects_oversized_stalling_cli_promptly",
                    "--nocapture",
                ])
                .env(MODE_ENV, mode);
            let start = Instant::now();
            let result = command_output(
                command,
                Duration::from_secs(6),
                merge_stderr,
                1024,
                &StderrTail::default(),
            );
            assert_eq!(
                result,
                Err("cli_output_overflow"),
                "{mode}, merge_stderr={merge_stderr}"
            );
            assert!(
                start.elapsed() < Duration::from_secs(3),
                "{mode}, merge_stderr={merge_stderr}"
            );
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn command_output_timeout_reaps_the_process_tree() {
        use std::fs::TryLockError;

        const DIR_ENV: &str = "FW_TEST_GEMINI_PROCESS_TREE_DIR";
        const GRANDCHILD_ENV: &str = "FW_TEST_GEMINI_GRANDCHILD";
        let test_command = || {
            let mut cmd = Command::new(env::current_exe().unwrap());
            cmd.args([
                "--exact",
                "gemini::tests::command_output_timeout_reaps_the_process_tree",
            ]);
            cmd
        };
        if let Some(dir) = env::var_os(DIR_ENV).map(PathBuf::from) {
            if env::var_os(GRANDCHILD_ENV).is_some() {
                let lock = fs::File::options()
                    .read(true)
                    .write(true)
                    .open(dir.join("lock"))
                    .unwrap();
                lock.lock().unwrap();
                fs::write(dir.join("ready"), []).unwrap();
                thread::sleep(Duration::from_secs(12));
                return;
            }
            let mut child = test_command().env(GRANDCHILD_ENV, "1").spawn().unwrap();
            let _ = child.wait();
            return;
        }

        let dir = temp_root("fw-gemini-tree");
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(dir.join("lock"))
            .unwrap();
        let mut command = test_command();
        command.env(DIR_ENV, &dir);
        let result = command_output(
            command,
            Duration::from_secs(3),
            false,
            HELP_MAX_BYTES,
            &StderrTail::default(),
        );
        assert!(
            dir.join("ready").is_file(),
            "grandchild did not acquire its lock"
        );
        assert_eq!(result, Err("cli_timeout"));

        // The OS releases the lock when the grandchild exits, even if its PID is still a zombie.
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            match lock.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(20));
                }
                Err(err) => panic!("grandchild lock was not released after timeout: {err}"),
            }
        }
        drop(lock);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod window_tests;

include!("gemini/meter.rs");
