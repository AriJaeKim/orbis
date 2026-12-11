//! Run one Fleet Watch command and read its JSON: no shell, no console window, a bounded time and a bounded
//! output size. Failures come back as fixed `ShellError` codes; stderr is discarded, never shown.

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::contract::{ShellError, ShellErrorCode};

/// How long each command may run and how much stdout it may print.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub timeout: Duration,
    pub max_stdout_bytes: usize,
}

/// `fleet-watch status --json`: one snapshot read, well under the watcher's poll interval.
pub const STATUS_LIMITS: Limits = Limits { timeout: Duration::from_secs(15), max_stdout_bytes: 1024 * 1024 };
/// `fleet-watch license --json`: one signature check.
pub const LICENSE_LIMITS: Limits = Limits { timeout: Duration::from_secs(10), max_stdout_bytes: 64 * 1024 };
/// `fleet-watch diagnostics --export`: bounded file reads and one zip write.
pub const EXPORT_LIMITS: Limits = Limits { timeout: Duration::from_secs(60), max_stdout_bytes: 256 * 1024 };
/// How often a running child is checked for exit.
const POLL_EVERY: Duration = Duration::from_millis(25);
/// How long to wait for the stdout reader after the child exits.
const READER_GRACE: Duration = Duration::from_secs(2);
/// Isolated, no bytecode, UTF-8: the flags every Fleet Watch script is documented to run with.
#[cfg(test)]
pub const PYTHON_FLAGS: &[&str] = &["-I", "-B", "-X", "utf8"];
/// Windows CREATE_NO_WINDOW: the child gets no console window of its own.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The interpreter and script arguments for one Fleet Watch script.
#[cfg(test)]
pub fn python_args(script: &Path, args: &[OsString]) -> Vec<OsString> {
    let mut out: Vec<OsString> = PYTHON_FLAGS.iter().map(OsString::from).collect();
    out.push(script.as_os_str().to_owned());
    out.extend(args.iter().cloned());
    out
}

/// Run `program args...` directly (argument vector, never a shell) and parse its stdout as JSON.
pub fn run_json(program: &OsString, args: &[OsString], limits: Limits) -> Result<Value, ShellError> {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|e| {
        ShellError::new(if e.kind() == std::io::ErrorKind::NotFound {
            ShellErrorCode::CommandUnavailable
        } else {
            ShellErrorCode::CommandFailed
        })
    })?;
    let mut stdout = child.stdout.take().ok_or_else(|| ShellError::new(ShellErrorCode::Internal))?;
    let cap = limits.max_stdout_bytes;
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        // Keep the first cap+1 bytes and drain the rest, so a chatty child never blocks on a full pipe.
        let mut kept = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut over = false;
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) if !over => {
                    kept.extend_from_slice(&chunk[..n]);
                    if kept.len() > cap {
                        kept.truncate(cap + 1);
                        over = true;
                    }
                }
                Ok(_) => {}
            }
        }
        let _ = tx.send(kept);
    });

    let deadline = Instant::now() + limits.timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ShellError::new(ShellErrorCode::Timeout));
            }
            Ok(None) => thread::sleep(POLL_EVERY),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ShellError::new(ShellErrorCode::CommandFailed));
            }
        }
    };
    let out = rx.recv_timeout(READER_GRACE).map_err(|_| ShellError::new(ShellErrorCode::Timeout))?;
    if out.len() > cap {
        return Err(ShellError::new(ShellErrorCode::OutputTooLarge));
    }
    if !status.success() {
        return Err(ShellError::new(ShellErrorCode::CommandFailed));
    }
    serde_json::from_slice(&out).map_err(|_| ShellError::new(ShellErrorCode::InvalidJson))
}

// ---------------------------------------------------------------------------------------------- locations

/// Overrides, read from the environment: the usage-ledger skill folder and the Python interpreter.
pub const SKILL_DIR_ENV: &str = "FLEET_WATCH_SKILL_DIR";
#[cfg(test)]
pub const PYTHON_ENV: &str = "FLEET_WATCH_PYTHON";
/// The user configuration folder and default relative data directory.
const CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";
const DEFAULT_CONFIG_DIR: &str = ".claude";
const SKILL_SUBDIR: [&str; 2] = ["skills", "usage-ledger"];
/// The daemon endpoint record inside a skill folder; its presence marks a native `fw-daemon` install.
pub const LOCAL_API_SUBPATH: [&str; 2] = ["daemon", "local-api.json"];
pub const LICENSE_FILE: &str = "license.json";
pub const CONFIG_FILE: &str = "config.json";
/// Largest config.json read.
pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

pub fn join(base: &Path, parts: &[&str]) -> PathBuf {
    parts.iter().fold(base.to_path_buf(), |p, part| p.join(part))
}

fn non_empty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|v| !v.is_empty())
}

/// The user's home folder from the environment (USERPROFILE on Windows, else HOME).
pub fn home_dir(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let keys: &[&str] = if cfg!(windows) { &["USERPROFILE", "HOME"] } else { &["HOME"] };
    keys.iter().find_map(|k| non_empty(env(k))).map(PathBuf::from)
}

/// Locate the Fleet Watch data directory, including existing installations:
/// $FLEET_WATCH_SKILL_DIR, else $CLAUDE_CONFIG_DIR/skills/usage-ledger, else ~/.claude/skills/usage-ledger.
pub fn skill_dir_candidate(env: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    if let Some(dir) = non_empty(env(SKILL_DIR_ENV)) {
        return Some(PathBuf::from(dir));
    }
    let config = non_empty(env(CONFIG_DIR_ENV))
        .map(PathBuf::from)
        .or_else(|| home_dir(env).map(|h| h.join(DEFAULT_CONFIG_DIR)))?;
    Some(join(&config, &SKILL_SUBDIR))
}

