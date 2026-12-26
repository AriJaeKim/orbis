//! Mockable delegate execution boundary (`AgentRunner`), explicit provider command-plan
//! builder (`claude`, `codex`, `agy`, `bonsai`, `freehand`), completion-event wakeup emission,
//! and [`SessionService`] coordinating [`crate::threads::ThreadStore`] with a runner.
#![forbid(unsafe_code)]

use std::process::{Command, Stdio};

mod cancel_watch;
mod command;
mod completion;
mod execution;
mod logs;
mod new_chat;
mod outage_sink;
mod prefix_gate;
mod request;
mod service;
mod structured;
mod stub;
pub(crate) mod targets;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use command::mcp_tool_profile;
pub use command::{
    AgentProvider, AgyMode, CommandPlan, MAX_AGY_ARGV_PROMPT_BYTES, MAX_PROMPT_BYTES,
    PermissionMode, PermissionModeExt, RunRequest, build_command_plan,
};
pub use completion::MAX_WAKE_SUMMARY_BYTES;
pub(crate) use completion::{completion_message, completion_payload};
pub use execution::{
    AgentRunner, CancelOutcome, ChannelSink, CompletionEvent, CompletionSink, LaunchCommit,
    LaunchGuard, OutputChunk, OutputStream, RecordingSink, RunHandle, RunnerError, RunnerPermit,
};
pub use logs::{DelegateLogPage, LogCursor};
pub(crate) use logs::{DelegateLogTail, LogText};
pub(crate) use new_chat::create_chat;
pub(crate) use outage_sink::replayable_outage;
pub(crate) use prefix_gate::MAX_PREFIX_STAGGER_MS;
pub use request::{
    DelegateWorktrees, ProvisionedWorktree, ServiceError, StartDelegateRequest, WorktreeIsolation,
    validate_isolation,
};
pub(crate) use request::{delegate_provider, validate_delegate_fields};
pub use service::SessionService;
pub(crate) use service::{ChildEvent, DeliveryHook, LaunchReservation};
pub use stub::{RecordedRun, StubAgentRunner, StubBehavior};

// Keep process environment setup at the path pinned by the file-size policy.
impl CommandPlan {
    /// Materialize this plan into a headless [`std::process::Command`] without spawning it.
    pub fn to_std_command(&self) -> Command {
        let mut cmd = fw_core::child_env::command(
            &self.program,
            fw_core::child_env::Child::for_program(&self.program),
        );
        cmd.args(&self.args)
            .stdin(if self.stdin_prompt.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = &self.cwd {
            cmd.current_dir(dir);
        }
        cmd.envs(&self.env);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW: headless daemon runners must never flash a console window.
            cmd.creation_flags(0x08000000);
        }
        cmd
    }
}

impl CompletionSink for crate::delegate_events::DelegateEventSink {
    fn emit(&self, event: CompletionEvent) {
        self.emit_with_reply(event, None);
    }

    fn emit_with_reply(&self, event: CompletionEvent, reply: Option<&str>) {
        self.finished(
            &event.run_id,
            &event.parent_thread_id,
            event.state.as_str(),
            reply.or(event.summary.as_deref()),
        );
    }
}
