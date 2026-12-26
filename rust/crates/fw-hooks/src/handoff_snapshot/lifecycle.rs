//! Event routing, options and per-session state for the lifecycle side of `handoff_snapshot`.
//!
//! `Stop` and `UserPromptSubmit` keep their original handling. This module adds `PreCompact`
//! ([`super::compact`]), `PostToolUse` ([`super::nudge`]) and `SessionStart(source=compact)`
//! ([`super::delta`]). No path calls a model or starts a process, and every failure falls
//! open to the event's no-op reply.

use super::{
    compact, delta, ensure_state_root_safe, evaluate_event_with_env_hint, nudge, session_key,
    usize_in_range, validate_state_root, HandoffSnapshotConfig, WrittenSnapshot,
    ATOMIC_WRITE_RETRIES, ATOMIC_WRITE_RETRY_BASE_MS, MAX_JSON_DEPTH, MODULE_NAME,
};
use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{
    atomic_write_bytes, lock_sidecar, read_bytes_bounded, ReadState, SidecarLock,
};
use crate::registry::{POST_TOOL_USE, PRE_COMPACT, SESSION_START};
use crate::token_guard::{ContextSample, History};
use serde_json::{json, Map, Value};
use std::{fs, io};
use std::path::PathBuf;
use std::time::Duration;

/// Default share of the clear threshold at which the soft-stop nudge starts.
pub const DEFAULT_NUDGE_PCT: usize = 80;
/// Default seconds between two nudges in one session.
pub const DEFAULT_NUDGE_COOLDOWN_S: usize = 600;
/// Default and largest budget for a delta restore, header included.
pub const MAX_DELTA_TOKENS: usize = 2_500;
/// Smallest configurable delta budget; leaves room for the header and one item.
const MIN_DELTA_TOKENS: usize = 512;
/// Largest token count accepted for windows (the config schema's ceiling).
const MAX_TOKEN_SETTING: usize = 10_000_000;
/// Claude Code's exit code for blocking a `PreCompact`.
const EXIT_BLOCK: i32 = 2;
/// State file prefix, separate from the turn-start stamps `UserPromptSubmit` rewrites.
const STATE_PREFIX: &str = "lifecycle";
/// Key holding the SHA-256 of the last lifecycle snapshot this session wrote.
pub(super) const SNAPSHOT_SHA256: &str = "snapshot_sha256";
/// Key holding the snapshot SHA-256 already restored by `SessionStart(source=compact)`.
pub(super) const DELTA_RESTORED_SHA256: &str = "delta_restored_sha256";
const LOCK_WAIT: Duration = Duration::from_millis(250);
const LOCK_POLL: Duration = Duration::from_millis(10);

/// Lifecycle settings from `modules.handoff_snapshot` and `modules.auto_clear`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleOptions {
    /// Write a snapshot on `PreCompact`.
    pub pre_compact: bool,
    /// Let one proactive Claude Code auto-compaction per session be blocked.
    pub block_once: bool,
    /// Context window used when the event does not report one; 0 means unknown.
    pub context_window_tokens: usize,
    pub nudge: bool,
    pub nudge_pct: usize,
    pub nudge_cooldown_s: usize,
    pub delta_restore: bool,
    pub delta_max_tokens: usize,
    clear_limit: u64,
    thread_clear_limits: Map<String, Value>,
}

impl LifecycleOptions {
    /// Read the options; a missing, mistyped or out-of-range value takes its default.
    #[must_use]
    pub fn from_config(root: &Value) -> Self {
        let empty = Map::new();
        let module = |name: &str| root["modules"][name].as_object().unwrap_or(&empty);
        let (own, clear) = (module(MODULE_NAME), module("auto_clear"));
        let flag = |key: &str, default| own.get(key).and_then(Value::as_bool).unwrap_or(default);
        let number = |key, default, min, max| usize_in_range(own, key, default, min, max);
        Self {
            pre_compact: flag("pre_compact", true),
            block_once: flag("pre_compact_block_once", false),
            context_window_tokens: number("context_window_tokens", 0, 0, MAX_TOKEN_SETTING),
            nudge: flag("soft_stop_nudge", false),
            nudge_pct: number("nudge_pct", DEFAULT_NUDGE_PCT, 50, 99),
            nudge_cooldown_s: number("nudge_cooldown_s", DEFAULT_NUDGE_COOLDOWN_S, 60, 86_400),
            delta_restore: flag("delta_restore", false),
            delta_max_tokens: number(
                "delta_max_tokens",
                MAX_DELTA_TOKENS,
                MIN_DELTA_TOKENS,
                MAX_DELTA_TOKENS,
            ),
            clear_limit: clear
                .get("token_limit")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            thread_clear_limits: clear
                .get("thread_token_limits")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        }
    }

