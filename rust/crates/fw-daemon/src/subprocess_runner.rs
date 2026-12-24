//! Safe, cross-platform subprocess [`AgentRunner`] with process-tree termination, bounded
//! pipe drain, bounded UTF-8 capture, dedicated stdin writer thread, explicit cancellation,
//! and timeout enforcement.
#![forbid(unsafe_code)]

use crate::runner::{CommandPlan, PermissionMode};
use fw_meters::{STOP_GRACE_MS, STOP_POLL_MS, SURVIVOR_SETTLE_MS};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

mod agy_verify;
mod capture;
pub(crate) use capture::{carry_survivor_note, with_survivor_note};
mod config;
mod env;
pub(crate) use env::resolve_bare_program_in_path;
#[cfg(test)]
pub(crate) use env::build_child_env;
mod lifecycle;
mod redaction;
mod runner;

/// Hard per-stream capture limit (256 KiB each for stdout and stderr).
pub const MAX_CAPTURE_BYTES: usize = 256 * 1024;

/// Default wall-clock timeout for a delegated subprocess run (`0` = unlimited / no timeout).
pub const DEFAULT_TIMEOUT_MS: u64 = 0;

/// Default cap on retained finished runs in memory (oldest finished runs are evicted).
pub const MAX_RETAINED_FINISHED_RUNS: usize = 64;

/// Maximum grace period spent draining stdout/stderr pipes after the direct child exits or is
/// killed, preventing a surviving grandchild holding inherited pipes from hanging completion.
pub const PIPE_DRAIN_GRACE_MS: u64 = 250;

/// Maximum wall-clock wait inside [`SubprocessAgentRunner::cancel`] and [`Drop`] so neither
/// can ever hang the single-threaded daemon loop.
pub const CANCEL_WAIT_DEADLINE_MS: u64 = 2_000;

/// Longest graceful cancel: grace period, settle time, one late poll in each, pipe drain.
const GRACEFUL_CANCEL_MAX_MS: u64 =
    STOP_GRACE_MS + SURVIVOR_SETTLE_MS + 2 * STOP_POLL_MS + PIPE_DRAIN_GRACE_MS;
const _: () = assert!(GRACEFUL_CANCEL_MAX_MS < CANCEL_WAIT_DEADLINE_MS);

/// When [`SubprocessAgentRunner::cancel`] kills the tree itself because the monitor thread
/// has not taken the child by then.
const CANCEL_FORCE_AFTER_MS: u64 = STOP_GRACE_MS + PIPE_DRAIN_GRACE_MS;

/// Idle reap timeout in seconds (2 minutes) for resumable provider subprocesses
/// (`claude`, `codex`, `antigravity`/`agy`) that hold a persisted session ID (`#49083`).
pub const RESUMABLE_IDLE_REAP_SECS: u64 = 120;

/// Idle reap timeout in seconds (30 minutes) for non-resumable provider subprocesses or
/// runs without a persisted session ID (`#49083`).
pub const NON_RESUMABLE_IDLE_REAP_SECS: u64 = 1800;

/// Environment key carrying a persisted provider session ID for resumable subprocesses.
pub const SESSION_ID_ENV_KEY: &str = "FW_SESSION_ID";

/// Strict default allowlist of external agent harness binaries.
pub const DEFAULT_ALLOWED_PROGRAMS: [&str; 5] = ["claude", "codex", "agy", "bonsai", "freehand"];

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READ_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_CHUNK_BYTES: usize = 4 * 1024;
const OUTPUT_QUEUE_CHUNKS: usize = 128;

fn prepare_delegate_env(
    plan: &CommandPlan,
    plan_env: &BTreeMap<String, String>,
    permission_mode: PermissionMode,
) -> BTreeMap<OsString, OsString> {
    let mut plan_env = plan_env.clone();
    plan_env
        .entry("FW_PERMISSION_MODE".to_owned())
        .or_insert_with(|| permission_mode.as_str().to_owned());
    plan_env
        .entry(fw_contract::tool_profile::TOOL_PROFILE_ENV.to_owned())
        .or_insert_with(|| crate::runner::mcp_tool_profile(permission_mode).to_owned());
    env::build_child_env(plan.provider, &plan_env, |key| std::env::var_os(key))
}

