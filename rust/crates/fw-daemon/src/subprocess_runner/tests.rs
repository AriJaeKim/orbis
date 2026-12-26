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