    /// Clear threshold for a thread; `None` when none is configured.
    pub(super) fn clear_limit(&self, thread: Option<&str>) -> Option<u64> {
        thread
            .and_then(|id| self.thread_clear_limits.get(id))
            .and_then(Value::as_u64)
            .or(Some(self.clear_limit))
            .filter(|limit| *limit > 0)
    }
}

/// What the shim prints and how it exits.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Reply {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

impl Reply {
    /// No-op for an event. Claude Code turns `PreCompact` stdout into instructions for the
    /// compaction summary, so that event stays silent; every other event answers `{}`.
    pub(super) fn idle(event_name: &str) -> Self {
        let stdout = if event_name == PRE_COMPACT {
            ""
        } else {
            "{}\n"
        };
        Self {
            stdout: stdout.to_owned(),
            stderr: String::new(),
            code: 0,
        }
    }

    pub(super) fn context(event_name: &str, text: &str) -> Self {
        let body = json!({"hookSpecificOutput": {
            "hookEventName": event_name,
            "additionalContext": text,
        }});
        Self {
            stdout: format!("{body}\n"),
            ..Self::idle(event_name)
        }
    }

    pub(super) fn block(reason: &str) -> Self {
        Self {
            stdout: String::new(),
            stderr: format!("{reason}\n"),
            code: EXIT_BLOCK,
        }
    }
}

/// One event with everything its handler needs.
pub(super) struct Context<'a> {
    pub event: &'a Map<String, Value>,
    pub config: &'a HandoffSnapshotConfig,
    pub options: &'a LifecycleOptions,
    pub env_hint: Option<&'a str>,
    pub now: f64,
}

impl Context<'_> {
    /// Newest context measurement in this session's transcript.
    pub(super) fn sample(&self) -> Option<ContextSample> {
        let event = Value::Object(self.event.clone());
        let history = History::load(&event)?;
        history.context()
    }
}

/// Antigravity uses camelCase and sends PreInvocation at the prompt boundary.
/// Reject ambiguous copies of a field, especially the idle and subagent guards.
pub(super) fn normalize_event(mut event: Map<String, Value>) -> Map<String, Value> {
    for (host, native) in [
        ("hookEventName", "hook_event_name"),
        ("sessionId", "session_id"),
        ("agentId", "agent_id"),
        ("transcriptPath", "transcript_path"),
        ("stopHookActive", "stop_hook_active"),
        ("continuationActive", "continuation_active"),
        ("fullyIdle", "fully_idle"),
        ("lastAssistantMessage", "last_assistant_message"),
    ] {
        if let Some(value) = event.remove(host) {
            if event.insert(native.to_owned(), value).is_some() {
                return Map::new();
            }
        }
    }
    if event_name(&event) == crate::registry::PRE_INVOCATION {
        event.insert("hook_event_name".into(), json!(crate::registry::USER_PROMPT_SUBMIT));
    }
    event
}

pub(super) fn event_name(event: &Map<String, Value>) -> &str {
    event
        .get("hook_event_name")
        .and_then(Value::as_str)
        .unwrap_or("")
}