fn build_std_command(
    resolved_program: &Path,
    shim_script: Option<&Path>,
    plan: &CommandPlan,
    extra_leading_args: &[String],
    child_env: BTreeMap<OsString, OsString>,
) -> Command {
    let mut cmd = Command::new(resolved_program);
    cmd.args(shim_script)
        .args(extra_leading_args)
        .args(&plan.args)
        .stdin(if env::effective_stdin_prompt(plan).is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    if let Some(dir) = &plan.cwd {
        cmd.current_dir(dir);
    }
    cmd.envs(child_env);
    cmd
}

pub use capture::{truncate_utf8_bytes, truncate_utf8_str};
pub use config::{
    RunOutput, SubprocessRunnerConfig, can_resume_after_restart, idle_reap_timeout_secs,
    is_idle_reap_due,
};
pub(crate) use env::{canonicalize_allowed_executable, is_forbidden_shell_script};
pub use lifecycle::SubprocessAgentRunner;
pub(crate) use redaction::{redact_stream_line, sanitize_stream_text};

#[cfg(test)]
pub(crate) mod tests {
    use super::capture::*;
    use super::config::*;
    use super::env::*;
    use super::redaction::*;
    use super::*;
    use crate::runner::{
        AgentRunner, CancelOutcome, CommandPlan, CompletionEvent, CompletionSink, OutputChunk,
        OutputStream, PermissionMode, RunRequest, RunnerError,
    };
    use crate::threads::{DelegateState, MAX_SUMMARY_BYTES};
    use chrono::Utc;
    use fw_core::direct_cli_runner::CLAUDE_ENABLE_TOOL_SEARCH_ENV;
    use fw_meters::{ChildGuard, Survivors, kill_slot_and_report};
    use std::collections::HashMap;
    use std::ffi::{OsStr, OsString};
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    #[cfg(test)]
    mod capacity_and_cleanup;
    #[cfg(test)]
    mod env_and_idle_reap;
    #[cfg(test)]
    mod process_teardown;
    #[cfg(test)]
    mod redaction_and_utf8;
    #[cfg(test)]
    mod streaming_and_lifecycle;
    use streaming_and_lifecycle::{StreamEvent, StreamingSink};

    use crate::{
        runner::{
            AgentProvider, ChannelSink, RecordingSink, ServiceError, SessionService,
            StartDelegateRequest, build_command_plan,
        },
        storage::tests::temp_root,
        threads::{NewThread, ThreadStore},
    };
    use std::{
        collections::BTreeMap,
        env, fs,
        net::{TcpListener, TcpStream},
        sync::mpsc,
    };

    pub(crate) const HELPER_ENV: &str = "FW_TEST_SUBPROC_MODE";
    pub(crate) const GRANDCHILD_READY_ENV: &str = "FW_TEST_GRANDCHILD_READY";

    // Intentionally spawns an unwaited grandchild to verify process-tree kill and bounded pipe drain.
    #[allow(clippy::zombie_processes)]
    pub(super) fn spawn_grandchild_sleeper(ready_file: &str) {
        let exe = env::current_exe().expect("current test exe");
        let mut cmd = Command::new(exe);
        cmd.args([
            "--exact",
            "subprocess_runner::tests::helper_child",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_ENV, "grandchild_sleeper")
        .env(GRANDCHILD_READY_ENV, ready_file)
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let _child = cmd.spawn().expect("spawn grandchild sleeper");
    }

    pub(crate) fn wait_for_ready_port(path: &Path, timeout: Duration) -> u16 {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(raw) = fs::read_to_string(path)
                && let Ok(port) = raw.trim().parse::<u16>()
                && port > 0
            {
                return port;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for grandchild ready file {}",
                path.display()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    pub(crate) fn assert_port_closed_promptly(port: u16, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let addr = format!("127.0.0.1:{port}");
        loop {
            if TcpStream::connect(&addr).is_err() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "grandchild listening on {addr} survived termination"
            );
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Self-invoked deterministic test helper subprocess (zero external tools).
    #[test]
    fn helper_child() {
        let Ok(mode) = env::var(HELPER_ENV) else {
            return;
        };
        match mode.as_str() {
            "echo" => {
                let mut input = String::new();
                io::stdin().read_to_string(&mut input).unwrap();
                let mut out = io::stdout().lock();
                write!(out, "ECHO:{input}").unwrap();
                out.flush().unwrap();
                std::process::exit(0);
            }
            "echo_both" => {
                let mut input = String::new();
                io::stdin().read_to_string(&mut input).unwrap();
                let mut out = io::stdout().lock();
                let mut err = io::stderr().lock();
                write!(out, "STDOUT:\n{input}").unwrap();
                write!(err, "STDERR:\n{input}").unwrap();
                out.flush().unwrap();
                err.flush().unwrap();
                std::process::exit(0);
            }
            "fail" => {
                let mut err = io::stderr().lock();
                write!(err, "boom: simulated non-zero exit").unwrap();
                err.flush().unwrap();
                std::process::exit(42);
            }
            "oversized_utf8" => {
                let mut out = io::stdout().lock();
                // 4-byte UTF-8 ('🦀') + 3-byte UTF-8 ('中') repeated well past 256 KiB.
                let pattern = "🦀中éA\n";
                let mut written = 0usize;
                let target = MAX_CAPTURE_BYTES + 48 * 1024;
                while written < target {
                    out.write_all(pattern.as_bytes()).unwrap();
                    written += pattern.len();
                }
                out.flush().unwrap();
                std::process::exit(0);
            }
            "stream_gated" => {
                let mut gate =
                    TcpStream::connect(env::var("FW_TEST_STREAM_GATE").unwrap()).unwrap();
                let mut out = io::stdout().lock();
                writeln!(out, "\x1b[32mvisible\x1b[0m\x00\tline").unwrap();
                write!(out, "credential sk-\x1b[31mant-").unwrap();
                out.flush().unwrap();
                writeln!(out, "abcdefghijklmnop").unwrap();
                out.flush().unwrap();
                io::stderr()
                    .write_all(b"\x1b]0;hidden\nstill hidden\x07stderr ready\n")
                    .unwrap();
                gate.read_exact(&mut [0]).unwrap();
                write!(out, "final partial line").unwrap();
                out.flush().unwrap();
                std::process::exit(0);
            }
            "stream_oversized" => {
                let line = format!("{}🦀\n", "a".repeat(OUTPUT_CHUNK_BYTES - 1));
                let mut out = io::stdout().lock();
                let mut err = io::stderr().lock();
                for _ in 0..(MAX_CAPTURE_BYTES / line.len() + 12) {
                    out.write_all(line.as_bytes()).unwrap();
                    err.write_all(line.as_bytes()).unwrap();
                }
                out.flush().unwrap();
                err.flush().unwrap();
                std::process::exit(0);
            }
            "invalid_utf8" => {
                let mut out = io::stdout().lock();
                let invalid = [0xFFu8; 4096];
                out.write_all(&invalid).unwrap();
                out.flush().unwrap();
                std::process::exit(0);
            }
            "hang" => {
                let mut out = io::stdout().lock();
                writeln!(out, "READY").unwrap();
                out.flush().unwrap();
                for _ in 0..600 {
                    thread::sleep(Duration::from_millis(50));
                }
                std::process::exit(0);
            }
            "grandchild_sleeper" => {
                let listener = TcpListener::bind("127.0.0.1:0").expect("bind grandchild socket");
                let port = listener.local_addr().unwrap().port();
                if let Ok(ready_path) = env::var(GRANDCHILD_READY_ENV) {
                    let tmp = format!("{ready_path}.tmp");
                    fs::write(&tmp, format!("{port}\n")).unwrap();
                    let _ = fs::rename(&tmp, &ready_path);
                }
                // Keep `_listener`, stdout, and stderr open for 6 seconds.
                for _ in 0..120 {
                    thread::sleep(Duration::from_millis(50));
                }
                drop(listener);
                std::process::exit(0);
            }
            "spawn_grandchild_and_exit" => {
                let ready_file = env::var(GRANDCHILD_READY_ENV).expect("ready file env");
                spawn_grandchild_sleeper(&ready_file);
                let _ = wait_for_ready_port(Path::new(&ready_file), Duration::from_secs(4));
                let mut out = io::stdout().lock();
                writeln!(out, "PARENT_DONE").unwrap();
                out.flush().unwrap();
                std::process::exit(0);
            }
            "spawn_grandchild_and_hang" => {
                // Drain stdin first so parent's ChildGuard / Job Object assignment has completed.
                let mut buf = String::new();
                let _ = io::stdin().read_to_string(&mut buf);
                let ready_file = env::var(GRANDCHILD_READY_ENV).expect("ready file env");
                spawn_grandchild_sleeper(&ready_file);
                for _ in 0..200 {
                    thread::sleep(Duration::from_millis(50));
                }
                std::process::exit(0);
            }
            "dump_env" => {
                let mut pairs: Vec<(String, String)> = env::vars().collect();
                pairs.sort();
                let mut out = io::stdout().lock();
                for (k, v) in pairs {
                    writeln!(out, "{k}={v}").unwrap();
                }
                if env::var("OPENAI_API_KEY").as_deref() == Ok("sk-openai-codex-allowed") {
                    writeln!(out, "FW_TEST_OPENAI_MATCHED=true").unwrap();
                }
                out.flush().unwrap();
                std::process::exit(0);
            }
            "isolated_codex_child_env" => {
                // Spawn a real Codex child via SubprocessAgentRunner so the outer test can
                // verify that daemon secrets and cross-provider keys set on THIS parent
                // process are stripped while Codex-specific + FW_* keys pass through.
                let runner = SubprocessAgentRunner::with_config(
                    SubprocessRunnerConfig::default()
                        .with_timeout_ms(10_000)
                        .allow_executable_path(helper_exe()),
                );
                let (tx, rx) = mpsc::channel();
                let sink = Arc::new(ChannelSink::new(tx));
                let mut plan = helper_plan("dump_env", "check-env");
                plan.provider = AgentProvider::Codex;
                plan.env.insert("FW_RUN_ID".into(), "run-env-iso".into());
                plan.env.insert("FW_PROVIDER".into(), "codex".into());
                let req = RunRequest {
                    run_id: "run-env-iso".into(),
                    parent_thread_id: "thr-env".into(),
                    provider: AgentProvider::Codex,
                    model: "gpt-5.3-codex".into(),
                    prompt: "check-env".into(),
                    worktree: None,
                    permission_mode: PermissionMode::default(),
                };
                runner.start(&req, &plan, sink).unwrap();
                let ev = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                assert_eq!(ev.state, DelegateState::Completed);
                let child_out = runner.output("run-env-iso").unwrap();
                let mut out = io::stdout().lock();
                out.write_all(child_out.stdout.as_bytes()).unwrap();
                out.flush().unwrap();
                std::process::exit(0);
            }
            other => {
                let mut err = io::stderr().lock();
                let _ = writeln!(err, "unknown helper mode: {other}");
                std::process::exit(2);
            }
        }
    }

    pub(super) fn helper_exe() -> String {
        env::current_exe()
            .expect("current test exe")
            .to_string_lossy()
            .into_owned()
    }

    pub(crate) fn helper_plan(mode: &str, prompt: &str) -> CommandPlan {
        let mut env_map = BTreeMap::new();
        env_map.insert(HELPER_ENV.to_owned(), mode.to_owned());
        CommandPlan {
            provider: AgentProvider::Freehand,
            program: helper_exe(),
            args: vec![
                "--exact".into(),
                "subprocess_runner::tests::helper_child".into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
            cwd: None,
            env: env_map,
            stdin_prompt: Some(prompt.to_owned()),
        }
    }

    pub(super) fn sample_request(run_id: &str, prompt: &str) -> RunRequest {
        RunRequest {
            run_id: run_id.into(),
            parent_thread_id: "thr-parent".into(),
            provider: AgentProvider::Freehand,
            model: "claude-opus-4-6".into(),
            prompt: prompt.into(),
            worktree: None,
            permission_mode: PermissionMode::default(),
        }
    }

    pub(super) fn runner_for_helper(timeout_ms: u64) -> SubprocessAgentRunner {
        SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(timeout_ms)
                .allow_program(helper_exe()),
        )
    }

    #[test]
    fn subprocess_child_inherits_minimal_provider_env_and_drops_daemon_secrets() {
        // Spawn our helper with synthetic daemon & cross-provider secrets in its environment,
        // and have it spawn a Codex child via SubprocessAgentRunner to dump the child's env.
        let mut parent = Command::new(helper_exe());
        parent
            .args([
                "--exact",
                "subprocess_runner::tests::helper_child",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(HELPER_ENV, "isolated_codex_child_env")
            .env("DAEMON_LEAK_SECRET", "top-secret-daemon-value")
            .env("ANTHROPIC_API_KEY", "sk-ant-cross-provider")
            .env("GEMINI_API_KEY", "sk-gemini-cross-provider")
            .env("OPENAI_API_KEY", "sk-openai-codex-allowed");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            parent.creation_flags(0x0800_0000);
        }
        let output = parent.output().expect("run isolation parent helper");
        assert!(
            output.status.success(),
            "isolation helper failed: stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut child_env: Vec<(String, String)> = Vec::new();
        for line in stdout.lines() {
            if let Some((k, v)) = line.split_once('=')
                && !k.contains(' ')
            {
                child_env.push((k.to_owned(), v.to_owned()));
            }
        }
        let lookup = |name: &str| -> Option<String> {
            child_env
                .iter()
                .find(|(k, _)| {
                    if cfg!(windows) {
                        k.eq_ignore_ascii_case(name)
                    } else {
                        k == name
                    }
                })
                .map(|(_, v)| v.clone())
        };

        assert_eq!(
            lookup("FW_TEST_OPENAI_MATCHED").as_deref(),
            Some("true"),
            "Codex child must receive its own allowlisted provider key"
        );
        assert!(
            !stdout.contains("sk-openai-codex-allowed"),
            "captured stdout must redact the child's provider key"
        );
        assert_eq!(lookup("FW_RUN_ID").as_deref(), Some("run-env-iso"));
        assert_eq!(lookup("FW_PROVIDER").as_deref(), Some("codex"));
        assert!(
            lookup("DAEMON_LEAK_SECRET").is_none(),
            "daemon secret leaked into child env: {stdout}"
        );
        assert!(
            lookup("ANTHROPIC_API_KEY").is_none(),
            "Claude key leaked into Codex child env: {stdout}"
        );
        assert!(
            lookup("GEMINI_API_KEY").is_none(),
            "Agy key leaked into Codex child env: {stdout}"
        );
        assert!(
            lookup("CARGO_PKG_NAME").is_none(),
            "arbitrary parent env var leaked into child env: {stdout}"
        );
        assert!(
            !stdout.contains("top-secret-daemon-value")
                && !stdout.contains("sk-ant-cross-provider")
                && !stdout.contains("sk-gemini-cross-provider"),
            "forbidden secret value appeared in child env dump"
        );
    }

    #[test]
    fn default_delegate_timeout_is_unlimited_and_positive_override_enforces_timeout() {
        assert_eq!(DEFAULT_TIMEOUT_MS, 0);
        assert_eq!(SubprocessRunnerConfig::default().timeout_ms, 0);

        // (a) Default timeout_ms == 0 (unlimited) runs cleanly without timing out.
        let unlimited_runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default().allow_program(helper_exe()),
        );
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));
        let req = sample_request("run-unlimited-1", "hello unlimited");
        let plan = helper_plan("echo", "hello unlimited");
        unlimited_runner.start(&req, &plan, sink).unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("unlimited completion");
        assert_eq!(ev.state, DelegateState::Completed);
        let out = unlimited_runner.output("run-unlimited-1").expect("recorded output");
        assert!(!out.timed_out);
        assert!(out.stdout.contains("ECHO:hello unlimited"));

        // (b) Explicit positive timeout_ms still enforces the wall-clock timeout cleanly.
        let bounded_runner = runner_for_helper(200);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));
        let req = sample_request("run-bounded-1", "hang until timeout");
        let plan = helper_plan("hang", "hang until timeout");
        bounded_runner.start(&req, &plan, sink).unwrap();
        let ev = rx.recv_timeout(Duration::from_secs(5)).expect("timeout failure event");
        assert_eq!(ev.state, DelegateState::Failed);
        assert!(ev.summary.as_deref().unwrap_or("").contains("timed out after 200ms"));
        let out = bounded_runner.output("run-bounded-1").expect("recorded output");
        assert!(out.timed_out);
    }

    #[test]
    fn format_success_summary_extracts_final_codex_agent_message() {
        let jsonl = concat!(
            r#"{"type":"thread.started","thread_id":"thr_123"}"#, "\n",
            r#"{"type":"turn.started"}"#, "\n",
            r#"{"type":"item.completed","item":{"id":"item_1","type":"reasoning","text":"checking files"}}"#, "\n",
            r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"Draft status update"}}"#, "\n",
            r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Final verified summary: 3 checks passed."}}"#, "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}"#, "\n",
        );
        assert_eq!(
            format_success_summary(jsonl, false),
            "Final verified summary: 3 checks passed."
        );
        assert_eq!(
            format_success_summary("plain text output\n", false),
            "plain text output"
        );
    }
}