/// The data folder when a daemon endpoint, saved status or configuration is present.
pub fn skill_dir(env: &dyn Fn(&str) -> Option<OsString>) -> Result<PathBuf, ShellError> {
    skill_dir_candidate(env)
        .filter(|dir| join(dir, &LOCAL_API_SUBPATH).is_file() || dir.join("daemon/status.json").is_file() || dir.join(CONFIG_FILE).is_file())
        .ok_or_else(|| ShellError::new(ShellErrorCode::SkillDirMissing))
}

/// The interpreter: $FLEET_WATCH_PYTHON, else `python` on Windows and `python3` elsewhere (found on PATH).
#[cfg(test)]
pub fn python(env: &dyn Fn(&str) -> Option<OsString>) -> OsString {
    non_empty(env(PYTHON_ENV)).unwrap_or_else(|| OsString::from(if cfg!(windows) { "python" } else { "python3" }))
}

/// The process environment as the lookups above take it.
pub fn process_env(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> = pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn skill_dir_precedence() {
        let explicit = env_of(&[(SKILL_DIR_ENV, "/opt/fw"), (CONFIG_DIR_ENV, "/cfg"), ("HOME", "/h"), ("USERPROFILE", "/h")]);
        assert_eq!(skill_dir_candidate(&explicit), Some(PathBuf::from("/opt/fw")));
        let config = env_of(&[(SKILL_DIR_ENV, ""), (CONFIG_DIR_ENV, "/cfg"), ("HOME", "/h"), ("USERPROFILE", "/h")]);
        assert_eq!(skill_dir_candidate(&config), Some(join(Path::new("/cfg"), &SKILL_SUBDIR)));
        let home = env_of(&[("HOME", "/h"), ("USERPROFILE", "/h")]);
        assert_eq!(skill_dir_candidate(&home), Some(join(Path::new("/h"), &[".claude", "skills", "usage-ledger"])));
        assert_eq!(skill_dir_candidate(&env_of(&[])), None);
    }

    #[test]
    fn missing_install_is_a_fixed_error() {
        let env = env_of(&[(SKILL_DIR_ENV, "/definitely/not/a/fleet/watch/install")]);
        assert_eq!(skill_dir(&env).unwrap_err().code, ShellErrorCode::SkillDirMissing);
    }

    #[test]
    fn skill_dir_accepts_native_daemon_install_without_python_scripts() {
        let dir = std::env::temp_dir().join(format!("fw-runner-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("daemon")).unwrap();
        std::fs::write(dir.join("daemon").join("local-api.json"), b"{}").unwrap();
        let env = env_of(&[(SKILL_DIR_ENV, &dir.to_string_lossy())]);
        assert_eq!(skill_dir(&env).unwrap(), dir);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn python_override() {
        assert_eq!(python(&env_of(&[(PYTHON_ENV, "py3x")])), OsString::from("py3x"));
        let default = python(&env_of(&[]));
        assert!(default == "python" || default == "python3");
    }

    #[test]
    fn python_args_never_join_into_a_shell_string() {
        let args = python_args(Path::new("s.py"), &[OsString::from("status"), OsString::from("a b; rm -rf x")]);
        assert_eq!(args.len(), PYTHON_FLAGS.len() + 3);
        assert_eq!(args.last().unwrap(), "a b; rm -rf x");
    }

    #[test]
    fn missing_worker_is_unavailable() {
        let err = run_json(&OsString::from("fleet-watch-no-such-program-xyz"), &[], STATUS_LIMITS).unwrap_err();
        assert_eq!(err.code, ShellErrorCode::CommandUnavailable);
    }

    /// The real interpreter, or None to skip a test on a machine without one.
    fn interpreter() -> Option<OsString> {
        let py = python(&process_env);
        let probe = run_json(&py, &[OsString::from("-c"), OsString::from("print(1)")], LICENSE_LIMITS);
        probe.is_ok().then_some(py)
    }

    fn run_code(code: &str, limits: Limits) -> Option<Result<Value, ShellError>> {
        let py = interpreter()?;
        let args = vec![OsString::from("-I"), OsString::from("-c"), OsString::from(code)];
        Some(run_json(&py, &args, limits))
    }

    #[test]
    fn reads_json_and_maps_failures() {
        let Some(ok) = run_code("import json; print(json.dumps({'schema': 1}))", STATUS_LIMITS) else { return };
        assert_eq!(ok.unwrap()["schema"], 1);
        let bad = run_code("print('not json')", STATUS_LIMITS).unwrap();
        assert_eq!(bad.unwrap_err().code, ShellErrorCode::InvalidJson);
        let failed = run_code("import sys; print('{}'); sys.stderr.write('secret C:/x'); sys.exit(3)", STATUS_LIMITS).unwrap();
        assert_eq!(failed.unwrap_err().code, ShellErrorCode::CommandFailed);
    }

    #[test]
    fn bounds_time_and_output() {
        let quick = Limits { timeout: Duration::from_millis(400), max_stdout_bytes: 1024 };
        let Some(slow) = run_code("import time; time.sleep(30)", quick) else { return };
        assert_eq!(slow.unwrap_err().code, ShellErrorCode::Timeout);
        let big = run_code("print('x' * 100000)", quick).unwrap();
        assert_eq!(big.unwrap_err().code, ShellErrorCode::OutputTooLarge);
    }
}