/// True for work inside a subagent, which shares the parent's session and handoff.
fn is_subagent(event: &Map<String, Value>) -> bool {
    event.get("subagent").and_then(Value::as_bool) == Some(true)
        || event
            .get("agent_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty())
}

/// Route one event to its handler.
pub(super) fn dispatch(ctx: &Context<'_>) -> Reply {
    let name = event_name(ctx.event);
    let enabled = ctx.config.global_enabled && ctx.config.options.enabled;
    let handled = match name {
        _ if !enabled || is_subagent(ctx.event) => None,
        PRE_COMPACT => compact::evaluate(ctx),
        POST_TOOL_USE => nudge::evaluate(ctx),
        SESSION_START => delta::evaluate(ctx),
        _ => {
            let _ = evaluate_event_with_env_hint(ctx.event, ctx.config, ctx.env_hint);
            None
        }
    };
    handled.unwrap_or_else(|| Reply::idle(name))
}

/// Per-session lifecycle state, locked for as long as it is held.
pub(super) struct SessionState {
    path: PathBuf,
    max_bytes: usize,
    pub data: Map<String, Value>,
    _lock: SidecarLock,
}

impl SessionState {
    /// Lock and load the state. An unreadable file is an error: a rate limit or a spent
    /// block that cannot be read must never look unused.
    pub(super) fn open(ctx: &Context<'_>) -> io::Result<Self> {
        let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
        let root = ensure_state_root_safe(&ctx.config.options.state_root)?;
        let key = session_key(STATE_PREFIX, ctx.event).ok_or_else(|| invalid("no session"))?;
        let path = root.join(format!("{key}.json"));
        let lock = lock_sidecar(&root.join(format!("{key}.lock")), LOCK_WAIT, LOCK_POLL)
            .map_err(|_| invalid("state lock unavailable"))?;
        let max_bytes = ctx.config.limits.state_bytes;
        let data = match read_bytes_bounded(&path, Some(&root), max_bytes) {
            (_, ReadState::Missing) => Map::new(),
            (Some(bytes), ReadState::Ok) => {
                match parse_strict(&bytes, JsonLimits::strict(max_bytes, MAX_JSON_DEPTH)) {
                    Ok(Value::Object(map)) => map,
                    _ => return Err(invalid("malformed state")),
                }
            }
            _ => return Err(invalid("unreadable state")),
        };
        Ok(Self {
            path,
            max_bytes,
            data,
            _lock: lock,
        })
    }

    /// True when this session's state JSON file exists on disk, without creating directories
    /// or acquiring the sidecar lock.
    pub(super) fn exists(ctx: &Context<'_>) -> bool {
        let Ok(root) = validate_state_root(&ctx.config.options.state_root) else {
            return false;
        };
        let Some(key) = session_key(STATE_PREFIX, ctx.event) else {
            return false;
        };
        let path = root.join(format!("{key}.json"));
        !matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == io::ErrorKind::NotFound)
    }

    pub(super) fn record(&mut self, written: &WrittenSnapshot) {
        self.data
            .insert(SNAPSHOT_SHA256.into(), json!(written.sha256));
        self.data.shift_remove(DELTA_RESTORED_SHA256);
    }

    pub(super) fn save(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.data)?;
        if bytes.len() > self.max_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "state too large",
            ));
        }
        atomic_write_bytes(
            &self.path,
            &bytes,
            true,
            ATOMIC_WRITE_RETRIES,
            ATOMIC_WRITE_RETRY_BASE_MS,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_default_to_snapshot_only_and_reject_out_of_range_values() {
        let defaults = LifecycleOptions::from_config(&json!({}));
        assert!(defaults.pre_compact);
        assert!(!defaults.block_once && !defaults.nudge && !defaults.delta_restore);
        assert_eq!(defaults.clear_limit(None), None);
        let invalid = LifecycleOptions::from_config(&json!({"modules": {MODULE_NAME: {
            "nudge_pct": 100, "nudge_cooldown_s": 1, "delta_max_tokens": MAX_DELTA_TOKENS + 1,
            "context_window_tokens": MAX_TOKEN_SETTING + 1, "pre_compact": "no",
        }}}));
        assert_eq!(invalid, defaults);
    }

    #[test]
    fn thread_clear_limit_overrides_the_default() {
        let options = LifecycleOptions::from_config(&json!({"modules": {"auto_clear": {
            "token_limit": 150_000, "thread_token_limits": {"t-1": 90_000}
        }}}));
        assert_eq!(options.clear_limit(Some("t-1")), Some(90_000));
        assert_eq!(options.clear_limit(Some("t-2")), Some(150_000));
        assert_eq!(options.clear_limit(None), Some(150_000));
    }

    #[test]
    fn only_pre_compact_stays_silent_when_idle() {
        assert_eq!(Reply::idle(PRE_COMPACT).stdout, "");
        for name in ["Stop", "SessionStart", "PostToolUse", ""] {
            assert_eq!(Reply::idle(name).stdout, "{}\n");
        }
    }
}
