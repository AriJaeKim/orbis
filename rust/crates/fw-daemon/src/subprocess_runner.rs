//! Safe, cross-platform subprocess [`AgentRunner`] with process-tree termination, bounded
//! pipe drain, bounded UTF-8 capture, dedicated stdin writer thread, explicit cancellation,
//! and timeout enforcement.
#![forbid(unsafe_code)]

use crate::{
    runner::{
        AgentProvider, AgentRunner, CancelOutcome, CommandPlan, CompletionEvent, CompletionSink,
        OutputChunk, OutputStream, PermissionMode, RunHandle, RunRequest, RunnerError,
        RunnerPermit,
    },
    threads::{DelegateState, MAX_SUMMARY_BYTES, validate_id},
};
use chrono::Utc;
use fw_core::direct_cli_runner::{
    CLAUDE_ENABLE_TOOL_SEARCH_ENV, ensure_claude_resume_prompt, is_claude_resume_args,
    resolve_claude_tool_search_env,
};
use fw_meters::ChildGuard;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

/// Hard per-stream capture limit (256 KiB each for stdout and stderr).
pub const MAX_CAPTURE_BYTES: usize = 256 * 1024;

/// Default wall-clock timeout for a delegated subprocess run (5 minutes).
pub const DEFAULT_TIMEOUT_MS: u64 = 5 * 60 * 1000;

/// Default cap on retained finished runs in memory (oldest finished runs are evicted).
pub const MAX_RETAINED_FINISHED_RUNS: usize = 64;

/// Maximum grace period spent draining stdout/stderr pipes after the direct child exits or is
/// killed, preventing a surviving grandchild holding inherited pipes from hanging completion.
pub const PIPE_DRAIN_GRACE_MS: u64 = 250;

/// Maximum wall-clock wait inside [`SubprocessAgentRunner::cancel`] and [`Drop`] so neither
/// can ever hang the single-threaded daemon loop.
pub const CANCEL_WAIT_DEADLINE_MS: u64 = 2_000;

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

/// Returns `true` when `provider_kind` supports lossless session resume after an idle
/// subprocess restart (`claude`, `codex`, `antigravity`, or `agy`).
pub fn can_resume_after_restart(provider_kind: &str) -> bool {
    matches!(
        provider_kind.trim().to_ascii_lowercase().as_str(),
        "claude" | "codex" | "antigravity" | "agy"
    )
}

/// Returns the idle reap timeout in seconds for a provider subprocess (`#49083`).
///
/// Resumable providers (`claude`, `codex`, `antigravity`/`agy`) with a persisted session ID
/// are reaped after [`RESUMABLE_IDLE_REAP_SECS`] (120 s); all other runs retain
/// [`NON_RESUMABLE_IDLE_REAP_SECS`] (1800 s).
pub fn idle_reap_timeout_secs(provider_kind: &str, has_session_id: bool) -> u64 {
    if has_session_id && can_resume_after_restart(provider_kind) {
        RESUMABLE_IDLE_REAP_SECS
    } else {
        NON_RESUMABLE_IDLE_REAP_SECS
    }
}

/// Returns `true` when a subprocess idle for `idle_for` has reached or exceeded its
/// policy-determined idle reap timeout.
pub fn is_idle_reap_due(provider_kind: &str, has_session_id: bool, idle_for: Duration) -> bool {
    idle_for >= Duration::from_secs(idle_reap_timeout_secs(provider_kind, has_session_id))
}

fn has_persisted_session_id(plan: &CommandPlan) -> bool {
    plan.env
        .get(SESSION_ID_ENV_KEY)
        .is_some_and(|v| !v.trim().is_empty())
}

const POLL_INTERVAL: Duration = Duration::from_millis(10);
const READ_CHUNK_BYTES: usize = 8 * 1024;
const OUTPUT_CHUNK_BYTES: usize = 4 * 1024;
const OUTPUT_QUEUE_CHUNKS: usize = 128;

/// Configuration for [`SubprocessAgentRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubprocessRunnerConfig {
    /// Maximum wall-clock duration in milliseconds before a run is killed and failed.
    pub timeout_ms: u64,
    /// Hard byte cap per stream (stdout and stderr).
    pub max_capture_bytes: usize,
    /// Strict allowlist of executable bare names or canonical absolute paths permitted for
    /// direct `Command::new` spawn. Shell batch scripts (`.cmd`/`.bat`) are always rejected.
    pub allowed_programs: Vec<String>,
    /// Optional mapping from allowlisted bare program name (e.g. `"claude"`) to an explicit
    /// canonical absolute executable path. Shell batch scripts (`.cmd`/`.bat`) are rejected.
    pub program_paths: BTreeMap<String, PathBuf>,
    /// Maximum number of reserved or running jobs.
    pub max_concurrent_runs: usize,
    /// Maximum number of terminal (completed/failed/cancelled) runs retained in memory.
    /// Also sizes the separate limit on reservations and runs awaiting monitor cleanup,
    /// with a minimum of two and enough room for `max_concurrent_runs`.
    pub max_retained_finished_runs: usize,
}

impl Default for SubprocessRunnerConfig {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_capture_bytes: MAX_CAPTURE_BYTES,
            allowed_programs: DEFAULT_ALLOWED_PROGRAMS
                .iter()
                .map(|p| (*p).to_owned())
                .collect(),
            program_paths: BTreeMap::new(),
            max_concurrent_runs: 8,
            max_retained_finished_runs: MAX_RETAINED_FINISHED_RUNS,
        }
    }
}

impl SubprocessRunnerConfig {
    pub fn with_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }

    pub fn with_max_capture_bytes(mut self, max_capture_bytes: usize) -> Self {
        self.max_capture_bytes = max_capture_bytes;
        self
    }

    pub fn with_allowed_programs<I, S>(mut self, programs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed_programs = programs.into_iter().map(Into::into).collect();
        self
    }

    pub fn allow_program(mut self, program: impl Into<String>) -> Self {
        self.allowed_programs.push(program.into());
        self
    }

    /// Allowlist an explicit absolute executable path (matched by canonical path at spawn).
    pub fn allow_executable_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.allowed_programs
            .push(path.into().to_string_lossy().into_owned());
        self
    }

    /// Map an allowlisted bare program name (e.g. `"claude"`) to an explicit absolute
    /// executable path, bypassing `PATH` lookup at spawn time.
    pub fn with_program_path(
        mut self,
        program: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.program_paths.insert(program.into(), path.into());
        self
    }

    pub fn with_max_concurrent_runs(mut self, cap: usize) -> Self {
        self.max_concurrent_runs = cap;
        self
    }

    pub fn with_max_retained_finished_runs(mut self, cap: usize) -> Self {
        self.max_retained_finished_runs = cap;
        self
    }
}

/// Captured terminal output and metadata for a completed, failed, or cancelled subprocess run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    pub run_id: String,
    pub state: DelegateState,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub timed_out: bool,
    pub cancelled: bool,
}

struct ControlState {
    cancel_requested: bool,
    terminal_state: Option<DelegateState>,
    output: Option<RunOutput>,
    done: bool,
}

struct ActiveRun {
    seq: u64,
    provider: AgentProvider,
    has_session_id: bool,
    last_activity: Mutex<Instant>,
    log_tail: Mutex<crate::runner::DelegateLogTail>,
    child: Mutex<Option<ChildGuard>>,
    control: Mutex<ControlState>,
    cvar: Condvar,
}

struct RunsState {
    next_seq: u64,
    reserved_slots: usize,
    entries: HashMap<String, Arc<ActiveRun>>,
    finished_order: VecDeque<(String, u64)>,
}

// Tracks ANSI control strings, which can contain newlines. The shared ANSI stripper
// handles the actual removal after framing, including escapes split across pipe reads.
#[derive(Default)]
enum AnsiFrame {
    #[default]
    Text,
    Escape,
    ControlString {
        osc: bool,
        escape: bool,
    },
}

impl AnsiFrame {
    fn ends_line(&mut self, byte: u8) -> bool {
        *self = match *self {
            Self::Text | Self::Escape if byte == 0x1b => Self::Escape,
            Self::Escape if matches!(byte, b']' | b'P' | b'X' | b'^' | b'_') => {
                Self::ControlString {
                    osc: byte == b']',
                    escape: false,
                }
            }
            Self::ControlString { osc, escape }
                if !(osc && byte == 0x07 || escape && byte == b'\\') =>
            {
                Self::ControlString {
                    osc,
                    escape: byte == 0x1b,
                }
            }
            _ => Self::Text,
        };
        byte == b'\n' && matches!(self, Self::Text)
    }
}

fn normalize_stream_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_stream_secret_key(key: &str) -> bool {
    if fw_core::secrets::is_forbidden_secret_field(key) {
        return true;
    }
    let norm = normalize_stream_key(key);
    matches!(norm.as_str(), "pwd" | "passphrase")
        || norm.ends_with("pwd")
        || norm.ends_with("passphrase")
}

fn is_rest_of_line_secret_key(key: &str) -> bool {
    let norm = normalize_stream_key(key);
    norm == "authorization"
        || norm.ends_with("authorization")
        || norm == "cookie"
        || norm.ends_with("cookie")
}

fn is_sensitive_upper_env_key(key: &str) -> bool {
    if is_stream_secret_key(key) {
        return true;
    }
    const SENSITIVE_SEGMENTS: &[&str] = &[
        "KEY",
        "SECRET",
        "TOKEN",
        "PASS",
        "PASSWORD",
        "PASSWD",
        "PWD",
        "PASSPHRASE",
        "AUTH",
        "AUTHORIZATION",
        "CRED",
        "CREDENTIAL",
        "CREDENTIALS",
        "COOKIE",
        "BEARER",
        "PRIVATE",
        "SIGNING",
        "HMAC",
        "JWT",
        "OAUTH",
        "APIKEY",
    ];
    if key
        .split('_')
        .map(|seg| seg.trim_end_matches(|c: char| c.is_ascii_digit()))
        .any(|seg| SENSITIVE_SEGMENTS.contains(&seg))
    {
        return true;
    }
    let norm = normalize_stream_key(key);
    const SENSITIVE_SUBSTRINGS: &[&str] = &[
        "secret",
        "token",
        "password",
        "passwd",
        "passphrase",
        "authorization",
        "credential",
        "credentials",
        "cookie",
        "bearer",
        "private",
        "signing",
        "hmac",
        "jwt",
        "oauth",
        "apikey",
        "accesskey",
        "masterkey",
    ];
    SENSITIVE_SUBSTRINGS.iter().any(|s| norm.contains(s))
        || norm.ends_with("key")
        || norm.ends_with("pass")
        || norm.ends_with("pwd")
        || norm.ends_with("auth")
        || norm.ends_with("cred")
}

/// Mask harmless `UPPER_ENV=value` assignments whose key is not a secret field
/// (e.g. `CI=true`, `RUST_LOG=info`) before calling `looks_like_raw_secret`, so
/// harmless JSON/log lines are not collapsed to `<redacted>`.
fn mask_non_secret_upper_env(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            let mut key_start = i;
            while key_start > 0
                && (bytes[key_start - 1].is_ascii_uppercase()
                    || bytes[key_start - 1].is_ascii_digit()
                    || bytes[key_start - 1] == b'_')
            {
                key_start -= 1;
            }
            let key_len = i - key_start;
            let starts_upper =
                (2..=128).contains(&key_len) && bytes[key_start].is_ascii_uppercase();
            let boundary_before = key_start == 0
                || !(bytes[key_start - 1].is_ascii_alphanumeric() || bytes[key_start - 1] == b'_');
            if starts_upper && boundary_before && !is_sensitive_upper_env_key(&line[key_start..i]) {
                out.push(b' ');
                i += 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).expect("replacing ASCII '=' with ' ' preserves UTF-8")
}

fn is_inside_double_quotes(prefix: &str) -> bool {
    let mut in_quotes = false;
    let mut escaped = false;
    for ch in prefix.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' && in_quotes {
            escaped = true;
        } else if ch == '"' {
            in_quotes = !in_quotes;
        }
    }
    in_quotes
}

fn is_stream_value_delimiter(ch: char, enclosing_quote: Option<char>) -> bool {
    ch.is_whitespace()
        || matches!(ch, ',' | ';' | '}' | ']' | ')')
        || Some(ch) == enclosing_quote
}

fn stream_value_span(
    value: &str,
    enclosing_quote: Option<char>,
    redact_to_eol: bool,
) -> (usize, usize) {
    if value.starts_with('`') {
        let open_len = value.bytes().take_while(|&b| b == b'`').count();
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == b'`' {
                let close_len = bytes[idx..].iter().take_while(|&&b| b == b'`').count();
                if close_len == open_len {
                    return (open_len, idx + close_len);
                }
                idx += close_len;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if let Some(quote @ ('"' | '\'')) = value.chars().next() {
        let qbyte = quote as u8;
        let open_len = value.bytes().take_while(|&b| b == qbyte).count();
        if open_len == 2
            && value[2..]
                .chars()
                .next()
                .is_none_or(|c| is_stream_value_delimiter(c, enclosing_quote))
        {
            return (1, 2);
        }
        let bytes = value.as_bytes();
        let mut idx = open_len;
        let mut escaped = false;
        while idx < bytes.len() {
            if escaped {
                escaped = false;
                let ch = value[idx..].chars().next().expect("idx within bounds");
                idx += ch.len_utf8();
                continue;
            }
            if bytes[idx] == b'\\' {
                escaped = true;
                idx += 1;
                continue;
            }
            if bytes[idx] == qbyte {
                if open_len == 1 {
                    return (1, idx + 1);
                }
                let close_len = bytes[idx..].iter().take_while(|&&b| b == qbyte).count();
                let run_end = idx + close_len;
                let ends_cleanly = value[run_end..]
                    .chars()
                    .next()
                    .is_none_or(|c| is_stream_value_delimiter(c, enclosing_quote));
                if close_len == open_len && ends_cleanly {
                    return (open_len, run_end);
                }
                idx = run_end;
                continue;
            }
            let ch = value[idx..].chars().next().expect("idx within bounds");
            idx += ch.len_utf8();
        }
        return (0, value.len());
    }
    if value.starts_with(['{', '[']) {
        let mut json =
            serde_json::Deserializer::from_str(value).into_iter::<serde::de::IgnoredAny>();
        return match json.next() {
            Some(Ok(_)) => (0, json.byte_offset()),
            _ => (0, value.len()),
        };
    }

    let mut end = value.len();
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        let terminates = if redact_to_eol {
            Some(ch) == enclosing_quote
        } else {
            matches!(ch, ',' | ';' | '}' | ']') || Some(ch) == enclosing_quote
        };
        if terminates {
            end = idx;
            break;
        }
    }
    (0, value[..end].trim_end().len())
}

fn redact_inline_secret_fields(line: &str) -> String {
    let mut redacted = String::new();
    let mut copied = 0;
    for (sep, _) in line.match_indices([':', '=']) {
        if sep < copied {
            continue;
        }
        let before_sep = &line[..sep];
        let key_end = before_sep.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '*' | '_')
        });
        let key = key_end
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
            .next()
            .unwrap_or_default();
        if key.is_empty() || !is_stream_secret_key(key) {
            continue;
        }

        let key_start = key_end.len() - key.len();
        let after_key_before_sep = &before_sep[key_end.len()..];
        let mut enclosing_quote = if is_inside_double_quotes(before_sep) {
            Some('"')
        } else {
            match before_sep[..key_start]
                .trim_end_matches(['*', '_'])
                .chars()
                .last()
            {
                Some(q @ ('\'' | '`')) if !after_key_before_sep.contains(q) => Some(q),
                _ => None,
            }
        };

        let mut rest = &line[sep + 1..];
        loop {
            if let Some(next) = rest.strip_prefix('*').or_else(|| rest.strip_prefix('_')) {
                rest = next;
            } else if rest.starts_with('`') {
                let tick_run = rest.bytes().take_while(|&b| b == b'`').count();
                let after_ticks = &rest[tick_run..];
                let closes_key_code = after_ticks.is_empty()
                    || after_ticks
                        .starts_with(|c: char| c.is_whitespace() || matches!(c, '*' | '_'));
                if closes_key_code {
                    if enclosing_quote == Some('`') {
                        enclosing_quote = None;
                    }
                    rest = after_ticks;
                } else if enclosing_quote == Some('`') {
                    enclosing_quote = None;
                    rest = &rest[1..];
                } else {
                    break;
                }
            } else {
                break;
            }
        }
        let value = rest.trim_start();
        let start = line.len() - value.len();
        let (keep_quote, length) =
            stream_value_span(value, enclosing_quote, is_rest_of_line_secret_key(key));
        if length == 0 {
            continue;
        }
        let end = start + length;
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(fw_core::secrets::REDACTED);
        copied = end - keep_quote;
    }
    redacted.push_str(&line[copied..]);
    redacted
}

fn cli_flag_value_span(value: &str, enclosing_quote: Option<char>) -> (usize, usize) {
    if value.starts_with(['`', '"', '\'']) {
        return stream_value_span(value, enclosing_quote, false);
    }
    let mut end = value.len();
    let mut escaped = false;
    for (idx, ch) in value.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if is_stream_value_delimiter(ch, enclosing_quote) {
            end = idx;
            break;
        }
    }
    (0, value[..end].trim_end().len())
}

fn redact_cli_secret_flags(line: &str) -> String {
    let mut redacted = String::new();
    let mut copied = 0;
    let bytes = line.as_bytes();
    let mut idx = 0;
    while let Some(rel) = line[idx..].find("--") {
        let flag_start = idx + rel;
        idx = flag_start + 2;
        if flag_start < copied {
            continue;
        }
        if flag_start > 0 {
            let prev = line[..flag_start].chars().next_back().unwrap_or(' ');
            if prev.is_ascii_alphanumeric() || matches!(prev, '-' | '_') {
                continue;
            }
        }
        let key_start = flag_start + 2;
        let mut key_end = key_start;
        while key_end < bytes.len()
            && (bytes[key_end].is_ascii_alphanumeric() || matches!(bytes[key_end], b'-' | b'_'))
        {
            key_end += 1;
        }
        let key = &line[key_start..key_end];
        if key.is_empty()
            || !key.bytes().any(|b| b.is_ascii_alphanumeric())
            || !is_stream_secret_key(key)
        {
            continue;
        }
        let rest = &line[key_end..];
        let Some(first_ws) = rest.chars().next() else {
            continue;
        };
        if !first_ws.is_whitespace() {
            continue;
        }
        let value = rest.trim_start();
        if value.is_empty() {
            continue;
        }
        // Do not consume a subsequent `--long-flag` as the value of a boolean flag.
        if value.starts_with("--")
            && value
                .as_bytes()
                .get(2)
                .is_some_and(u8::is_ascii_alphabetic)
        {
            continue;
        }
        let before_flag = &line[..flag_start];
        let enclosing_quote = if is_inside_double_quotes(before_flag) {
            Some('"')
        } else {
            match before_flag.chars().last() {
                Some(q @ ('\'' | '`')) => Some(q),
                _ => None,
            }
        };
        let start = line.len() - value.len();
        let (keep_quote, length) = cli_flag_value_span(value, enclosing_quote);
        if length == 0 {
            continue;
        }
        let end = start + length;
        redacted.push_str(&line[copied..start + keep_quote]);
        redacted.push_str(fw_core::secrets::REDACTED);
        copied = end - keep_quote;
        idx = copied;
    }
    redacted.push_str(&line[copied..]);
    redacted
}

pub(crate) fn redact_stream_line(line: &str) -> String {
    let probe = mask_non_secret_upper_env(line);
    if fw_core::secrets::looks_like_raw_secret(&probe, false) {
        return fw_core::secrets::REDACTED.to_owned();
    }
    let line = if fw_core::secrets::has_url_credentials(line) {
        fw_core::secrets::strip_url_credentials(line)
    } else {
        line.to_owned()
    };
    let line = redact_inline_secret_fields(&line);
    redact_cli_secret_flags(&line)
}

fn is_valid_pem_key_label(label: &str) -> bool {
    label
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b' ')
}

fn last_pem_begin_end(text: &str) -> Option<usize> {
    const BEGIN: &str = "-----BEGIN ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    let mut last_end = None;
    while let Some(rel) = text[search_from..].find(BEGIN) {
        let after_begin = search_from + rel + BEGIN.len();
        if let Some(tail_rel) = text[after_begin..].find(TAIL) {
            let label = &text[after_begin..after_begin + tail_rel];
            if is_valid_pem_key_label(label) {
                last_end = Some(after_begin + tail_rel + TAIL.len());
            }
        }
        search_from = after_begin;
    }
    last_end
}

fn has_pem_end_marker(text: &str) -> bool {
    const END: &str = "-----END ";
    const TAIL: &str = "PRIVATE KEY-----";
    let mut search_from = 0;
    while let Some(rel) = text[search_from..].find(END) {
        let after_end = search_from + rel + END.len();
        if let Some(tail_rel) = text[after_end..].find(TAIL) {
            let label = &text[after_end..after_end + tail_rel];
            if is_valid_pem_key_label(label) {
                return true;
            }
        }
        search_from = after_end;
    }
    false
}

#[derive(Default)]
struct LineSanitizer {
    line: Vec<u8>,
    ansi: AnsiFrame,
    private_key: bool,
    overflow: bool,
}

impl LineSanitizer {
    fn push_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            self.line.push(byte);
            if self.ansi.ends_line(byte) {
                self.finish_line(output);
            }
        }
    }

    fn push_log_bytes(&mut self, bytes: &[u8], output: &mut String) {
        for &byte in bytes {
            if self.line.len() < crate::runner::DelegateLogTail::MAX_BYTES {
                self.line.push(byte);
            } else {
                self.overflow = true;
            }
            if self.ansi.ends_line(byte) {
                self.finish_pending(output);
            }
        }
    }

    fn finish_pending(&mut self, output: &mut String) {
        if self.overflow {
            self.line.clear();
            self.overflow = false;
            // An omitted line could have started a multiline credential.
            self.private_key = true;
            output.push_str("<redacted>\n");
            return;
        }
        if !self.line.is_empty() {
            self.finish_line(output);
        }
    }

    fn finish_line(&mut self, output: &mut String) {
        let decoded = String::from_utf8_lossy(&self.line);
        let mut clean = fw_core::output_compactor::strip_ansi(&decoded);
        self.line.clear();
        clean.retain(|ch| ch == '\n' || ch == '\t' || !ch.is_control());

        // PEM bodies occupy separate lines from the marker recognized by redact_string.
        // Single-line (e.g. JSON-escaped) PEMs include both BEGIN and END on the same line
        // and must not latch `self.private_key` across subsequent lines.
        if let Some(after_begin) = last_pem_begin_end(&clean) {
            self.private_key = !has_pem_end_marker(&clean[after_begin..]);
            output.push_str(fw_core::secrets::REDACTED);
            output.push('\n');
        } else if self.private_key {
            if has_pem_end_marker(&clean) {
                self.private_key = false;
            }
        } else {
            let has_newline = clean.ends_with('\n');
            let body = clean.strip_suffix('\n').unwrap_or(&clean);
            let redacted = redact_stream_line(body);
            output.push_str(&redacted);
            if has_newline && !redacted.ends_with('\n') {
                output.push('\n');
            }
        }
    }
}

fn sanitize_stream_text_with_eof(text: &str, flush_partial_tail: bool) -> String {
    let mut sanitizer = LineSanitizer::default();
    let mut out = String::new();
    sanitizer.push_bytes(text.as_bytes(), &mut out);
    if flush_partial_tail {
        sanitizer.finish_pending(&mut out);
    }
    out
}

pub(crate) fn sanitize_stream_text(text: &str) -> String {
    sanitize_stream_text_with_eof(text, true)
}

struct StreamOutput {
    tx: SyncSender<OutputChunk>,
    run_id: String,
    parent_thread_id: String,
    stream: OutputStream,
    remaining: usize,
    truncated: bool,
    text_remaining: usize,
    sanitizer: LineSanitizer,
    log_sanitizer: LineSanitizer,
    entry: Arc<ActiveRun>,
}

impl StreamOutput {
    fn append_log(&self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Ok(mut tail) = self.entry.log_tail.lock() {
            let mut redacted = String::new();
            for line in text.split_inclusive('\n') {
                // Drop the full line, including paths containing spaces or mixed separators.
                if line.contains(['/', '\\']) {
                    redacted.push_str("<redacted>\n");
                } else {
                    redacted.push_str(line);
                }
            }
            tail.append_redacted(&redacted);
        }
    }

    fn read(&mut self, bytes: &[u8]) {
        if !bytes.is_empty()
            && let Ok(mut last) = self.entry.last_activity.lock()
        {
            *last = Instant::now();
        }
        let mut log = String::new();
        self.log_sanitizer.push_log_bytes(bytes, &mut log);
        self.append_log(&log);
        let n = bytes.len().min(self.remaining);
        self.remaining -= n;
        self.truncated |= n < bytes.len();
        let mut output = String::new();
        self.sanitizer.push_bytes(&bytes[..n], &mut output);
        self.send(&output);
    }

    fn send(&mut self, text: &str) {
        let mut text = truncate_utf8_str(text, self.text_remaining);
        self.text_remaining -= text.len();
        while !text.is_empty() {
            let chunk = truncate_utf8_str(text, OUTPUT_CHUNK_BYTES);
            let _ = self.tx.try_send(OutputChunk {
                run_id: self.run_id.clone(),
                parent_thread_id: self.parent_thread_id.clone(),
                stream: self.stream,
                text: chunk.to_owned(),
            });
            text = &text[chunk.len()..];
        }
    }
}

static NEXT_RUNNER_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

fn count_in_flight(runs: &RunsState) -> usize {
    // The monitor records the terminal state after process cleanup. Completion
    // delivery may still be running, but it no longer holds an execution slot.
    runs.entries
        .values()
        .filter(|entry| {
            entry
                .control
                .lock()
                .map(|c| c.terminal_state.is_none())
                .unwrap_or(true)
        })
        .count()
}

struct StreamBuffer {
    bytes: Vec<u8>,
    truncated: bool,
    eof: bool,
}

struct StreamCapture {
    buf: Mutex<StreamBuffer>,
    cvar: Condvar,
}

impl StreamCapture {
    fn new() -> Self {
        Self {
            buf: Mutex::new(StreamBuffer {
                bytes: Vec::new(),
                truncated: false,
                eof: false,
            }),
            cvar: Condvar::new(),
        }
    }

    fn pump<R: Read>(&self, mut reader: R, max_bytes: usize, mut output: StreamOutput) {
        let mut chunk = [0u8; READ_CHUNK_BYTES];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {
                    let mut log = String::new();
                    output.log_sanitizer.finish_pending(&mut log);
                    output.append_log(&log);
                    // A partial line at the raw capture boundary may contain a
                    // credential whose suffix was cut off. Flush only at known EOF.
                    if !output.truncated && !output.sanitizer.line.is_empty() {
                        let mut tail = String::new();
                        output.sanitizer.finish_pending(&mut tail);
                        output.send(&tail);
                    }
                    break;
                }
                Ok(n) => {
                    let Ok(mut state) = self.buf.lock() else {
                        break;
                    };
                    let captured = n.min(max_bytes - state.bytes.len());
                    state.bytes.extend_from_slice(&chunk[..captured]);
                    state.truncated |= captured < n;
                    drop(state);
                    output.read(&chunk[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        drop(output);
        self.mark_eof();
    }

    fn mark_eof(&self) {
        if let Ok(mut state) = self.buf.lock() {
            state.eof = true;
            self.cvar.notify_all();
        }
    }

    fn wait_and_snapshot(&self, deadline: Instant, max_bytes: usize) -> (String, bool) {
        let Ok(mut state) = self.buf.lock() else {
            return (String::new(), false);
        };
        while !state.eof {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            match self.cvar.wait_timeout(state, remaining) {
                Ok((guard, _)) => state = guard,
                Err(_) => return (String::new(), false),
            }
        }
        let (decoded, mut truncated) =
            decode_bounded_utf8(&state.bytes, max_bytes, state.truncated);
        // Drop any incomplete trailing line when capture was truncated or the
        // drain deadline expired before EOF so a cut-off token prefix is never
        // flushed unredacted.
        let flush_partial_tail = state.eof && !truncated;
        let sanitized = sanitize_stream_text_with_eof(&decoded, flush_partial_tail);
        if sanitized.len() <= max_bytes {
            (sanitized, truncated)
        } else {
            truncated = true;
            (truncate_utf8_str(&sanitized, max_bytes).to_owned(), truncated)
        }
    }
}

struct MonitorCompletionGuard {
    run_id: String,
    seq: u64,
    entry: Arc<ActiveRun>,
    runs: Weak<Mutex<RunsState>>,
    max_retained_finished_runs: usize,
}

impl Drop for MonitorCompletionGuard {
    fn drop(&mut self) {
        // Ensure the ChildGuard (process handle + Windows Job Object / Unix process group)
        // is always dropped immediately on completion, even if `sink.emit` panics.
        // Drop the mutex guard before dropping ChildGuard (which runs kill_and_wait).
        let guard = self.entry.child.lock().ok().and_then(|mut slot| slot.take());
        drop(guard);
        if let Ok(mut ctrl) = self.entry.control.lock() {
            if ctrl.terminal_state.is_none() {
                ctrl.terminal_state = Some(DelegateState::Failed);
            }
            ctrl.done = true;
            self.entry.cvar.notify_all();
        }
        if let Some(runs_arc) = self.runs.upgrade()
            && let Ok(mut runs) = runs_arc.lock()
        {
            record_and_prune_finished(
                &mut runs,
                self.run_id.clone(),
                self.seq,
                self.max_retained_finished_runs,
            );
        }
    }
}

enum ExitReason {
    Exited(ExitStatus),
    Cancelled,
    IdleReaped(u64),
    TimedOut,
    WaitError(io::Error),
}

struct OutputDispatchGuard(Arc<AtomicUsize>);

impl Drop for OutputDispatchGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Production-grade, shell-free [`AgentRunner`] that spawns allowlisted external agent CLIs
/// directly via [`std::process::Command`].
pub struct SubprocessAgentRunner {
    pub(crate) bridge_db: Option<PathBuf>,
    instance_id: u64,
    config: SubprocessRunnerConfig,
    runs: Arc<Mutex<RunsState>>,
    live_output_threads: Arc<AtomicUsize>,
}

impl Default for SubprocessAgentRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl SubprocessAgentRunner {
    pub fn new() -> Self {
        Self::with_config(SubprocessRunnerConfig::default())
    }

    pub fn with_config(config: SubprocessRunnerConfig) -> Self {
        Self {
            bridge_db: None,
            instance_id: NEXT_RUNNER_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            config,
            runs: Arc::new(Mutex::new(RunsState {
                next_seq: 1,
                reserved_slots: 0,
                entries: HashMap::new(),
                finished_order: VecDeque::new(),
            })),
            live_output_threads: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn config(&self) -> &SubprocessRunnerConfig {
        &self.config
    }

    /// Return captured output once a run has reached a terminal state.
    pub fn output(&self, run_id: &str) -> Option<RunOutput> {
        let entry = {
            let runs = self.runs.lock().ok()?;
            runs.entries.get(run_id)?.clone()
        };
        let ctrl = entry.control.lock().ok()?;
        ctrl.output.clone()
    }

    /// Number of currently active (non-terminal) subprocess runs.
    pub fn active_count(&self) -> usize {
        let Ok(runs) = self.runs.lock() else {
            return 0;
        };
        runs.entries
            .values()
            .filter(|entry| {
                entry
                    .control
                    .lock()
                    .map(|c| c.terminal_state.is_none() && !c.done)
                    .unwrap_or(false)
            })
            .count()
    }

    /// Total number of run entries currently retained in memory (active + finished).
    pub fn retained_count(&self) -> usize {
        self.runs.lock().map(|r| r.entries.len()).unwrap_or(0)
    }

    /// Reap active subprocess runs whose idle duration at `now` has reached or exceeded
    /// [`idle_reap_timeout_secs`] for their provider and persisted session state (`#49083`).
    ///
    /// Returns the IDs of runs that were cancelled by this sweep.
    pub fn reap_idle_runs_at(&self, now: Instant) -> Vec<String> {
        let candidates: Vec<String> = {
            let Ok(runs) = self.runs.lock() else {
                return Vec::new();
            };
            runs.entries
                .iter()
                .filter_map(|(run_id, entry)| {
                    let is_active = entry
                        .control
                        .lock()
                        .map(|c| c.terminal_state.is_none() && !c.done)
                        .unwrap_or(false);
                    if !is_active {
                        return None;
                    }
                    let idle_for = entry
                        .last_activity
                        .lock()
                        .map(|last| now.saturating_duration_since(*last))
                        .unwrap_or(Duration::ZERO);
                    is_idle_reap_due(entry.provider.as_str(), entry.has_session_id, idle_for)
                        .then(|| run_id.clone())
                })
                .collect()
        };
        let mut reaped = Vec::new();
        for run_id in candidates {
            if matches!(self.cancel(&run_id), Ok(CancelOutcome::Cancelled)) {
                reaped.push(run_id);
            }
        }
        reaped
    }

    /// Reap active subprocess runs that are currently idle past their policy timeout.
    pub fn reap_idle_runs(&self) -> Vec<String> {
        self.reap_idle_runs_at(Instant::now())
    }

    fn check_capacity(&self, runs: &RunsState) -> Result<(), RunnerError> {
        let execution_limit = self.config.max_concurrent_runs;
        if count_in_flight(runs) + runs.reserved_slots >= execution_limit {
            return Err(RunnerError::AtCapacity {
                limit: execution_limit,
            });
        }

        let completion_limit = self
            .config
            .max_retained_finished_runs
            .max(execution_limit)
            .max(2);
        // Every admitted run can reach completion delivery. Count it until monitor cleanup
        // adds it to finished_order (or a failed start removes it), even after process exit.
        let unfinished = runs.entries.len() - runs.finished_order.len();
        if unfinished + runs.reserved_slots >= completion_limit {
            return Err(RunnerError::AtCapacity {
                limit: completion_limit,
            });
        }
        Ok(())
    }
}

impl Drop for SubprocessAgentRunner {
    fn drop(&mut self) {
        let active: Vec<Arc<ActiveRun>> = self
            .runs
            .lock()
            .map(|g| g.entries.values().cloned().collect())
            .unwrap_or_default();
        let mut to_wait = Vec::new();
        for entry in active {
            let should_wait = {
                let Ok(mut ctrl) = entry.control.lock() else {
                    continue;
                };
                if ctrl.done {
                    false
                } else {
                    ctrl.cancel_requested = true;
                    entry.cvar.notify_all();
                    true
                }
            };
            if should_wait {
                if let Ok(mut slot) = entry.child.lock()
                    && let Some(guard) = slot.as_mut()
                {
                    guard.terminate_tree();
                }
                to_wait.push(entry);
            }
        }

        let deadline = Instant::now() + Duration::from_millis(CANCEL_WAIT_DEADLINE_MS);
        for entry in to_wait {
            let Ok(mut ctrl) = entry.control.lock() else {
                continue;
            };
            while !ctrl.done {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(now);
                match entry.cvar.wait_timeout(ctrl, remaining) {
                    Ok((guard, _)) => ctrl = guard,
                    Err(_) => break,
                }
            }
        }
    }
}

impl AgentRunner for SubprocessAgentRunner {
    fn active_delegate_count(&self) -> Option<usize> {
        let runs = self.runs.lock().ok()?;
        Some(count_in_flight(&runs) + runs.reserved_slots)
    }

    fn log_tail(&self, run_id: &str, max_bytes: usize) -> Option<(String, bool)> {
        self.log_page(run_id, None, max_bytes).ok()??.into_tail()
    }

    fn log_page(
        &self,
        run_id: &str,
        cursor: Option<crate::runner::LogCursor>,
        max_bytes: usize,
    ) -> Result<Option<crate::runner::DelegateLogPage>, &'static str> {
        let entry = self
            .runs
            .lock()
            .ok()
            .and_then(|runs| runs.entries.get(run_id).cloned());
        let Some(tail) = entry.as_ref().and_then(|entry| entry.log_tail.lock().ok()) else {
            return Ok(None);
        };
        tail.page(cursor, max_bytes).map(Some)
    }

    fn reserve_capacity(&self) -> Result<RunnerPermit, RunnerError> {
        let mut runs = self
            .runs
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("subprocess runner lock poisoned".into()))?;
        self.check_capacity(&runs)?;
        runs.reserved_slots += 1;
        drop(runs);
        let runs_arc = Arc::clone(&self.runs);
        Ok(RunnerPermit::for_owner(self.instance_id, move || {
            if let Ok(mut state) = runs_arc.lock() {
                state.reserved_slots = state.reserved_slots.saturating_sub(1);
            }
        }))
    }

    fn start(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
    ) -> Result<RunHandle, RunnerError> {
        self.start_reserved(request, plan, sink, RunnerPermit::unlimited())
    }

    fn start_reserved(
        &self,
        request: &RunRequest,
        plan: &CommandPlan,
        sink: Arc<dyn CompletionSink>,
        mut permit: RunnerPermit,
    ) -> Result<RunHandle, RunnerError> {
        if self.config.timeout_ms == 0 {
            return Err(RunnerError::InvalidInput(
                "timeout_ms must be greater than 0".into(),
            ));
        }
        validate_id(&request.run_id).map_err(|e| RunnerError::InvalidInput(e.to_string()))?;
        let plan_env = normalized_plan_env(&plan.env)?;
        if let Some(raw_mode) = plan_env.get("FW_PERMISSION_MODE") {
            let plan_mode = PermissionMode::parse(raw_mode)?;
            if plan_mode.exceeds(request.permission_mode) {
                return Err(RunnerError::InvalidInput(format!(
                    "plan FW_PERMISSION_MODE '{plan_mode}' exceeds request permission_mode '{}'",
                    request.permission_mode
                )));
            }
        }
        let (resolved_program, shim_script) = validate_plan_for_spawn(plan, &self.config)?;
        let workspace = if let Some(cwd) = &plan.cwd {
            let reservation = crate::workspace_lease::GLOBAL_COORDINATOR.reserve(
                cwd,
                crate::workspace_lease::ReservationKind::Delegate,
            );
            if let Some(db) = &self.bridge_db {
                crate::t3_integration::check_idle(db, cwd, &request.parent_thread_id, &["delegate"])
                    .map_err(|reason| RunnerError::ExecutionFailed(reason.into()))?;
            }
            Some(reservation)
        } else {
            None
        };

        let mut generation = [0; 16];
        getrandom::fill(&mut generation).map_err(|err| {
            RunnerError::ExecutionFailed(format!("log capture generation: {err}"))
        })?;

        // Reserve or promote the run slot under one lock BEFORE spawning to prevent duplicate-run races.
        // Note: `permit` lives in the outer scope so any early error drops `runs` before `permit`.
        let (seq, entry, consumed_release) = {
            let mut runs = self.runs.lock().map_err(|_| {
                RunnerError::ExecutionFailed("subprocess runner lock poisoned".into())
            })?;
            if let Some(existing) = runs.entries.get(&request.run_id)
                && existing.control.lock().map(|c| !c.done).unwrap_or(false)
            {
                return Err(RunnerError::InvalidInput(format!(
                    "duplicate active run_id: {}",
                    request.run_id
                )));
            }
            let consumed_release = permit.consume_for_owner(self.instance_id);
            if consumed_release.is_some() {
                runs.reserved_slots = runs.reserved_slots.saturating_sub(1);
            } else {
                self.check_capacity(&runs)?;
            }
            runs.finished_order.retain(|(id, _)| id != &request.run_id);
            let seq = runs.next_seq;
            runs.next_seq = runs.next_seq.wrapping_add(1);
            let entry = Arc::new(ActiveRun {
                seq,
                provider: request.provider,
                has_session_id: has_persisted_session_id(plan),
                last_activity: Mutex::new(Instant::now()),
                log_tail: Mutex::new(crate::runner::DelegateLogTail::new(u128::from_be_bytes(
                    generation,
                ))),
                child: Mutex::new(None),
                control: Mutex::new(ControlState {
                    cancel_requested: false,
                    terminal_state: None,
                    output: None,
                    done: false,
                }),
                cvar: Condvar::new(),
            });
            runs.entries
                .insert(request.run_id.clone(), Arc::clone(&entry));
            (seq, entry, consumed_release)
        };
        drop(consumed_release);

        let mut cmd = build_std_command(
            &resolved_program,
            shim_script.as_deref(),
            plan,
            plan_env.as_ref(),
            request.permission_mode,
        );
        let mut child_guard = match ChildGuard::spawn_in_tree(&mut cmd) {
            Ok(guard) => guard,
            Err(err) => {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn {}: {err}",
                    plan.program
                )));
            }
        };

        let stdin_pipe = child_guard.child_mut().stdin.take();
        let stdout_pipe = child_guard.child_mut().stdout.take();
        let stderr_pipe = child_guard.child_mut().stderr.take();

        {
            let Ok(mut slot) = entry.child.lock() else {
                drop(child_guard);
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed("child lock poisoned".into()));
            };
            *slot = Some(child_guard);
        }

        let effective_prompt = effective_stdin_prompt(plan);
        if let (Some(mut stdin), Some(prompt)) = (stdin_pipe, effective_prompt)
            && let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-in-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || {
                    let _ = stdin.write_all(prompt.as_bytes());
                    let _ = stdin.flush();
                    drop(stdin);
                })
        {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!(
                "failed to spawn stdin writer thread: {err}"
            )));
        }

        let max_capture = self.config.max_capture_bytes;
        let (output_tx, output_rx) = mpsc::sync_channel(OUTPUT_QUEUE_CHUNKS);
        let (drained_tx, drained_rx) = mpsc::channel();
        let stop_output = Arc::new(AtomicBool::new(false));
        let max_dispatch_threads = self
            .config
            .max_concurrent_runs
            .saturating_mul(2)
            .max(4);
        let dispatch_reserved = {
            let mut active = self.live_output_threads.load(Ordering::Acquire);
            loop {
                if active >= max_dispatch_threads {
                    break false;
                }
                match self.live_output_threads.compare_exchange_weak(
                    active,
                    active + 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break true,
                    Err(observed) => active = observed,
                }
            }
        };
        if dispatch_reserved {
            let dispatch_guard = OutputDispatchGuard(Arc::clone(&self.live_output_threads));
            let dispatch_stop = Arc::clone(&stop_output);
            let output_sink = Arc::clone(&sink);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-events-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || {
                    let _guard = dispatch_guard;
                    for chunk in output_rx {
                        if dispatch_stop.load(Ordering::Acquire) {
                            break;
                        }
                        let _ = catch_unwind(AssertUnwindSafe(|| output_sink.emit_output(chunk)));
                    }
                    let _ = drained_tx.send(());
                })
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn output dispatch thread: {err}"
                )));
            }
        } else {
            // Bounded best-effort: too many output dispatch threads are still stuck in
            // blocking callbacks, so drop live chunks for this run instead of leaking
            // unbounded dispatch threads.
            drop(output_rx);
            let _ = drained_tx.send(());
        }
        let stream_output = |stream| StreamOutput {
            tx: output_tx.clone(),
            run_id: request.run_id.clone(),
            parent_thread_id: request.parent_thread_id.clone(),
            stream,
            remaining: max_capture.min(MAX_CAPTURE_BYTES),
            truncated: false,
            text_remaining: max_capture.min(MAX_CAPTURE_BYTES),
            sanitizer: LineSanitizer::default(),
            log_sanitizer: LineSanitizer::default(),
            entry: Arc::clone(&entry),
        };

        let stdout_capture = Arc::new(StreamCapture::new());
        if let Some(pipe) = stdout_pipe {
            let cap = Arc::clone(&stdout_capture);
            let output = stream_output(OutputStream::Stdout);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-out-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || cap.pump(pipe, max_capture, output))
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn stdout reader thread: {err}"
                )));
            }
        } else {
            stdout_capture.mark_eof();
        }

        let stderr_capture = Arc::new(StreamCapture::new());
        if let Some(pipe) = stderr_pipe {
            let cap = Arc::clone(&stderr_capture);
            let output = stream_output(OutputStream::Stderr);
            if let Err(err) = thread::Builder::new()
                .name(format!(
                    "fw-subproc-err-{}",
                    truncate_utf8_str(&request.run_id, 16)
                ))
                .spawn(move || cap.pump(pipe, max_capture, output))
            {
                abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
                return Err(RunnerError::ExecutionFailed(format!(
                    "failed to spawn stderr reader thread: {err}"
                )));
            }
        } else {
            stderr_capture.mark_eof();
        }

        drop(output_tx);

        let run_id = request.run_id.clone();
        let parent_thread_id = request.parent_thread_id.clone();
        let provider = request.provider.as_str().to_owned();
        let model = request.model.clone();
        let timeout_ms = self.config.timeout_ms;
        let max_retained_finished_runs = self.config.max_retained_finished_runs;
        let runs_weak = Arc::downgrade(&self.runs);

        // Keep a second reference until monitor startup succeeds or abort reaps the child.
        let workspace = Arc::new(workspace);
        let monitor_workspace = Arc::clone(&workspace);
        let monitor_entry = Arc::clone(&entry);
        let monitor_spawn = thread::Builder::new()
            .name(format!("fw-subproc-mon-{}", truncate_utf8_str(&run_id, 16)))
            .spawn(move || {
                let _completion_guard = MonitorCompletionGuard {
                    run_id: run_id.clone(),
                    seq,
                    entry: Arc::clone(&monitor_entry),
                    runs: runs_weak,
                    max_retained_finished_runs,
                };

                let deadline = Instant::now() + Duration::from_millis(timeout_ms);
                let reason = monitor_child(&monitor_entry, deadline);

                let drain_deadline = Instant::now() + Duration::from_millis(PIPE_DRAIN_GRACE_MS);
                let (stdout, stdout_truncated) =
                    stdout_capture.wait_and_snapshot(drain_deadline, max_capture);
                let (stderr, stderr_truncated) =
                    stderr_capture.wait_and_snapshot(drain_deadline, max_capture);

                // Drop ChildGuard immediately on completion (releases handle and terminates
                // any surviving grandchildren in the Windows Job Object / Unix process group).
                // Drop the mutex guard before dropping ChildGuard (which runs kill_and_wait).
                let guard = monitor_entry.child.lock().ok().and_then(|mut slot| slot.take());
                drop(guard);
                drop(monitor_workspace);

                let (state, exit_code, timed_out, cancelled, summary) = match reason {
                    ExitReason::Cancelled => (
                        DelegateState::Cancelled,
                        None,
                        false,
                        true,
                        Some("cancelled".to_owned()),
                    ),
                    ExitReason::IdleReaped(idle_secs) => (
                        DelegateState::Cancelled,
                        None,
                        false,
                        true,
                        Some(format!("idle reaped after {idle_secs}s")),
                    ),
                    ExitReason::TimedOut => {
                        let detail = format_timeout_summary(timeout_ms, &stderr);
                        (DelegateState::Failed, None, true, false, Some(detail))
                    }
                    ExitReason::WaitError(err) => (
                        DelegateState::Failed,
                        None,
                        false,
                        false,
                        Some(truncate_summary(&format!("wait failed: {err}"))),
                    ),
                    ExitReason::Exited(status) => {
                        let code = status.code();
                        if status.success() {
                            let summary = format_success_summary(&stdout, stdout_truncated);
                            (DelegateState::Completed, code, false, false, Some(summary))
                        } else {
                            let summary = format_failure_summary(code, &stderr, &stdout);
                            (DelegateState::Failed, code, false, false, Some(summary))
                        }
                    }
                };

                // wait_and_snapshot already redacted stdout. Keep the normal
                // 32 KiB delegate summary independent of scheduled output.
                let reply = (state == DelegateState::Completed && run_id.starts_with("sched-"))
                    .then(|| stdout.clone());
                let run_output = RunOutput {
                    run_id: run_id.clone(),
                    state,
                    exit_code,
                    stdout,
                    stderr,
                    stdout_truncated,
                    stderr_truncated,
                    timed_out,
                    cancelled,
                };

                let event = CompletionEvent {
                    run_id,
                    parent_thread_id,
                    provider,
                    model,
                    state,
                    summary,
                    emitted_at: Utc::now().to_rfc3339(),
                };

                if let Ok(mut ctrl) = monitor_entry.control.lock() {
                    ctrl.terminal_state = Some(state);
                    ctrl.output = Some(run_output);
                }

                // Emit outside any lock to prevent deadlocks if a subscriber queries the runner.
                // `_completion_guard` guarantees `done = true`, `cvar.notify_all()`, ChildGuard
                // drop, and finished-run pruning even if `sink.emit` panics.
                let _ = drained_rx
                    .recv_timeout(drain_deadline.saturating_duration_since(Instant::now()));
                stop_output.store(true, Ordering::Release);
                sink.emit_with_reply(event, reply.as_deref());
            });

        if let Err(err) = monitor_spawn {
            abort_reserved_run(&self.runs, &request.run_id, seq, &entry);
            return Err(RunnerError::ExecutionFailed(format!(
                "failed to spawn monitor thread: {err}"
            )));
        }

        Ok(RunHandle {
            run_id: request.run_id.clone(),
            state: DelegateState::Working,
            plan: plan.clone(),
            summary: None,
        })
    }

    fn cancel(&self, run_id: &str) -> Result<CancelOutcome, RunnerError> {
        let entry = {
            let runs = self.runs.lock().map_err(|_| {
                RunnerError::ExecutionFailed("subprocess runner lock poisoned".into())
            })?;
            let Some(entry) = runs.entries.get(run_id) else {
                return Ok(CancelOutcome::NotFound);
            };
            entry.clone()
        };

        let already_terminal = {
            let mut ctrl = entry
                .control
                .lock()
                .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
            if let Some(state) = ctrl.terminal_state {
                Some(state)
            } else {
                ctrl.cancel_requested = true;
                entry.cvar.notify_all();
                None
            }
        };

        if let Some(state) = already_terminal {
            return Ok(CancelOutcome::AlreadyTerminal(state));
        }

        // Terminate the entire process tree immediately so child & grandchildren exit promptly;
        // the monitor thread reaps via wait() and drops ChildGuard.
        if let Ok(mut slot) = entry.child.lock()
            && let Some(guard) = slot.as_mut()
        {
            guard.terminate_tree();
        }

        // Wait up to CANCEL_WAIT_DEADLINE_MS until the monitor thread has reaped the child and
        // emitted the terminal event.
        let deadline = Instant::now() + Duration::from_millis(CANCEL_WAIT_DEADLINE_MS);
        let mut ctrl = entry
            .control
            .lock()
            .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
        while !ctrl.done {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _) = entry
                .cvar
                .wait_timeout(ctrl, remaining)
                .map_err(|_| RunnerError::ExecutionFailed("control lock poisoned".into()))?;
            ctrl = guard;
        }

        match ctrl.terminal_state {
            Some(DelegateState::Cancelled) => Ok(CancelOutcome::Cancelled),
            Some(other) => Ok(CancelOutcome::AlreadyTerminal(other)),
            None => Ok(CancelOutcome::Cancelled),
        }
    }
}

fn abort_reserved_run(
    runs: &Arc<Mutex<RunsState>>,
    run_id: &str,
    seq: u64,
    entry: &Arc<ActiveRun>,
) {
    kill_and_reap(&entry.child);
    if let Ok(mut ctrl) = entry.control.lock() {
        ctrl.terminal_state = Some(DelegateState::Failed);
        ctrl.done = true;
        entry.cvar.notify_all();
    }
    if let Ok(mut state) = runs.lock()
        && state.entries.get(run_id).is_some_and(|e| e.seq == seq)
    {
        state.entries.remove(run_id);
    }
}

fn record_and_prune_finished(runs: &mut RunsState, run_id: String, seq: u64, cap: usize) {
    if runs.entries.get(&run_id).is_some_and(|e| e.seq == seq) {
        runs.finished_order.push_back((run_id, seq));
    }
    while runs.finished_order.len() > cap {
        let (old_id, _) = runs.finished_order.pop_front().expect("queue exceeds cap");
        runs.entries.remove(&old_id);
    }
}

/// Minimal OS baseline environment variables allowed through `env_clear()` for spawned
/// provider subprocesses. No daemon secrets or unrelated provider credentials are inherited.
#[cfg(windows)]
const BASELINE_ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "SYSTEMROOT",
    "WINDIR",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "TEMP",
    "TMP",
    "HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NUMBER_OF_PROCESSORS",
    "PROCESSOR_ARCHITECTURE",
];

/// Minimal OS baseline environment variables allowed through `env_clear()` for spawned
/// provider subprocesses. No daemon secrets or unrelated provider credentials are inherited.
#[cfg(not(windows))]
const BASELINE_ALLOWED_ENV_VARS: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TZ",
    "TERM",
    "NO_COLOR",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
];

/// Provider-specific environment variables allowed through `env_clear()` for a single
/// [`AgentProvider`]. Cross-provider credentials are strictly isolated.
pub(crate) fn provider_allowed_env_vars(provider: AgentProvider) -> &'static [&'static str] {
    match provider {
        AgentProvider::Claude => &[
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_MODEL",
            "CLAUDE_CONFIG_DIR",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            CLAUDE_ENABLE_TOOL_SEARCH_ENV,
        ],
        AgentProvider::Codex => &[
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "OPENAI_ORG_ID",
            "OPENAI_PROJECT",
            "CODEX_HOME",
        ],
        AgentProvider::Agy => &[
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "GOOGLE_CLOUD_PROJECT",
            "AGY_HOME",
            "AGY_CONFIG_DIR",
        ],
        AgentProvider::Bonsai => &[
            "BONSAI_API_KEY",
            "BONSAI_BASE_URL",
            "BONSAI_MODEL",
            "BONSAI_HOME",
        ],
        AgentProvider::Freehand => &[
            "FREEHAND_API_KEY",
            "FREEHAND_BASE_URL",
            "FREEHAND_HOME",
            "FREEHAND_CONFIG_DIR",
        ],
    }
}

fn sanitize_path_env(raw: &OsStr) -> Option<OsString> {
    let trusted: Vec<PathBuf> = std::env::split_paths(raw)
        .filter(|dir| !dir.as_os_str().is_empty() && dir.is_absolute())
        .collect();
    if trusted.is_empty() {
        None
    } else {
        std::env::join_paths(trusted).ok()
    }
}

fn build_child_env(
    provider: AgentProvider,
    plan_env: &BTreeMap<String, String>,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> BTreeMap<OsString, OsString> {
    let mut env_map = BTreeMap::new();
    for &key in BASELINE_ALLOWED_ENV_VARS {
        if let Some(val) = lookup(key) {
            if key.eq_ignore_ascii_case("PATH") {
                if let Some(clean_path) = sanitize_path_env(&val) {
                    env_map.insert(OsString::from(key), clean_path);
                }
            } else {
                env_map.insert(OsString::from(key), val);
            }
        }
    }
    for &key in provider_allowed_env_vars(provider) {
        if let Some(val) = lookup(key) {
            env_map.insert(OsString::from(key), val);
        }
    }
    for (key, val) in plan_env {
        env_map.insert(OsString::from(key), OsString::from(val));
    }
    if provider == AgentProvider::Claude {
        let explicit = env_map
            .get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV))
            .map(OsString::as_os_str);
        env_map.insert(
            OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_ENV),
            resolve_claude_tool_search_env(explicit),
        );
    }
    env_map
}

fn effective_stdin_prompt(plan: &CommandPlan) -> Option<String> {
    if plan.provider == AgentProvider::Claude
        && is_claude_resume_args(&plan.args)
        && plan
            .stdin_prompt
            .as_deref()
            .is_none_or(|prompt| prompt.trim().is_empty())
    {
        return Some(ensure_claude_resume_prompt(plan.stdin_prompt.as_deref()));
    }
    plan.stdin_prompt.clone()
}

fn normalized_plan_env(
    env: &BTreeMap<String, String>,
) -> Result<std::borrow::Cow<'_, BTreeMap<String, String>>, RunnerError> {
    #[cfg(windows)]
    {
        // Inherited names are already canonicalized by the child environment allowlists.
        // Keep their OsString values intact, including non-Unicode Windows paths.
        crate::windows_spawn::merge_windows_environment(
            [],
            env.iter().map(|(key, value)| (key.as_str(), value.as_str())),
        )
        .map(std::borrow::Cow::Owned)
        .map_err(|err| RunnerError::InvalidInput(err.to_string()))
    }
    #[cfg(not(windows))]
    Ok(std::borrow::Cow::Borrowed(env))
}

fn build_std_command(
    resolved_program: &Path,
    shim_script: Option<&Path>,
    plan: &CommandPlan,
    plan_env: &BTreeMap<String, String>,
    permission_mode: PermissionMode,
) -> Command {
    let mut cmd = Command::new(resolved_program);
    cmd.args(shim_script)
        .args(&plan.args)
        .stdin(if effective_stdin_prompt(plan).is_some() {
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
    let mut plan_env = plan_env.clone();
    plan_env
        .entry("FW_PERMISSION_MODE".to_owned())
        .or_insert_with(|| permission_mode.as_str().to_owned());
    let child_env = build_child_env(plan.provider, &plan_env, |key| std::env::var_os(key));
    cmd.envs(child_env);
    cmd
}

fn monitor_child(entry: &ActiveRun, deadline: Instant) -> ExitReason {
    loop {
        if entry
            .control
            .lock()
            .map(|c| c.cancel_requested)
            .unwrap_or(false)
        {
            kill_and_reap(&entry.child);
            return ExitReason::Cancelled;
        }

        let wait_result = {
            let Ok(mut slot) = entry.child.lock() else {
                return ExitReason::WaitError(io::Error::other("child lock poisoned"));
            };
            let Some(guard) = slot.as_mut() else {
                return ExitReason::Cancelled;
            };
            guard.try_wait_exited()
        };

        match wait_result {
            Ok(Some(status)) => {
                // If cancellation was requested concurrently before terminal state was published,
                // honor cancellation consistently so cancel() observes Cancelled.
                if let Ok(ctrl) = entry.control.lock()
                    && ctrl.cancel_requested
                {
                    return ExitReason::Cancelled;
                }
                return ExitReason::Exited(status);
            }
            Ok(None) => {}
            Err(err) => {
                kill_and_reap(&entry.child);
                return ExitReason::WaitError(err);
            }
        }

        let now = Instant::now();
        if now >= deadline {
            kill_and_reap(&entry.child);
            return ExitReason::TimedOut;
        }
        let idle_timeout_secs = idle_reap_timeout_secs(entry.provider.as_str(), entry.has_session_id);
        let idle_for = entry
            .last_activity
            .lock()
            .map(|last| now.saturating_duration_since(*last))
            .unwrap_or(Duration::ZERO);
        if is_idle_reap_due(entry.provider.as_str(), entry.has_session_id, idle_for) {
            kill_and_reap(&entry.child);
            return ExitReason::IdleReaped(idle_timeout_secs);
        }

        let remaining = deadline.saturating_duration_since(now);
        let idle_remaining = Duration::from_secs(idle_timeout_secs).saturating_sub(idle_for);
        let sleep_for = remaining.min(idle_remaining).min(POLL_INTERVAL);
        if let Ok(ctrl) = entry.control.lock() {
            if ctrl.cancel_requested {
                drop(ctrl);
                kill_and_reap(&entry.child);
                return ExitReason::Cancelled;
            }
            let _ = entry.cvar.wait_timeout(ctrl, sleep_for);
        }
    }
}

fn kill_and_reap(child_lock: &Mutex<Option<ChildGuard>>) {
    let guard = child_lock.lock().ok().and_then(|mut slot| slot.take());
    if let Some(mut guard) = guard {
        guard.kill_and_wait();
    }
}

pub(crate) fn is_forbidden_shell_script(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

fn is_allowed_env_key(key: &str) -> bool {
    key.starts_with("FW_")
        && key.len() > 3
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_allowed_plan_env_key(provider: AgentProvider, key: &str) -> bool {
    is_allowed_env_key(key)
        || (provider == AgentProvider::Claude
            && (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV
                || (cfg!(windows) && key.eq_ignore_ascii_case(CLAUDE_ENABLE_TOOL_SEARCH_ENV))))
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn resolve_bare_program_in_path(
    program: &str,
    path_var: Option<&OsStr>,
) -> Result<PathBuf, RunnerError> {
    let Some(path_var) = path_var else {
        return Err(RunnerError::ExecutionFailed(format!(
            "allowlisted executable '{program}' could not be resolved because PATH is unset"
        )));
    };
    for dir in std::env::split_paths(path_var) {
        if dir.as_os_str().is_empty() || !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        let candidates: Vec<PathBuf> = if program
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("exe"))
        {
            vec![dir.join(program)]
        } else {
            vec![dir.join(format!("{program}.exe"))]
        };
        #[cfg(not(windows))]
        let candidates: Vec<PathBuf> = vec![dir.join(program)];

        for candidate in candidates {
            if !is_executable_file(&candidate) {
                continue;
            }
            if let Ok(canonical) = canonicalize_allowed_executable(&candidate)
                && is_executable_file(&canonical)
            {
                return Ok(canonical);
            }
        }
    }
    Err(RunnerError::ExecutionFailed(format!(
        "allowlisted executable '{program}' was not found in trusted absolute PATH directories"
    )))
}

pub(crate) fn canonicalize_allowed_executable(path: &Path) -> Result<PathBuf, RunnerError> {
    if !path.is_absolute() {
        return Err(RunnerError::InvalidInput(format!(
            "configured executable path '{}' must be absolute",
            path.display()
        )));
    }
    if is_forbidden_shell_script(path) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{}' (.cmd/.bat) is forbidden for shell-free safety",
            path.display()
        )));
    }
    let canonical = fs::canonicalize(path).map_err(|err| {
        RunnerError::InvalidInput(format!(
            "executable path '{}' could not be canonicalized: {err}",
            path.display()
        ))
    })?;
    if is_forbidden_shell_script(&canonical) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{}' (.cmd/.bat) is forbidden for shell-free safety",
            canonical.display()
        )));
    }
    if !is_executable_file(&canonical) {
        return Err(RunnerError::InvalidInput(format!(
            "executable path '{}' is not a regular executable file",
            canonical.display()
        )));
    }
    Ok(canonical)
}

fn resolve_spawn_target(
    program: &str,
    path: Option<&OsStr>,
    appdata: Option<&OsStr>,
) -> Result<(PathBuf, Option<PathBuf>), RunnerError> {
    #[cfg(windows)]
    {
        use crate::web_host_routes::{ResolvedCliTarget, resolve_cli_target};
        let mut dirs: Vec<_> = path.into_iter().flat_map(std::env::split_paths).collect();
        if let Some(root) = appdata.filter(|root| Path::new(root).is_absolute()) {
            dirs.push(Path::new(root).join("npm"));
        }
        if let Ok(search) = std::env::join_paths(dirs) {
            match resolve_cli_target(program, Some(&search)) {
                Some(ResolvedCliTarget::Direct(exe)) => {
                    return Ok((canonicalize_allowed_executable(&exe)?, None));
                }
                Some(ResolvedCliTarget::NodeScript { node_exe, script }) => {
                    return Ok((canonicalize_allowed_executable(&node_exe)?, Some(script)));
                }
                // Never execute a batch file. A later native executable is still usable.
                _ => {
                    return resolve_bare_program_in_path(program, Some(&search))
                        .map(|exe| (exe, None));
                }
            }
        }
    }
    #[cfg(not(windows))]
    let _ = appdata;
    resolve_bare_program_in_path(program, path).map(|exe| (exe, None))
}

fn validate_plan_for_spawn(
    plan: &CommandPlan,
    config: &SubprocessRunnerConfig,
) -> Result<(PathBuf, Option<PathBuf>), RunnerError> {
    let program = plan.program.as_str();
    if program.trim().is_empty() || program.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(RunnerError::InvalidInput(
            "program must be non-empty and free of control characters".into(),
        ));
    }
    if plan.args.iter().any(|arg| arg.bytes().any(|b| b == 0)) {
        return Err(RunnerError::InvalidInput(
            "command arguments must not contain NUL bytes".into(),
        ));
    }
    for (key, val) in &plan.env {
        if !is_allowed_plan_env_key(plan.provider, key) {
            return Err(RunnerError::InvalidInput(format!(
                "environment variable '{key}' is not allowed; only FW_* keys are permitted"
            )));
        }
        if val.bytes().any(|b| b == 0) {
            return Err(RunnerError::InvalidInput(format!(
                "environment variable '{key}' value must not contain NUL bytes"
            )));
        }
    }

    let program_path = Path::new(program);
    if is_forbidden_shell_script(program_path) {
        return Err(RunnerError::InvalidInput(format!(
            "shell batch script '{program}' (.cmd/.bat) is forbidden for shell-free safety"
        )));
    }

    let is_bare_name =
        !program.contains('/') && !program.contains('\\') && !program_path.is_absolute();
    if is_bare_name {
        if config
            .allowed_programs
            .iter()
            .any(|allowed| allowed == program)
        {
            return match config.program_paths.get(program) {
                Some(configured) => {
                    canonicalize_allowed_executable(configured).map(|exe| (exe, None))
                }
                None => resolve_spawn_target(
                    program,
                    std::env::var_os("PATH").as_deref(),
                    std::env::var_os("APPDATA").as_deref(),
                ),
            };
        }
        return Err(RunnerError::InvalidInput(format!(
            "program '{program}' is not in the subprocess runner allowlist"
        )));
    }

    if program_path.is_absolute() {
        let canonical_requested = canonicalize_allowed_executable(program_path)?;
        let allowed_match = config
            .allowed_programs
            .iter()
            .filter_map(|entry| {
                let p = Path::new(entry);
                if p.is_absolute() {
                    canonicalize_allowed_executable(p).ok()
                } else {
                    None
                }
            })
            .chain(
                config
                    .program_paths
                    .iter()
                    .filter(|(name, _)| {
                        !name.contains(['/', '\\'])
                            && !Path::new(name).is_absolute()
                            && config.allowed_programs.contains(name)
                    })
                    .filter_map(|(_, path)| canonicalize_allowed_executable(path).ok()),
            )
            .any(|allowed_canonical| allowed_canonical == canonical_requested);
        if allowed_match {
            return Ok((canonical_requested, None));
        }
        return Err(RunnerError::InvalidInput(format!(
            "program '{program}' is not in the subprocess runner allowlist"
        )));
    }

    Err(RunnerError::InvalidInput(format!(
        "relative executable path '{program}' is not allowed; use an allowlisted bare name or canonical absolute path"
    )))
}

/// Truncate an arbitrary byte slice to at most `max_bytes` bytes without splitting a trailing
/// multi-byte UTF-8 sequence, re-truncating after lossy UTF-8 decoding so the resulting `String`
/// never exceeds `max_bytes` bytes even on invalid UTF-8 input.
pub fn truncate_utf8_bytes(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let was_truncated = bytes.len() > max_bytes;
    let capped = if was_truncated {
        &bytes[..max_bytes]
    } else {
        bytes
    };
    decode_bounded_utf8(capped, max_bytes, was_truncated)
}

/// Truncate a `&str` to at most `max_bytes` bytes on a valid UTF-8 character boundary.
pub fn truncate_utf8_str(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn decode_bounded_utf8(bytes: &[u8], max_bytes: usize, was_truncated: bool) -> (String, bool) {
    let slice = if was_truncated {
        strip_incomplete_trailing_utf8(bytes)
    } else {
        bytes
    };
    let decoded = String::from_utf8_lossy(slice);
    if decoded.len() <= max_bytes {
        (decoded.into_owned(), was_truncated)
    } else {
        (truncate_utf8_str(&decoded, max_bytes).to_owned(), true)
    }
}

fn strip_incomplete_trailing_utf8(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    if len == 0 {
        return bytes;
    }
    // A valid UTF-8 sequence is at most 4 bytes, so an incomplete trailing sequence can
    // start at most 3 bytes before the end.
    let min_start = len.saturating_sub(3);
    for idx in (min_start..len).rev() {
        let b = bytes[idx];
        if (b & 0b1100_0000) == 0b1000_0000 {
            continue;
        }
        let expected_len = if b < 0x80 {
            1
        } else if (b & 0b1110_0000) == 0b1100_0000 {
            2
        } else if (b & 0b1111_0000) == 0b1110_0000 {
            3
        } else if (b & 0b1111_1000) == 0b1111_0000 {
            4
        } else {
            return bytes;
        };
        if len - idx < expected_len {
            return &bytes[..idx];
        }
        return bytes;
    }
    bytes
}

fn truncate_summary(text: &str) -> String {
    truncate_utf8_str(text, MAX_SUMMARY_BYTES).to_owned()
}

fn sanitize_summary_detail(text: &str) -> String {
    sanitize_stream_text(text)
}

fn format_success_summary(stdout: &str, truncated: bool) -> String {
    let stdout = sanitize_summary_detail(stdout);
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return "completed".to_owned();
    }
    if !truncated {
        return truncate_summary(trimmed);
    }
    const SUFFIX: &str = "\n[truncated]";
    let budget = MAX_SUMMARY_BYTES.saturating_sub(SUFFIX.len());
    let mut out = truncate_utf8_str(trimmed, budget).to_owned();
    out.push_str(SUFFIX);
    out
}

fn format_failure_summary(exit_code: Option<i32>, stderr: &str, stdout: &str) -> String {
    let prefix = match exit_code {
        Some(code) => format!("exited with code {code}"),
        None => "terminated by signal".to_owned(),
    };
    let mut detail = sanitize_summary_detail(stderr);
    if detail.trim().is_empty() {
        detail = sanitize_summary_detail(stdout);
    }
    let detail = detail.trim();
    if detail.is_empty() {
        return prefix;
    }
    truncate_summary(&format!("{prefix}: {detail}"))
}

fn format_timeout_summary(timeout_ms: u64, stderr: &str) -> String {
    let base = format!("timed out after {timeout_ms}ms");
    let stderr = sanitize_summary_detail(stderr);
    let detail = stderr.trim();
    if detail.is_empty() {
        return base;
    }
    truncate_summary(&format!("{base}: {detail}"))
}

#[cfg(test)]
mod tests {
    use super::*;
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

    const HELPER_ENV: &str = "FW_TEST_SUBPROC_MODE";
    const GRANDCHILD_READY_ENV: &str = "FW_TEST_GRANDCHILD_READY";

    // Intentionally spawns an unwaited grandchild to verify process-tree kill and bounded pipe drain.
    #[allow(clippy::zombie_processes)]
    fn spawn_grandchild_sleeper(ready_file: &str) {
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

    fn wait_for_ready_port(path: &Path, timeout: Duration) -> u16 {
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

    fn assert_port_closed_promptly(port: u16, timeout: Duration) {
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

    fn helper_exe() -> String {
        env::current_exe()
            .expect("current test exe")
            .to_string_lossy()
            .into_owned()
    }

    fn helper_plan(mode: &str, prompt: &str) -> CommandPlan {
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

    fn sample_request(run_id: &str, prompt: &str) -> RunRequest {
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

    fn runner_for_helper(timeout_ms: u64) -> SubprocessAgentRunner {
        SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(timeout_ms)
                .allow_program(helper_exe()),
        )
    }

    #[test]
    fn truncate_utf8_helpers_never_panic_on_multibyte_boundaries() {
        let text = "aé中🦀z"; // 1 + 2 + 3 + 4 + 1 = 11 bytes
        for cap in 0..=text.len() + 2 {
            let s = truncate_utf8_str(text, cap);
            assert!(s.len() <= cap);
            assert!(text.starts_with(s));

            let (owned, truncated) = truncate_utf8_bytes(text.as_bytes(), cap);
            assert!(owned.len() <= cap);
            assert_eq!(truncated, cap < text.len());
            assert!(
                !owned.contains('\u{FFFD}'),
                "cap={cap} produced replacement char: {owned:?}"
            );
            assert!(text.starts_with(&owned));
        }
    }

    #[test]
    fn allowlist_rejects_shell_wrappers_and_unlisted_binaries() {
        let runner = SubprocessAgentRunner::new();
        let req = sample_request("run-shell-reject", "echo hi");
        let sink = Arc::new(RecordingSink::new());

        for bad_program in ["cmd", "cmd.exe", "sh", "bash", "powershell", "/bin/sh", ""] {
            let plan = CommandPlan {
                provider: AgentProvider::Freehand,
                program: bad_program.into(),
                args: vec!["-c".into(), "echo hi".into()],
                cwd: None,
                env: BTreeMap::new(),
                stdin_prompt: Some("echo hi".into()),
            };
            let err = runner.start(&req, &plan, sink.clone()).unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(_)),
                "expected InvalidInput for {bad_program:?}, got {err:?}"
            );
        }
        assert!(sink.events().is_empty());
    }

    #[test]
    fn freehand_command_plan_is_shell_free_and_uses_stdin_prompt() {
        let req = sample_request("run-fh-1", "Check status & never $(touch /tmp/x)");
        let error = build_command_plan(&req).unwrap_err();
        assert!(error.to_string().contains("permission enforcement is unverified"));
    }

    enum StreamEvent {
        Output(OutputChunk),
        Complete(CompletionEvent),
    }

    struct StreamingSink(mpsc::Sender<StreamEvent>);

    impl CompletionSink for StreamingSink {
        fn emit(&self, event: CompletionEvent) {
            self.0.send(StreamEvent::Complete(event)).unwrap();
        }

        fn emit_output(&self, event: OutputChunk) {
            self.0.send(StreamEvent::Output(event)).unwrap();
        }
    }

    #[test]
    fn streams_sanitized_stdout_and_stderr_before_the_child_can_exit() {
        let runner = runner_for_helper(15_000);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (tx, rx) = mpsc::channel();
        let request = sample_request("run-stream-gated", "go");
        let mut plan = helper_plan("stream_gated", "go");
        plan.env.insert(
            "FW_TEST_STREAM_GATE".into(),
            listener.local_addr().unwrap().to_string(),
        );

        runner
            .start(&request, &plan, Arc::new(StreamingSink(tx)))
            .unwrap();
        let mut stdout = String::new();
        let mut stderr = String::new();
        let deadline = Instant::now() + Duration::from_secs(8);
        while !stdout.contains("<redacted>\n") || stderr != "stderr ready\n" {
            let StreamEvent::Output(chunk) = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("live chunk before child gate opens")
            else {
                panic!("completion arrived before the child gate opened");
            };
            assert_eq!(chunk.run_id, request.run_id);
            assert_eq!(chunk.parent_thread_id, request.parent_thread_id);
            match chunk.stream {
                OutputStream::Stdout => stdout.push_str(&chunk.text),
                OutputStream::Stderr => stderr.push_str(&chunk.text),
            }
        }
        assert!(
            stdout.ends_with("visible\tline\n<redacted>\n"),
            "{stdout:?}"
        );
        assert!(!stdout.contains("abcdefghijklmnop"));
        assert!(
            stdout
                .chars()
                .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        );

        // Receiving both streams proves the child connected and is waiting for this byte.
        listener.accept().unwrap().0.write_all(&[1]).unwrap();
        let StreamEvent::Output(tail) = rx.recv_timeout(Duration::from_secs(5)).unwrap() else {
            panic!("expected partial line before completion");
        };
        assert_eq!(tail.text, "final partial line");
        let StreamEvent::Complete(completion) = rx.recv_timeout(Duration::from_secs(5)).unwrap()
        else {
            panic!("expected completion after output");
        };
        assert_eq!(completion.state, DelegateState::Completed);
    }

    #[test]
    fn streaming_caps_both_pipes_without_stopping_their_drain() {
        let runner = runner_for_helper(15_000);
        let (tx, rx) = mpsc::channel();
        let request = sample_request("run-stream-oversized", "go");
        runner
            .start(
                &request,
                &helper_plan("stream_oversized", "go"),
                Arc::new(StreamingSink(tx)),
            )
            .unwrap();

        let mut stdout = 0;
        let mut stderr = 0;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                StreamEvent::Output(chunk) => {
                    assert!(chunk.text.len() <= OUTPUT_CHUNK_BYTES);
                    assert!(!chunk.text.contains('\u{FFFD}'));
                    match chunk.stream {
                        OutputStream::Stdout => stdout += chunk.text.len(),
                        OutputStream::Stderr => stderr += chunk.text.len(),
                    }
                }
                StreamEvent::Complete(event) => {
                    assert_eq!(event.state, DelegateState::Completed);
                    break;
                }
            }
        }
        let out = runner.output(&request.run_id).unwrap();
        assert!(out.stdout_truncated && out.stderr_truncated);
        for bytes in [stdout, stderr] {
            assert!(
                (MAX_CAPTURE_BYTES - 2 * OUTPUT_CHUNK_BYTES..=MAX_CAPTURE_BYTES).contains(&bytes),
                "{bytes}"
            );
        }
    }

    #[test]
    fn a_blocked_output_callback_cannot_delay_pipe_drain_or_completion() {
        struct BlockingSink {
            entered: mpsc::Sender<()>,
            release: Mutex<mpsc::Receiver<()>>,
            completion: mpsc::Sender<CompletionEvent>,
        }

        impl CompletionSink for BlockingSink {
            fn emit(&self, event: CompletionEvent) {
                self.completion.send(event).unwrap();
            }

            fn emit_output(&self, _event: OutputChunk) {
                self.entered.send(()).unwrap();
                let _ = self.release.lock().unwrap().recv();
                panic!("simulated output sink panic");
            }
        }

        let runner = runner_for_helper(15_000);
        let (entered, observed) = mpsc::channel();
        let (unblock, release) = mpsc::channel();
        let (completion, finished) = mpsc::channel();
        let request = sample_request("run-stream-blocked", "go");

        runner
            .start(
                &request,
                &helper_plan("stream_oversized", "go"),
                Arc::new(BlockingSink {
                    entered,
                    release: Mutex::new(release),
                    completion,
                }),
            )
            .unwrap();
        observed.recv_timeout(Duration::from_secs(5)).unwrap();
        let event = finished.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(event.state, DelegateState::Completed);
        let out = runner.output(&request.run_id).unwrap();
        assert!(out.stdout_truncated && out.stderr_truncated);
        unblock.send(()).unwrap();
    }

    #[test]
    fn delegate_log_tail_is_bounded_redacted_and_keeps_latest_output() {
        use crate::runner::DelegateLogTail;

        let runner = runner_for_helper(10_000);
        let (tx, rx) = mpsc::channel();
        let prompt = format!(
            "{}\nAuthorization: Bearer sensitive-value\npath C:\\private folder\\report.txt\npath /srv/work/report.txt\nfinal \u{1f980}",
            "earlier output\n".repeat(5_000),
        );
        let req = sample_request("log-tail", &prompt);
        runner
            .start(
                &req,
                &helper_plan("echo", &prompt),
                Arc::new(ChannelSink::new(tx)),
            )
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
            DelegateState::Completed
        );

        let (logs, truncated) = runner
            .log_tail(&req.run_id, DelegateLogTail::MAX_BYTES)
            .unwrap();
        assert!(truncated);
        assert!(logs.len() <= DelegateLogTail::MAX_BYTES);
        assert!(!logs.contains("sensitive-value"));
        assert!(!logs.contains("private folder"));
        assert!(!logs.contains("/srv/work"));
        assert_eq!(logs.matches("<redacted>").count(), 3);
        let (tail, truncated) = runner.log_tail(&req.run_id, 10).unwrap();
        assert!(truncated);
        assert_eq!(tail, "final \u{1f980}");
    }

    #[test]
    fn delegate_log_cursor_counts_only_redacted_bytes() {
        use crate::runner::{DelegateLogTail, LogCursor};

        let entry = Arc::new(ActiveRun {
            seq: 0,
            provider: AgentProvider::Freehand,
            has_session_id: false,
            last_activity: Mutex::new(Instant::now()),
            log_tail: Mutex::new(DelegateLogTail::new(1)),
            child: Mutex::new(None),
            control: Mutex::new(ControlState {
                cancel_requested: false,
                terminal_state: None,
                output: None,
                done: false,
            }),
            cvar: Condvar::new(),
        });
        let (tx, _rx) = mpsc::sync_channel(1);
        let mut output = StreamOutput {
            tx,
            run_id: "log-cursor".into(),
            parent_thread_id: "thr-parent".into(),
            stream: OutputStream::Stdout,
            remaining: 0,
            truncated: false,
            text_remaining: 0,
            sanitizer: LineSanitizer::default(),
            log_sanitizer: LineSanitizer::default(),
            entry: Arc::clone(&entry),
        };
        let first_chunk = "café\n".as_bytes();
        output.read(&first_chunk[..4]);
        output.read(&first_chunk[4..]);
        let page = entry.log_tail.lock().unwrap().page(None, 64).unwrap();
        let cursor = LogCursor::parse(page.next_cursor.as_deref().unwrap()).unwrap();
        assert_eq!(page.into_tail(), Some(("café\n".into(), false)));

        output.read(b"path C:\\private folder\\report.txt\n");
        output.read("日本語\n".as_bytes());
        let delta = entry
            .log_tail
            .lock()
            .unwrap()
            .page(Some(cursor), 64)
            .unwrap();
        let mut expected = DelegateLogTail::new(1);
        expected.append_redacted("café\n<redacted>\n日本語\n");
        assert_eq!(
            delta.next_cursor,
            expected.page(None, 64).unwrap().next_cursor
        );
        assert_eq!(
            delta.into_tail(),
            Some(("<redacted>\n日本語\n".into(), false))
        );
    }

    #[test]
    fn subprocess_success_captures_stdout_and_roundtrips_stdin_prompt() {
        let runner = runner_for_helper(10_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let prompt = "hello from stdin 🦀 line1\nline2";
        let req = sample_request("run-echo-1", prompt);
        let plan = helper_plan("echo", prompt);

        let handle = runner.start(&req, &plan, sink).unwrap();
        assert_eq!(handle.state, DelegateState::Working);

        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("completion event");
        assert_eq!(event.run_id, "run-echo-1");
        assert_eq!(event.parent_thread_id, "thr-parent");
        assert_eq!(event.provider, "freehand");
        assert_eq!(event.state, DelegateState::Completed);
        assert!(
            event
                .summary
                .as_deref()
                .unwrap_or_default()
                .contains(&format!("ECHO:{prompt}"))
        );

        let out = runner.output("run-echo-1").expect("recorded output");
        assert_eq!(out.state, DelegateState::Completed);
        assert_eq!(out.exit_code, Some(0));
        assert!(!out.stdout_truncated);
        assert!(!out.timed_out);
        assert!(!out.cancelled);
        assert!(out.stdout.contains(&format!("ECHO:{prompt}")));

        // Exactly one terminal event.
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn subprocess_nonzero_exit_emits_structured_failure() {
        let runner = runner_for_helper(10_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-fail-1", "trigger failure");
        let plan = helper_plan("fail", "trigger failure");

        runner.start(&req, &plan, sink).unwrap();
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("failure event");
        assert_eq!(event.state, DelegateState::Failed);
        let summary = event.summary.as_deref().unwrap_or_default();
        assert!(summary.contains("42"), "summary={summary:?}");
        assert!(
            summary.contains("boom: simulated non-zero exit"),
            "summary={summary:?}"
        );

        let out = runner.output("run-fail-1").expect("recorded output");
        assert_eq!(out.state, DelegateState::Failed);
        assert_eq!(out.exit_code, Some(42));
        assert!(out.stderr.contains("boom: simulated non-zero exit"));
        assert!(!out.timed_out);
        assert!(!out.cancelled);

        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn subprocess_oversized_multibyte_stdout_truncates_safely_at_cap() {
        let runner = runner_for_helper(15_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-oversized-1", "emit big utf8");
        let plan = helper_plan("oversized_utf8", "emit big utf8");

        runner.start(&req, &plan, sink).unwrap();
        let event = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("oversized completion event");
        assert_eq!(event.state, DelegateState::Completed);
        let summary = event.summary.as_deref().unwrap_or_default();
        assert!(summary.len() <= MAX_SUMMARY_BYTES);
        assert!(summary.ends_with("[truncated]"));

        let out = runner.output("run-oversized-1").expect("recorded output");
        assert_eq!(out.exit_code, Some(0));
        assert!(out.stdout_truncated);
        assert!(out.stdout.len() <= MAX_CAPTURE_BYTES);
        // Truncated capture drops the incomplete trailing line (at most one 11-byte
        // "🦀中éA\n" pattern) so cut-off tokens are never flushed unredacted.
        assert!(out.stdout.len() >= MAX_CAPTURE_BYTES - 16);
        assert!(!out.stdout.contains('\u{FFFD}'));
        assert!(out.stdout.contains("🦀中éA"));

        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn delegate_exempts_only_its_active_parent() {
        let fix = crate::worktrees::tests::TempGitFixture::new("example-requester");
        let db = fix.outside.join("example.sqlite");
        let conn = crate::t3_integration::tests::active_parent(&db);
        conn.execute(
            "INSERT INTO projection_projects VALUES(1,?1,NULL)",
            [fix.repo.to_str().unwrap()],
        )
        .unwrap();
        let mut runner = runner_for_helper(30_000);
        runner.bridge_db = Some(db);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));
        let mut plan = helper_plan("echo", "hello");
        plan.cwd = Some(fix.repo.clone());
        runner
            .start(&sample_request("allowed", "hello"), &plan, sink.clone())
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
            DelegateState::Completed
        );

        conn.execute_batch(
            "INSERT INTO orchestration_v2_projection_threads VALUES('other',1,'{}');
             INSERT INTO orchestration_v2_projection_runs VALUES('other',NULL);",
        )
        .unwrap();
        assert!(matches!(
            runner.start(&sample_request("blocked", "hello"), &plan, sink),
            Err(RunnerError::ExecutionFailed(reason)) if reason == "checkout busy or unresolved"
        ));
    }

    #[test]
    fn delegate_without_cwd_skips_bridge_admission() {
        let fix = crate::worktrees::tests::TempGitFixture::new("example-no-cwd");
        let mut runner = runner_for_helper(30_000);
        runner.bridge_db = Some(fix.outside.join("missing.sqlite"));
        let (tx, rx) = mpsc::channel();
        runner
            .start(
                &sample_request("no-cwd", "hello"),
                &helper_plan("echo", "hello"),
                Arc::new(ChannelSink::new(tx)),
            )
            .unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(10)).unwrap().state,
            DelegateState::Completed
        );
    }

    #[test]
    fn delegate_holds_checkout_until_reaped() {
        let fix = crate::worktrees::tests::TempGitFixture::new("example-delegate");
        let service = crate::worktrees::WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        service.create("example", "example", None, None).unwrap();
        let runner = runner_for_helper(30_000);
        let (tx, rx) = mpsc::channel();
        let mut plan = helper_plan("hang", "hang");
        plan.cwd = Some(fix.worktree_root.join("example"));
        let req = sample_request("example", "hang");
        runner.start(&req, &plan, Arc::new(ChannelSink::new(tx))).unwrap();
        assert!(matches!(
            service.remove("example", true),
            Err(crate::worktrees::WorktreeError::Conflict(_))
        ));
        assert!(fix.worktree_root.join("example/README.md").is_file());
        runner.cancel("example").unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().state, DelegateState::Cancelled);
        assert!(service.remove("example", true).unwrap().removed);
    }

    #[test]
    fn subprocess_cancel_kills_child_promptly_and_emits_cancelled_once() {
        let runner = runner_for_helper(30_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-cancel-1", "hang until cancelled");
        let plan = helper_plan("hang", "hang until cancelled");

        runner.start(&req, &plan, sink).unwrap();
        thread::sleep(Duration::from_millis(80));

        let started_cancel = Instant::now();
        let outcome = runner.cancel("run-cancel-1").unwrap();
        let elapsed = started_cancel.elapsed();
        assert_eq!(outcome, CancelOutcome::Cancelled);
        assert!(
            elapsed < Duration::from_secs(5),
            "cancel took too long: {elapsed:?}"
        );

        let event = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cancelled event");
        assert_eq!(event.state, DelegateState::Cancelled);

        let out = runner.output("run-cancel-1").expect("recorded output");
        assert_eq!(out.state, DelegateState::Cancelled);
        assert!(out.cancelled);
        assert!(!out.timed_out);
        assert_eq!(runner.active_count(), 0);

        // Second cancel is idempotent and does not emit a duplicate event.
        assert_eq!(
            runner.cancel("run-cancel-1").unwrap(),
            CancelOutcome::AlreadyTerminal(DelegateState::Cancelled)
        );
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn subprocess_timeout_kills_hung_child_promptly_and_emits_failed() {
        let runner = runner_for_helper(250);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-timeout-1", "hang until timeout");
        let plan = helper_plan("hang", "hang until timeout");

        let started = Instant::now();
        runner.start(&req, &plan, sink).unwrap();

        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("timeout failure event");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(4),
            "timeout took too long: {elapsed:?}"
        );
        assert_eq!(event.state, DelegateState::Failed);
        assert!(
            event
                .summary
                .as_deref()
                .unwrap_or_default()
                .contains("timed out after 250ms")
        );

        let out = runner.output("run-timeout-1").expect("recorded output");
        assert_eq!(out.state, DelegateState::Failed);
        assert!(out.timed_out);
        assert!(!out.cancelled);
        assert_eq!(runner.active_count(), 0);

        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    }

    #[test]
    fn session_service_rejects_freehand_before_persistence() {
        let root = temp_root("fw-subproc-freehand-svc");
        let store = ThreadStore::open(&root).unwrap();
        let stub = Arc::new(crate::runner::StubAgentRunner::new());
        let svc = SessionService::new(store, stub.clone());
        let now = Utc::now();

        svc.create_thread(
            NewThread {
                id: Some("p-fh".into()),
                title: "Parent".into(),
                provider: "freehand".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        let error = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("d-fh".into()),
                    parent_thread_id: "p-fh".into(),
                    provider: "freehand".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Run checks".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(error, ServiceError::InvalidInput(ref message) if message.contains("permission enforcement is unverified")));
        assert!(matches!(svc.get_delegate("d-fh"), Err(ServiceError::NotFound(_))));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grandchild_spawned_immediately_is_killed_after_direct_child_exits() {
        let root = temp_root("fw-subproc-grandchild-exit");
        let ready_file = root.join("gc_ready.txt");
        let runner = runner_for_helper(10_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-gc-exit-1", "go");
        let mut plan = helper_plan("spawn_grandchild_and_exit", "go");
        plan.stdin_prompt = None;
        plan.env.insert(
            GRANDCHILD_READY_ENV.to_owned(),
            ready_file.to_string_lossy().into_owned(),
        );

        let started = Instant::now();
        runner.start(&req, &plan, sink).unwrap();

        // Must complete promptly within grace period, not wait 6s for grandchild.
        let event = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("terminal event should fire promptly despite surviving grandchild");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(4),
            "grandchild pipe hang delayed completion: {elapsed:?}"
        );
        assert_eq!(event.state, DelegateState::Completed);

        let out = runner.output("run-gc-exit-1").expect("recorded output");
        assert_eq!(out.exit_code, Some(0));
        assert!(
            out.stdout.contains("PARENT_DONE"),
            "stdout={:?}",
            out.stdout
        );

        // ChildGuard drop on completion should also have terminated the grandchild.
        let port = wait_for_ready_port(&ready_file, Duration::from_secs(1));
        assert_port_closed_promptly(port, Duration::from_secs(2));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn grandchild_tree_killed_promptly_on_timeout() {
        let root = temp_root("fw-subproc-grandchild-timeout");
        let ready_file = root.join("gc_ready.txt");
        let runner = runner_for_helper(2_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-gc-timeout-1", "go");
        let mut plan = helper_plan("spawn_grandchild_and_hang", "go");
        plan.env.insert(
            GRANDCHILD_READY_ENV.to_owned(),
            ready_file.to_string_lossy().into_owned(),
        );

        let started = Instant::now();
        runner.start(&req, &plan, sink).unwrap();

        // Confirm grandchild is actually alive before timeout fires.
        let port = wait_for_ready_port(&ready_file, Duration::from_secs(2));
        assert!(
            TcpStream::connect(format!("127.0.0.1:{port}")).is_ok(),
            "grandchild should be alive before timeout"
        );

        let event = rx
            .recv_timeout(Duration::from_secs(4))
            .expect("timeout event should fire promptly");
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(4_500),
            "timeout + tree kill took too long: {elapsed:?}"
        );
        assert_eq!(event.state, DelegateState::Failed);
        assert!(
            event
                .summary
                .as_deref()
                .unwrap_or_default()
                .contains("timed out after 2000ms")
        );

        // Grandchild must be dead promptly (not sleeping for 6s).
        assert_port_closed_promptly(port, Duration::from_secs(2));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancel_on_hung_child_returns_promptly_and_kills_grandchild() {
        let root = temp_root("fw-subproc-grandchild-cancel");
        let ready_file = root.join("gc_ready.txt");
        let runner = runner_for_helper(30_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-gc-cancel-1", "go");
        let mut plan = helper_plan("spawn_grandchild_and_hang", "go");
        plan.env.insert(
            GRANDCHILD_READY_ENV.to_owned(),
            ready_file.to_string_lossy().into_owned(),
        );

        runner.start(&req, &plan, sink).unwrap();

        let port = wait_for_ready_port(&ready_file, Duration::from_secs(3));
        assert!(
            TcpStream::connect(format!("127.0.0.1:{port}")).is_ok(),
            "grandchild should be alive before cancel"
        );

        let cancel_started = Instant::now();
        let outcome = runner.cancel("run-gc-cancel-1").unwrap();
        let cancel_elapsed = cancel_started.elapsed();
        assert_eq!(outcome, CancelOutcome::Cancelled);
        assert!(
            cancel_elapsed < Duration::from_secs(3),
            "cancel took too long: {cancel_elapsed:?}"
        );

        let event = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cancelled event");
        assert_eq!(event.state, DelegateState::Cancelled);

        // Grandchild must be terminated immediately by process-tree kill.
        assert_port_closed_promptly(port, Duration::from_secs(2));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subprocess_capacity_rejects_excess_and_allows_retry_after_cancel() {
        assert_eq!(SubprocessRunnerConfig::default().max_concurrent_runs, 8);
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .allow_executable_path(helper_exe())
                .with_max_concurrent_runs(1),
        );
        let sink = Arc::new(RecordingSink::new());
        let plan = helper_plan("hang", "x");
        let first = sample_request("run-1", "x");
        let second = sample_request("run-2", "x");

        runner.start(&first, &plan, sink.clone()).unwrap();
        assert!(matches!(
            runner.start(&second, &plan, sink.clone()),
            Err(RunnerError::AtCapacity { limit: 1 })
        ));
        assert_eq!(runner.retained_count(), 1);
        assert_eq!(
            runner.cancel(&first.run_id).unwrap(),
            CancelOutcome::Cancelled
        );
        runner.start(&second, &plan, sink).unwrap();
        assert_eq!(
            runner.cancel(&second.run_id).unwrap(),
            CancelOutcome::Cancelled
        );
    }

    #[test]
    fn passing_a_permit_to_an_uncapped_runner_releases_the_owners_slot() {
        let capped = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default().with_max_concurrent_runs(1),
        );
        let uncapped = crate::runner::StubAgentRunner::new();
        let permit = capped.reserve_capacity().unwrap();
        assert!(matches!(
            capped.reserve_capacity(),
            Err(RunnerError::AtCapacity { limit: 1 })
        ));

        uncapped
            .start_reserved(
                &sample_request("run-with-foreign-permit", "hi"),
                &helper_plan("echo", "hi"),
                Arc::new(RecordingSink::new()),
                permit,
            )
            .unwrap();

        assert!(capped.reserve_capacity().is_ok());
    }

    struct BlockingCompletionSink {
        entered: mpsc::Sender<CompletionEvent>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl CompletionSink for BlockingCompletionSink {
        fn emit(&self, event: CompletionEvent) {
            self.entered.send(event).unwrap();
            let _ = self.release.lock().unwrap().recv();
        }
    }

    #[test]
    fn blocked_terminal_callback_does_not_hold_execution_capacity() {
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .allow_executable_path(helper_exe())
                .with_max_concurrent_runs(1),
        );
        let (entered, observed) = mpsc::channel();
        let (unblock, release) = mpsc::channel();
        let plan = helper_plan("echo", "hi");
        runner
            .start(
                &sample_request("run-terminal-blocked", "hi"),
                &plan,
                Arc::new(BlockingCompletionSink {
                    entered,
                    release: Mutex::new(release),
                }),
            )
            .unwrap();
        assert_eq!(
            observed.recv_timeout(Duration::from_secs(5)).unwrap().state,
            DelegateState::Completed
        );

        let (completed, finished) = mpsc::channel();
        let second = sample_request("run-while-terminal-blocked", "hi");
        let permit = runner.reserve_capacity().unwrap();
        runner
            .start_reserved(
                &second,
                &plan,
                Arc::new(ChannelSink::new(completed)),
                permit,
            )
            .unwrap();
        let event = finished.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.run_id, second.run_id);
        assert_eq!(event.state, DelegateState::Completed);
        unblock.send(()).unwrap();
    }

    #[test]
    fn blocked_terminal_callbacks_backpressure_starts_until_delivery_finishes() {
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .allow_executable_path(helper_exe())
                .with_max_concurrent_runs(1)
                .with_max_retained_finished_runs(1),
        );
        let plan = helper_plan("echo", "hi");
        let (entered, observed) = mpsc::channel();
        let mut blockers = Vec::new();
        for run_id in ["run-blocked-first", "run-blocked-second"] {
            let (unblock, release) = mpsc::channel();
            blockers.push(unblock);
            runner
                .start(
                    &sample_request(run_id, "hi"),
                    &plan,
                    Arc::new(BlockingCompletionSink {
                        entered: entered.clone(),
                        release: Mutex::new(release),
                    }),
                )
                .unwrap();
            let event = observed.recv_timeout(Duration::from_secs(5)).unwrap();
            assert_eq!(event.run_id, run_id);
            assert_eq!(event.state, DelegateState::Completed);
            assert!(runner.output(run_id).is_some());
        }

        let retry = sample_request("run-after-backpressure", "hi");
        let (completed, finished) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(completed));
        assert_eq!(runner.active_count(), 0);
        for _ in 0..3 {
            assert!(matches!(
                runner.start(&retry, &plan, sink.clone()),
                Err(RunnerError::AtCapacity { limit: 2 })
            ));
            assert!(matches!(
                runner.reserve_capacity(),
                Err(RunnerError::AtCapacity { limit: 2 })
            ));
        }
        assert_eq!(runner.retained_count(), 2);

        blockers.pop().unwrap().send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let permit = loop {
            match runner.reserve_capacity() {
                Ok(permit) => break permit,
                Err(RunnerError::AtCapacity { limit: 2 }) if Instant::now() < deadline => {
                    thread::sleep(POLL_INTERVAL);
                }
                other => panic!("expected capacity after delivery, got {other:?}"),
            }
        };
        runner.start_reserved(&retry, &plan, sink, permit).unwrap();
        let event = finished.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event.run_id, retry.run_id);
        assert_eq!(event.state, DelegateState::Completed);
    }

    #[test]
    fn subprocess_completion_event_sanitizes_summary() {
        let runner = runner_for_helper(10_000);
        let (tx, rx) = mpsc::channel();
        let raw = "\x1b[31mé\x1b[0m\n\ttext\x1b]0;title\x07\x00\x08\r\x7f";
        let req = sample_request("run-summary", raw);
        runner
            .start(
                &req,
                &helper_plan("echo", raw),
                Arc::new(ChannelSink::new(tx)),
            )
            .unwrap();
        let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let summary = event.summary.unwrap();
        assert!(summary.ends_with("ECHO:é\n\ttext"), "{summary:?}");
        assert!(
            !summary
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        );
        assert!(
            runner
                .output(&req.run_id)
                .unwrap()
                .stdout
                .ends_with("ECHO:é\n\ttext")
        );
        assert!(
            !runner
                .output(&req.run_id)
                .unwrap()
                .stdout
                .chars()
                .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\t'))
        );
        assert_eq!(
            format_failure_summary(Some(42), "\x1b[31m", raw),
            "exited with code 42: é\n\ttext"
        );
        assert_eq!(
            format_timeout_summary(10, raw),
            "timed out after 10ms: é\n\ttext"
        );
    }

    #[test]
    fn stream_redactor_catches_midline_auth_and_json_secrets_without_overredacting_ci_env() {
        let bearer = sanitize_stream_text("> Authorization: Bearer opaqueTOKEN123\n");
        assert_eq!(bearer, "> Authorization: <redacted>\n");
        assert!(!bearer.contains("opaqueTOKEN123"));

        let token_scheme = sanitize_stream_text("> Authorization: Token opaqueTOKEN456\n");
        assert_eq!(token_scheme, "> Authorization: <redacted>\n");
        assert!(!token_scheme.contains("opaqueTOKEN456"));

        let json_secret = sanitize_stream_text("{\"token\":\"abc123def\"}\n");
        assert_eq!(json_secret, "{\"token\":\"<redacted>\"}\n");
        assert!(!json_secret.contains("abc123def"));

        let harmless_json =
            sanitize_stream_text("{\"type\":\"assistant\",\"env\":\"CI=true\",\"ok\":true}\n");
        assert_eq!(
            harmless_json,
            "{\"type\":\"assistant\",\"env\":\"CI=true\",\"ok\":true}\n"
        );

        let mixed_json = sanitize_stream_text(
            "{\"type\":\"debug\",\"env\":\"CI=true\",\"header\":\"> Authorization: Bearer opaqueTOKEN789\",\"token\":\"abc123def\"}\n",
        );
        assert_eq!(
            mixed_json,
            "{\"type\":\"debug\",\"env\":\"CI=true\",\"header\":\"> Authorization: <redacted>\",\"token\":\"<redacted>\"}\n"
        );
        assert!(!mixed_json.contains("opaqueTOKEN789"));
        assert!(!mixed_json.contains("abc123def"));
        assert!(mixed_json.contains("CI=true"));
    }

    #[test]
    fn completion_summary_run_output_and_persisted_delegate_redact_all_secrets() {
        let root = temp_root("fw-subproc-secret-redaction");
        let store = ThreadStore::open(&root).unwrap();
        let now = Utc::now();
        store
            .create_thread(
                NewThread {
                    id: Some("thr-secret".into()),
                    title: "Secret Redaction".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    project_id: None,
                },
                now,
            )
            .unwrap();

        let runner = Arc::new(runner_for_helper(10_000));
        let service = SessionService::new(store.clone(), runner.clone());

        let sk = ["sk", "-ant-", "abcdefghijklmnop"].concat();
        let begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
        let end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
        let secret_payload = format!(
            "ok line\n\
             credential {sk}\n\
             {begin}\n\
             MIIEsupersecretprivatekeybody\n\
             {end}\n\
             > Authorization: Bearer opaqueTOKEN123\n\
             > Authorization: Token opaqueTOKEN456\n\
             {{\"token\":\"abc123def\",\"env\":\"CI=true\"}}\n"
        );

        let req = RunRequest {
            run_id: "run-secret-1".into(),
            parent_thread_id: "thr-secret".into(),
            provider: AgentProvider::Freehand,
            model: "claude-opus-4-6".into(),
            prompt: secret_payload.clone(),
            worktree: None,
            permission_mode: PermissionMode::default(),
        };
        let plan = helper_plan("echo_both", &secret_payload);

        // Drive through runner directly to inspect live chunks, CompletionEvent, and RunOutput.
        let (direct_tx, direct_rx) = mpsc::channel();
        runner
            .start(&req, &plan, Arc::new(StreamingSink(direct_tx)))
            .unwrap();

        let mut streamed_stdout = String::new();
        let mut streamed_stderr = String::new();
        let completion = loop {
            match direct_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("stream event")
            {
                StreamEvent::Output(chunk) if chunk.stream == OutputStream::Stdout => {
                    streamed_stdout.push_str(&chunk.text);
                }
                StreamEvent::Output(chunk) => {
                    streamed_stderr.push_str(&chunk.text);
                }
                StreamEvent::Complete(ev) => break ev,
            }
        };
        assert_eq!(completion.state, DelegateState::Completed);
        let summary = completion.summary.as_deref().unwrap_or_default();
        let run_output = runner.output("run-secret-1").expect("run output");

        // Verify failure and timeout summary formatters also redact secrets & PEM blocks.
        let fail_summary = format_failure_summary(Some(1), &secret_payload, "");
        let timeout_summary = format_timeout_summary(500, &secret_payload);

        for (label, text) in [
            ("live stdout stream", streamed_stdout.as_str()),
            ("live stderr stream", streamed_stderr.as_str()),
            ("completion summary", summary),
            ("RunOutput.stdout", run_output.stdout.as_str()),
            ("RunOutput.stderr", run_output.stderr.as_str()),
            ("failure summary", fail_summary.as_str()),
            ("timeout summary", timeout_summary.as_str()),
        ] {
            for leaked in [
                sk.as_str(),
                "abcdefghijklmnop",
                "MIIEsupersecretprivatekeybody",
                "opaqueTOKEN123",
                "opaqueTOKEN456",
                "abc123def",
            ] {
                assert!(
                    !text.contains(leaked),
                    "{label} leaked {leaked:?}: {text:?}"
                );
            }
            assert!(
                text.contains("CI=true"),
                "{label} over-redacted harmless CI=true: {text:?}"
            );
            assert!(
                text.contains("<redacted>"),
                "{label} missing <redacted> marker: {text:?}"
            );
        }

        // Also confirm persisted DelegateRun (backing GET /v1/delegates/:id) stores the sanitized summary.
        let persisted = store
            .create_delegate(
                crate::threads::NewDelegate {
                    id: Some("del-persisted-1".into()),
                    parent_thread_id: "thr-secret".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    worktree: None,
                },
                now,
            )
            .unwrap();
        let finished = store
            .transition_delegate(
                &persisted.id,
                DelegateState::Completed,
                completion.summary.clone(),
                now,
            )
            .unwrap();
        let fetched = service.get_delegate(&finished.id).unwrap();
        let fetched_summary = fetched.summary.as_deref().unwrap_or_default();
        assert!(!fetched_summary.contains(&sk));
        assert!(!fetched_summary.contains("MIIEsupersecretprivatekeybody"));
        assert!(!fetched_summary.contains("opaqueTOKEN123"));
        assert!(!fetched_summary.contains("opaqueTOKEN456"));
        assert!(!fetched_summary.contains("abc123def"));
        assert!(fetched_summary.contains("CI=true"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reusing_finished_run_id_removes_previous_queue_entry() {
        let runner = runner_for_helper(10_000);
        let sink = Arc::new(RecordingSink::new());
        let hang = helper_plan("hang", "x");
        let echo = helper_plan("echo", "x");
        let anchor = sample_request("anchor", "x");
        runner.start(&anchor, &echo, sink.clone()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while runner.runs.lock().unwrap().finished_order.is_empty() {
            assert!(Instant::now() < deadline, "anchor never finished");
            thread::sleep(Duration::from_millis(10));
        }

        let reused = sample_request("reused", "x");
        for _ in 0..5 {
            runner.start(&reused, &hang, sink.clone()).unwrap();
            assert_eq!(runner.runs.lock().unwrap().finished_order.len(), 1);
            assert_eq!(
                runner.cancel(&reused.run_id).unwrap(),
                CancelOutcome::Cancelled
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            while runner.runs.lock().unwrap().finished_order.len() < 2 {
                assert!(Instant::now() < deadline, "reused run never finished");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn program_mapping_requires_allowlisted_name_for_bare_and_absolute_requests() {
        let path = helper_exe();
        let mut config = SubprocessRunnerConfig::default().with_program_path("mapped", &path);
        for program in ["mapped", &path] {
            let mut plan = helper_plan("echo", "x");
            plan.program = program.into();
            assert!(matches!(
                validate_plan_for_spawn(&plan, &config),
                Err(RunnerError::InvalidInput(message)) if message.contains("allowlist")
            ));
        }

        config = config.allow_program("mapped");
        for program in ["mapped", &path] {
            let mut plan = helper_plan("echo", "x");
            plan.program = program.into();
            assert_eq!(
                validate_plan_for_spawn(&plan, &config).unwrap().0,
                canonicalize_allowed_executable(Path::new(&path)).unwrap()
            );
        }
    }

    #[test]
    fn finished_runs_are_pruned_to_configured_cap() {
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(10_000)
                .allow_executable_path(helper_exe())
                .with_max_retained_finished_runs(2),
        );
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        for idx in 1..=4 {
            let run_id = format!("run-cap-{idx}");
            let req = sample_request(&run_id, "hi");
            let plan = helper_plan("echo", "hi");
            runner.start(&req, &plan, sink.clone()).unwrap();
            let ev = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("completion event");
            assert_eq!(ev.run_id, run_id);
            assert_eq!(ev.state, DelegateState::Completed);
        }

        // Wait briefly for MonitorCompletionGuard::drop to finish pruning after sink.emit().
        let deadline = Instant::now() + Duration::from_secs(2);
        while runner.retained_count() > 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }

        assert_eq!(runner.active_count(), 0);
        assert_eq!(runner.retained_count(), 2);
        assert!(runner.output("run-cap-1").is_none());
        assert!(runner.output("run-cap-2").is_none());
        assert!(runner.output("run-cap-3").is_some());
        assert!(runner.output("run-cap-4").is_some());
    }

    #[test]
    fn configured_canonical_program_path_resolves_bare_name_and_rejects_batch_scripts() {
        let root = temp_root("fw-subproc-program-paths");
        let cmd_script = root.join("wrapper.cmd");
        let bat_script = root.join("wrapper.bat");
        fs::write(&cmd_script, "@echo off\r\necho hi\r\n").unwrap();
        fs::write(&bat_script, "@echo off\r\necho hi\r\n").unwrap();

        // 1. Bare name mapped to a canonical absolute executable path via `with_program_path`.
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(10_000)
                .with_program_path("freehand", helper_exe()),
        );
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-mapped-1", "mapped-prompt");
        let mut plan = helper_plan("echo", "mapped-prompt");
        plan.program = "freehand".into();
        runner.start(&req, &plan, sink).unwrap();
        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("mapped completion event");
        assert_eq!(event.state, DelegateState::Completed);
        let out = runner.output("run-mapped-1").unwrap();
        assert!(out.stdout.contains("ECHO:mapped-prompt"));

        // 2. `.cmd` and `.bat` are always rejected even when explicitly allowlisted.
        let batch_runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .allow_executable_path(&cmd_script)
                .allow_executable_path(&bat_script)
                .with_program_path("claude", &cmd_script)
                .with_program_path("codex", &bat_script),
        );
        let rec = Arc::new(RecordingSink::new());
        for bad_prog in [
            cmd_script.to_string_lossy().into_owned(),
            bat_script.to_string_lossy().into_owned(),
            "claude".to_owned(),
            "codex".to_owned(),
            "tool.cmd".to_owned(),
            "tool.BAT".to_owned(),
            "./freehand".to_owned(),
            "sub/freehand".to_owned(),
        ] {
            let mut bad_plan = helper_plan("echo", "x");
            bad_plan.program = bad_prog.clone();
            let err = batch_runner
                .start(&sample_request("run-bad-prog", "x"), &bad_plan, rec.clone())
                .unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(_)),
                "expected InvalidInput for {bad_prog:?}, got {err:?}"
            );
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_plan_rejects_non_fw_env_keys() {
        let runner = runner_for_helper(5_000);
        let sink = Arc::new(RecordingSink::new());

        for bad_key in [
            "PATH",
            "PATHEXT",
            "LD_PRELOAD",
            "COMSPEC",
            "FW_",
            "FW_BAD=KEY",
            "fw_lowercase",
        ] {
            let mut plan = helper_plan("echo", "hi");
            plan.env.insert(bad_key.to_owned(), "evil".to_owned());
            let err = runner
                .start(&sample_request("run-bad-env", "hi"), &plan, sink.clone())
                .unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(_)),
                "expected InvalidInput for env key {bad_key:?}, got {err:?}"
            );
        }
        assert_eq!(runner.retained_count(), 0);
    }

    #[test]
    fn invalid_run_id_rejected_before_spawn() {
        let runner = runner_for_helper(5_000);
        let sink = Arc::new(RecordingSink::new());
        let plan = helper_plan("echo", "hi");

        for bad_id in ["", "../escape", "bad/id", "CON", "id with spaces"] {
            let req = sample_request(bad_id, "hi");
            let err = runner.start(&req, &plan, sink.clone()).unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(_)),
                "expected InvalidInput for run_id {bad_id:?}, got {err:?}"
            );
        }
        assert_eq!(runner.retained_count(), 0);
    }

    struct PanickingSink;

    impl CompletionSink for PanickingSink {
        fn emit(&self, _event: CompletionEvent) {
            panic!("simulated sink panic");
        }
    }

    #[test]
    fn monitor_drop_guard_marks_done_even_when_sink_panics() {
        let runner = runner_for_helper(10_000);
        let sink = Arc::new(PanickingSink);
        let req = sample_request("run-panic-sink", "hi");
        let plan = helper_plan("echo", "hi");

        runner.start(&req, &plan, sink).unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        while runner.active_count() > 0 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(runner.active_count(), 0);
        assert_eq!(
            runner.cancel("run-panic-sink").unwrap(),
            CancelOutcome::AlreadyTerminal(DelegateState::Completed)
        );
    }

    #[test]
    fn invalid_utf8_output_never_exceeds_max_capture_bytes() {
        // 1. Direct unit check on `truncate_utf8_bytes` with 0xFF (each becomes 3-byte U+FFFD).
        let raw = [0xFFu8; 32];
        for cap in 0..=40 {
            let (decoded, truncated) = truncate_utf8_bytes(&raw, cap);
            assert!(
                decoded.len() <= cap,
                "cap={cap}: decoded.len()={} exceeded cap",
                decoded.len()
            );
            if cap < raw.len() * 3 {
                assert!(truncated, "cap={cap} should mark truncated");
            }
        }

        // 2. End-to-end subprocess check with small `max_capture_bytes`.
        let cap = 64usize;
        let runner = SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(10_000)
                .with_max_capture_bytes(cap)
                .allow_executable_path(helper_exe()),
        );
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let req = sample_request("run-invalid-utf8", "go");
        let plan = helper_plan("invalid_utf8", "go");
        runner.start(&req, &plan, sink).unwrap();

        let event = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("invalid utf8 completion event");
        assert_eq!(event.state, DelegateState::Completed);

        let out = runner.output("run-invalid-utf8").expect("recorded output");
        assert!(
            out.stdout.len() <= cap,
            "stdout.len()={} exceeded max_capture_bytes={cap}",
            out.stdout.len()
        );
        assert!(out.stdout_truncated);
    }

    #[test]
    fn upper_env_masking_fails_closed_for_credential_vars_and_preserves_harmless_env() {
        for (input, secret) in [
            ("AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI123", "wJalrXUtnFEMI123"),
            ("SECRET_KEY_BASE=supersecretbase99", "supersecretbase99"),
            ("OPENAI_API_KEY_PROD=opaqueprodkey88", "opaqueprodkey88"),
            ("GITHUB_TOKEN_RO=opaquetokenro77", "opaquetokenro77"),
            ("DB_PASS=hunter2dbpass", "hunter2dbpass"),
            ("DB_PASS2=hunter2dbpass2", "hunter2dbpass2"),
            ("MY_KEY2=mykeyval22", "mykeyval22"),
            ("DB_PWD=hunter2dbpwd", "hunter2dbpwd"),
            ("MASTER_KEY_V2=masterkeyval66", "masterkeyval66"),
            ("MY_ACCESS_KEY_1=accesskeyval55", "accesskeyval55"),
            ("JWT_SIGNING_V1=jwtsignval44", "jwtsignval44"),
            ("HMAC_SIG_V1=hmacval33", "hmacval33"),
            ("OAUTH_CLIENT_V1=oauthval22", "oauthval22"),
            ("USER_CRED_1=credval11", "credval11"),
            ("SESSION_COOKIE_V2=cookieval00", "cookieval00"),
            ("BEARER_HEADER_V1=bearerval99", "bearerval99"),
            ("PRIVATE_CERT_V1=privateval88", "privateval88"),
            ("APIKEY_V2=apikeyval77", "apikeyval77"),
            ("AUTH_HEADER_V1=authval66", "authval66"),
            ("PASSPHRASE_FILE=passphraseval55", "passphraseval55"),
        ] {
            let clean = redact_stream_line(input);
            assert_eq!(clean, "<redacted>", "failed to redact {input}");
            assert!(!clean.contains(secret), "leaked {secret} in {clean:?}");
        }

        // Harmless env vars remain unredacted.
        assert_eq!(redact_stream_line("CI=true"), "CI=true");
        assert_eq!(redact_stream_line("RUST_LOG=info"), "RUST_LOG=info");
        assert_eq!(
            redact_stream_line(r#"{"token":"abc123def","env":"CI=true"}"#),
            r#"{"token":"<redacted>","env":"CI=true"}"#
        );
    }

    #[test]
    fn stream_value_span_blocks_escaped_quote_multi_tick_and_doubled_quote_bypasses() {
        let digest_escaped = redact_stream_line(
            r#"curl -H "Authorization: Digest username=\"Mufasa\", response=\"6629fae49393\"""#,
        );
        assert_eq!(digest_escaped, r#"curl -H "Authorization: <redacted>""#);
        assert!(!digest_escaped.contains("Mufasa"));
        assert!(!digest_escaped.contains("6629fae49393"));

        let secret_escaped = redact_stream_line(r#"curl -H "X-Secret: foo\"bar""#);
        assert_eq!(secret_escaped, r#"curl -H "X-Secret: <redacted>""#);
        assert!(!secret_escaped.contains("foo"));
        assert!(!secret_escaped.contains("bar"));

        let single_escaped = redact_stream_line(r#"curl -H 'X-Secret: foo\'bar'"#);
        assert_eq!(single_escaped, r#"curl -H 'X-Secret: <redacted>'"#);
        assert!(!single_escaped.contains("foo"));
        assert!(!single_escaped.contains("bar"));

        let double_ticks = redact_stream_line("user: bob, password: ``hunter2``, role: dev");
        assert_eq!(double_ticks, "user: bob, password: ``<redacted>``, role: dev");
        assert!(!double_ticks.contains("hunter2"));

        let unclosed_ticks = redact_stream_line("user: bob, password: ``hunter2");
        assert_eq!(unclosed_ticks, "user: bob, password: <redacted>");
        assert!(!unclosed_ticks.contains("hunter2"));

        let doubled_quotes = redact_stream_line(r#"user: bob, password: ""hunter2"", role: dev"#);
        assert_eq!(
            doubled_quotes,
            r#"user: bob, password: ""<redacted>"", role: dev"#
        );
        assert!(!doubled_quotes.contains("hunter2"));

        let doubled_unclosed = redact_stream_line(r#"user: bob, password: ""hunter2"#);
        assert_eq!(doubled_unclosed, "user: bob, password: <redacted>");
        assert!(!doubled_unclosed.contains("hunter2"));

        let doubled_single = redact_stream_line("user: bob, password: ''hunter2'', role: dev");
        assert_eq!(
            doubled_single,
            "user: bob, password: ''<redacted>'', role: dev"
        );
        assert!(!doubled_single.contains("hunter2"));

        let empty_json = redact_stream_line(r#"{"password":"","user":"bob"}"#);
        assert_eq!(empty_json, r#"{"password":"<redacted>","user":"bob"}"#);
    }

    #[test]
    fn single_line_json_escaped_pem_redacts_key_without_dropping_following_lines() {
        let begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
        let end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
        let input = format!(
            "before line\n\
             {{\"pem\":\"{begin}\\nMIIEsupersecretbody\\n{end}\\n\"}}\n\
             after single-line pem\n\
             {begin}\n\
             MIIEmultilinesecret\n\
             {end}\n\
             after multi-line pem\n"
        );
        let cleaned = sanitize_stream_text(&input);
        assert!(cleaned.contains("before line"), "{cleaned:?}");
        assert!(cleaned.contains("after single-line pem"), "{cleaned:?}");
        assert!(cleaned.contains("after multi-line pem"), "{cleaned:?}");
        assert!(!cleaned.contains("MIIEsupersecretbody"), "{cleaned:?}");
        assert!(!cleaned.contains("MIIEmultilinesecret"), "{cleaned:?}");
    }

    #[test]
    fn mixed_pem_cert_begin_and_private_key_end_does_not_latch_private_key_mode() {
        let cert_begin = ["-----BEGIN ", "CERTIFICATE-----"].concat();
        let key_begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
        let key_end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
        let input = format!(
            "before mixed line\n\
             {cert_begin} harmless cert note {key_end}\n\
             after mixed line must survive\n\
             {cert_begin} note {key_begin}\n\
             MIIEsecretbodyaftercert\n\
             {key_end}\n\
             after real key must survive\n"
        );
        let cleaned = sanitize_stream_text(&input);
        assert!(cleaned.contains("before mixed line"), "{cleaned:?}");
        assert!(
            cleaned.contains("after mixed line must survive"),
            "mixed BEGIN CERTIFICATE / END PRIVATE KEY line falsely latched private_key mode: {cleaned:?}"
        );
        assert!(!cleaned.contains("MIIEsecretbodyaftercert"), "{cleaned:?}");
        assert!(
            cleaned.contains("after real key must survive"),
            "{cleaned:?}"
        );
    }

    #[test]
    fn kill_and_reap_releases_child_mutex_before_waiting_and_cancel_completes_promptly() {
        let plan = helper_plan("hang", "x");
        let resolved = canonicalize_allowed_executable(Path::new(&plan.program)).unwrap();
        let plan_env = normalized_plan_env(&plan.env).unwrap();
        let mut cmd = build_std_command(
            &resolved,
            None,
            &plan,
            plan_env.as_ref(),
            PermissionMode::default(),
        );
        let guard = ChildGuard::spawn_in_tree(&mut cmd).unwrap();
        let child_lock = Arc::new(Mutex::new(Some(guard)));

        // Reaping takes the ChildGuard out of the mutex before kill_and_wait, leaving
        // the slot empty and immediately lockable.
        kill_and_reap(&child_lock);
        assert!(
            child_lock
                .try_lock()
                .expect("child lock must be uncontended")
                .is_none()
        );

        // Concurrent cancel() and runner drop on hanging children finish well before deadline.
        let runner = Arc::new(runner_for_helper(10_000));
        let sink = Arc::new(RecordingSink::new());
        let req = sample_request("run-cancel-lock", "x");
        runner.start(&req, &plan, sink).unwrap();

        let started = Instant::now();
        let outcome = runner.cancel(&req.run_id).unwrap();
        assert_eq!(outcome, CancelOutcome::Cancelled);
        assert!(
            started.elapsed() < Duration::from_millis(CANCEL_WAIT_DEADLINE_MS),
            "cancel took {:?}, approaching CANCEL_WAIT_DEADLINE_MS",
            started.elapsed()
        );
    }

    #[test]
    fn redacts_cookie_set_cookie_and_authorization_through_end_of_line() {
        let cookie = redact_stream_line("Cookie: _ga=1; sessionid=abc123");
        assert_eq!(cookie, "Cookie: <redacted>");
        assert!(!cookie.contains("sessionid"));
        assert!(!cookie.contains("abc123"));

        let set_cookie = redact_stream_line("Set-Cookie: sid=xyz789; HttpOnly; Secure; Path=/");
        assert_eq!(set_cookie, "Set-Cookie: <redacted>");
        assert!(!set_cookie.contains("xyz789"));

        let auth = redact_stream_line("Authorization: Custom foo=1; param=tok999");
        assert_eq!(auth, "Authorization: <redacted>");
        assert!(!auth.contains("tok999"));

        let curl_cookie =
            redact_stream_line(r#"curl -H "Cookie: _ga=1; sessionid=abc123" https://example.com"#);
        assert_eq!(
            curl_cookie,
            r#"curl -H "Cookie: <redacted>" https://example.com"#
        );
        assert!(!curl_cookie.contains("sessionid"));

        let json_cookie =
            redact_stream_line(r#"{"cookie":"_ga=1; sessionid=abc123","user":"bob"}"#);
        assert_eq!(json_cookie, r#"{"cookie":"<redacted>","user":"bob"}"#);
    }

    #[test]
    fn redacts_cli_secret_flags_with_whitespace_separator() {
        let pass = redact_stream_line("cli --password hunter2 --user bob");
        assert_eq!(pass, "cli --password <redacted> --user bob");
        assert!(!pass.contains("hunter2"));

        let tok = redact_stream_line("cli --token abc123");
        assert_eq!(tok, "cli --token <redacted>");
        assert!(!tok.contains("abc123"));

        let api_key = redact_stream_line("cli --api-key xyz --verbose");
        assert_eq!(api_key, "cli --api-key <redacted> --verbose");
        assert!(!api_key.contains("xyz"));

        let quoted = redact_stream_line(r#"cli --password "my secret pass" --user bob"#);
        assert_eq!(quoted, r#"cli --password "<redacted>" --user bob"#);
        assert!(!quoted.contains("secret"));

        let single_quoted = redact_stream_line("cli --token 'single quoted' --ok");
        assert_eq!(single_quoted, "cli --token '<redacted>' --ok");
        assert!(!single_quoted.contains("single"));

        let nested = redact_stream_line(r#"sh -c "tool --api-key secretval""#);
        assert_eq!(nested, r#"sh -c "tool --api-key <redacted>""#);
        assert!(!nested.contains("secretval"));

        let bool_before_secret = redact_stream_line("cli --use-token --api-key supersecret");
        assert_eq!(bool_before_secret, "cli --use-token --api-key <redacted>");
        assert!(!bool_before_secret.contains("supersecret"));

        let harmless = "cli --model gpt-5 --verbose";
        assert_eq!(redact_stream_line(harmless), harmless);
    }

    #[test]
    fn wait_and_snapshot_drops_partial_tail_when_truncated_or_before_eof() {
        // Case 1: capture truncated mid-line before newline — drop partial tail so cut-off
        // token prefixes are never exposed.
        let truncated_cap = StreamCapture::new();
        {
            let mut state = truncated_cap.buf.lock().unwrap();
            state
                .bytes
                .extend_from_slice(b"ok line\nBearer ghp_partial_cut");
            state.truncated = true;
            state.eof = true;
        }
        let (out, truncated) =
            truncated_cap.wait_and_snapshot(Instant::now() + Duration::from_secs(1), 1024);
        assert!(truncated);
        assert_eq!(out, "ok line\n");
        assert!(!out.contains("ghp_partial"));

        // Case 2: drain deadline expired before EOF — also drop partial tail.
        let pre_eof_cap = StreamCapture::new();
        {
            let mut state = pre_eof_cap.buf.lock().unwrap();
            state
                .bytes
                .extend_from_slice(b"ok line\nBearer ghp_partial_cut");
            state.truncated = false;
            state.eof = false;
        }
        let (out, _truncated) = pre_eof_cap.wait_and_snapshot(Instant::now(), 1024);
        assert_eq!(out, "ok line\n");
        assert!(!out.contains("ghp_partial"));

        // Case 3: complete non-truncated EOF preserves a benign trailing partial line.
        let complete_cap = StreamCapture::new();
        {
            let mut state = complete_cap.buf.lock().unwrap();
            state.bytes.extend_from_slice(b"ok line\nfinal partial");
            state.truncated = false;
            state.eof = true;
        }
        let (out, truncated) =
            complete_cap.wait_and_snapshot(Instant::now() + Duration::from_secs(1), 1024);
        assert!(!truncated);
        assert_eq!(out, "ok line\nfinal partial");
    }

    #[cfg(windows)]
    #[test]
    fn windows_child_env_applies_case_insensitive_overrides() {
        let plan_env: BTreeMap<String, String> = BTreeMap::from([
            ("FW_PROVIDER".into(), "old".into()),
            ("FW_Provider".into(), "claude".into()),
            ("Enable_Tool_Search".into(), "auto:0".into()),
        ]);
        assert!(
            plan_env
                .keys()
                .all(|key| is_allowed_plan_env_key(AgentProvider::Claude, key))
        );
        let normalized = normalized_plan_env(&plan_env).unwrap();
        let built = build_child_env(AgentProvider::Claude, &normalized, |key| {
            (key == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
        });

        assert_eq!(built.len(), 2);
        assert_eq!(built[OsStr::new("FW_PROVIDER")], "claude");
        assert_eq!(built[OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)], "auto:0");
    }

    #[test]
    fn build_child_env_isolates_daemon_secrets_and_cross_provider_keys_for_all_providers() {
        let relative_plus_abs_path = if cfg!(windows) {
            OsString::from(r".;relative\bin;C:\Windows\System32;C:\Tools")
        } else {
            OsString::from(".:./bin:/usr/bin:/usr/local/bin")
        };
        let parent_env: HashMap<&str, OsString> = HashMap::from([
            ("PATH", relative_plus_abs_path),
            ("SYSTEMROOT", OsString::from(r"C:\Windows")),
            ("HOME", OsString::from("/home/example")),
            ("DAEMON_BEARER_TOKEN", OsString::from("super-secret-token")),
            ("AWS_SECRET_ACCESS_KEY", OsString::from("aws-secret")),
            ("FW_PARENT_PRIVATE", OsString::from("must-not-inherit")),
            ("ANTHROPIC_API_KEY", OsString::from("sk-ant-only")),
            ("OPENAI_API_KEY", OsString::from("sk-openai-only")),
            ("GEMINI_API_KEY", OsString::from("sk-gemini-only")),
            ("BONSAI_API_KEY", OsString::from("sk-bonsai-only")),
            ("FREEHAND_API_KEY", OsString::from("sk-freehand-only")),
        ]);
        let mut plan_env = BTreeMap::new();
        plan_env.insert("FW_RUN_ID".into(), "del_iso".into());

        let cases = [
            (AgentProvider::Claude, "ANTHROPIC_API_KEY", "sk-ant-only"),
            (AgentProvider::Codex, "OPENAI_API_KEY", "sk-openai-only"),
            (AgentProvider::Agy, "GEMINI_API_KEY", "sk-gemini-only"),
            (AgentProvider::Bonsai, "BONSAI_API_KEY", "sk-bonsai-only"),
            (
                AgentProvider::Freehand,
                "FREEHAND_API_KEY",
                "sk-freehand-only",
            ),
        ];
        let all_provider_keys = [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GEMINI_API_KEY",
            "BONSAI_API_KEY",
            "FREEHAND_API_KEY",
        ];

        for (provider, expected_key, expected_val) in cases {
            let built = build_child_env(provider, &plan_env, |k| parent_env.get(k).cloned());
            assert_eq!(
                built.get(OsStr::new("FW_RUN_ID")),
                Some(&OsString::from("del_iso"))
            );
            assert_eq!(
                built.get(OsStr::new(expected_key)),
                Some(&OsString::from(expected_val)),
                "{provider:?} should receive {expected_key}"
            );
            for other_key in all_provider_keys {
                if other_key != expected_key {
                    assert!(
                        !built.contains_key(OsStr::new(other_key)),
                        "{provider:?} must not inherit {other_key}"
                    );
                }
            }
            for forbidden in [
                "DAEMON_BEARER_TOKEN",
                "AWS_SECRET_ACCESS_KEY",
                "FW_PARENT_PRIVATE",
            ] {
                assert!(
                    !built.contains_key(OsStr::new(forbidden)),
                    "{provider:?} must not inherit {forbidden}"
                );
            }
            // Relative PATH entries are stripped while absolute directories survive.
            let clean_path = built.get(OsStr::new("PATH")).expect("sanitized PATH");
            let entries: Vec<PathBuf> = std::env::split_paths(clean_path).collect();
            assert!(!entries.is_empty());
            assert!(
                entries.iter().all(|p| p.is_absolute()),
                "relative PATH entries leaked: {entries:?}"
            );
        }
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

    #[cfg(windows)]
    #[test]
    fn codex_npm_shim_runs_node_with_script_before_args() {
        let root = temp_root("codex-npm");
        let npm = root.join("npm");
        fs::create_dir(&npm).unwrap();
        fs::write(npm.join("node.exe"), b"MZ").unwrap();
        fs::write(npm.join("entry.js"), "").unwrap();
        fs::write(npm.join("codex.cmd"), r#""%_prog%" "%dp0%\entry.js" %*"#).unwrap();
        let (exe, script) = resolve_spawn_target("codex", None, Some(root.as_os_str())).unwrap();
        assert_eq!(exe, npm.join("node.exe").canonicalize().unwrap());
        let plan = helper_plan("echo", "x");
        let cmd = build_std_command(
            &exe,
            script.as_deref(),
            &plan,
            &BTreeMap::new(),
            PermissionMode::default(),
        );
        let mut args = cmd.get_args();
        assert_eq!(
            Path::new(args.next().unwrap()).canonicalize().unwrap(),
            npm.join("entry.js").canonicalize().unwrap()
        );
        assert!(args.eq(plan.args.iter().map(OsStr::new)));
    }

    #[cfg(windows)]
    #[test]
    fn codex_npm_shim_rejects_directory_escape() {
        let root = temp_root("codex-escape");
        let npm = root.join("npm");
        fs::create_dir(&npm).unwrap();
        fs::write(npm.join("node.exe"), b"MZ").unwrap();
        fs::write(root.join("outside.js"), "").unwrap();
        fs::write(
            npm.join("codex.cmd"),
            r#""%_prog%" "%dp0%\..\outside.js" %*"#,
        )
        .unwrap();
        assert!(resolve_spawn_target("codex", Some(npm.as_os_str()), None).is_err());
    }

    #[test]
    fn bare_program_resolution_requires_trusted_absolute_path_and_skips_batch_scripts() {
        let root = temp_root("fw-subproc-trusted-path");
        let bin_dir = root.join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let batch_dir = root.join("batch");
        fs::create_dir(&batch_dir).unwrap();

        // Put a forbidden batch wrapper in batch_dir and a real executable copy in bin_dir.
        fs::write(batch_dir.join("claude.cmd"), "@echo off\r\necho bad\r\n").unwrap();
        fs::write(batch_dir.join("claude.bat"), "@echo off\r\necho bad\r\n").unwrap();
        let native_name = if cfg!(windows) {
            "claude.exe"
        } else {
            "claude"
        };
        let native_target = bin_dir.join(native_name);
        fs::copy(helper_exe(), &native_target).unwrap();

        // Batch-only PATH fails closed; never resolves .cmd/.bat.
        let batch_only = std::env::join_paths([Path::new("."), batch_dir.as_path()]).unwrap();
        assert!(matches!(
            resolve_bare_program_in_path("claude", Some(&batch_only)),
            Err(RunnerError::ExecutionFailed(_))
        ));

        // Combined PATH skips relative '.' and batch_dir, resolving native executable canonically.
        let combined =
            std::env::join_paths([Path::new("."), batch_dir.as_path(), bin_dir.as_path()]).unwrap();
        let resolved = resolve_bare_program_in_path("claude", Some(&combined)).unwrap();
        assert!(resolved.is_absolute());
        assert_eq!(resolved, fs::canonicalize(&native_target).unwrap());

        // Missing PATH or missing executable fails closed instead of falling back to bare name.
        assert!(matches!(
            resolve_bare_program_in_path("claude", None),
            Err(RunnerError::ExecutionFailed(_))
        ));
        assert!(matches!(
            resolve_bare_program_in_path("nonexistent_fw_bin_xyz", Some(&combined)),
            Err(RunnerError::ExecutionFailed(_))
        ));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subprocess_runner_reserves_capacity_before_session_persistence() {
        let root = temp_root("fw-subproc-session-cap");
        let store = ThreadStore::open(&root).unwrap();
        let runner = Arc::new(SubprocessAgentRunner::with_config(
            SubprocessRunnerConfig::default()
                .with_timeout_ms(10_000)
                .allow_executable_path(helper_exe())
                .with_program_path("claude", helper_exe())
                .with_max_concurrent_runs(1),
        ));
        let svc = SessionService::new(store, runner.clone());
        let now = Utc::now();

        svc.create_thread(
            NewThread {
                id: Some("p-subproc-cap".into()),
                title: "Subproc Cap".into(),
                provider: "claude".into(),
                model: "claude-opus-4-6".into(),
                project_id: None,
            },
            now,
        )
        .unwrap();

        // Hold the sole slot with a live hung child.
        let blocker_sink = Arc::new(RecordingSink::new());
        runner
            .start(
                &sample_request("blocker-1", "hold"),
                &helper_plan("hang", "hold"),
                blocker_sink,
            )
            .unwrap();

        // Service-level delegate creation hits AtCapacity BEFORE creating a persisted delegate.
        let err = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-subproc-retry".into()),
                    parent_thread_id: "p-subproc-cap".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Retry after capacity clears".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            ServiceError::Runner(RunnerError::AtCapacity { limit: 1 })
        ));
        assert!(matches!(
            svc.get_delegate("del-subproc-retry"),
            Err(ServiceError::NotFound(_))
        ));
        assert!(svc.wakeup_events().is_empty());

        // Cancel blocker to free the slot, then verify a failed store lookup does not leak the slot
        // and the same delegate ID can now be accepted without a 409 conflict.
        assert_eq!(
            runner.cancel("blocker-1").unwrap(),
            CancelOutcome::Cancelled
        );
        let missing_parent = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-subproc-retry".into()),
                    parent_thread_id: "missing-parent".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Should release permit".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap_err();
        assert!(matches!(missing_parent, ServiceError::NotFound(_)));

        // Same-ID retry now passes capacity reservation and store persistence cleanly.
        let (started, _) = svc
            .create_delegate(
                StartDelegateRequest {
                    id: Some("del-subproc-retry".into()),
                    parent_thread_id: "p-subproc-cap".into(),
                    provider: "claude".into(),
                    model: "claude-opus-4-6".into(),
                    prompt: "Retry after capacity clears".into(),
                    worktree: None,
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(started.id, "del-subproc-retry");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn subprocess_runner_validates_permission_mode_before_spawn() {
        let runner = runner_for_helper(5_000);
        let sink = Arc::new(RecordingSink::new());

        let mut req = sample_request("run-perm-bad-val", "hi");
        req.permission_mode = PermissionMode::Supervised;
        let mut invalid_plan = helper_plan("echo_both", "hi");
        invalid_plan
            .env
            .insert("FW_PERMISSION_MODE".into(), "yolo".into());
        let err = runner.start(&req, &invalid_plan, sink.clone()).unwrap_err();
        assert!(matches!(err, RunnerError::InvalidInput(_)));

        let mut elevated_req = sample_request("run-perm-elevated", "hi");
        elevated_req.permission_mode = PermissionMode::ReadOnly;
        let mut elevated_plan = helper_plan("echo_both", "hi");
        elevated_plan
            .env
            .insert("FW_PERMISSION_MODE".into(), "full_access".into());
        let err = runner
            .start(&elevated_req, &elevated_plan, sink.clone())
            .unwrap_err();
        assert!(matches!(err, RunnerError::InvalidInput(_)));
        #[cfg(windows)]
        {
            elevated_plan.env.remove("FW_PERMISSION_MODE");
            elevated_plan
                .env
                .insert("FW_Permission_Mode".into(), "full_access".into());
            let err = runner
                .start(&elevated_req, &elevated_plan, sink.clone())
                .unwrap_err();
            assert!(
                matches!(err, RunnerError::InvalidInput(message) if message.contains("exceeds request permission_mode"))
            );
        }
        assert!(sink.events().is_empty());
    }

    #[test]
    fn claude_child_env_defaults_enable_tool_search_and_honors_override() {
        use fw_core::direct_cli_runner::CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT;

        let plan_env = BTreeMap::new();
        let claude_default = build_child_env(AgentProvider::Claude, &plan_env, |_| None);
        assert_eq!(
            claude_default.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
            Some(&OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
        );

        let claude_blank = build_child_env(AgentProvider::Claude, &plan_env, |k| {
            (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("  "))
        });
        assert_eq!(
            claude_blank.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
            Some(&OsString::from(CLAUDE_ENABLE_TOOL_SEARCH_DEFAULT))
        );

        let claude_parent_override = build_child_env(AgentProvider::Claude, &plan_env, |k| {
            (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
        });
        assert_eq!(
            claude_parent_override.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
            Some(&OsString::from("false"))
        );

        let mut plan_override_env = BTreeMap::new();
        plan_override_env.insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "auto:0".into());
        let claude_plan_override =
            build_child_env(AgentProvider::Claude, &plan_override_env, |k| {
                (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("false"))
            });
        assert_eq!(
            claude_plan_override.get(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
            Some(&OsString::from("auto:0"))
        );

        for provider in [
            AgentProvider::Codex,
            AgentProvider::Agy,
            AgentProvider::Bonsai,
            AgentProvider::Freehand,
        ] {
            let env = build_child_env(provider, &plan_env, |k| {
                (k == CLAUDE_ENABLE_TOOL_SEARCH_ENV).then(|| OsString::from("true"))
            });
            assert!(
                !env.contains_key(OsStr::new(CLAUDE_ENABLE_TOOL_SEARCH_ENV)),
                "{provider:?} must not receive ENABLE_TOOL_SEARCH"
            );
        }

        let cfg = SubprocessRunnerConfig::default().allow_executable_path(helper_exe());
        let mut claude_plan = helper_plan("echo", "hi");
        claude_plan.provider = AgentProvider::Claude;
        claude_plan
            .env
            .insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "false".into());
        assert!(validate_plan_for_spawn(&claude_plan, &cfg).is_ok());

        let mut codex_plan = helper_plan("echo", "hi");
        codex_plan.provider = AgentProvider::Codex;
        codex_plan
            .env
            .insert(CLAUDE_ENABLE_TOOL_SEARCH_ENV.to_owned(), "false".into());
        assert!(matches!(
            validate_plan_for_spawn(&codex_plan, &cfg),
            Err(RunnerError::InvalidInput(_))
        ));
    }

    #[test]
    fn claude_resume_effective_stdin_prompt_supplies_default_when_blank() {
        use fw_core::direct_cli_runner::DEFAULT_CLAUDE_RESUME_PROMPT;

        let mut resume_none = helper_plan("echo", "hi");
        resume_none.provider = AgentProvider::Claude;
        resume_none.args = vec!["--print".into(), "--resume".into(), "sess-1".into()];
        resume_none.stdin_prompt = None;
        assert_eq!(
            effective_stdin_prompt(&resume_none).as_deref(),
            Some(DEFAULT_CLAUDE_RESUME_PROMPT)
        );

        let mut continue_blank = helper_plan("echo", "hi");
        continue_blank.provider = AgentProvider::Claude;
        continue_blank.args = vec!["--print".into(), "--continue".into()];
        continue_blank.stdin_prompt = Some("   \n\t ".into());
        assert_eq!(
            effective_stdin_prompt(&continue_blank).as_deref(),
            Some(DEFAULT_CLAUDE_RESUME_PROMPT)
        );

        let mut resume_explicit = helper_plan("echo", "hi");
        resume_explicit.provider = AgentProvider::Claude;
        resume_explicit.args = vec!["--print".into(), "--resume=sess-1".into()];
        resume_explicit.stdin_prompt = Some("Finish step 2".into());
        assert_eq!(
            effective_stdin_prompt(&resume_explicit).as_deref(),
            Some("Finish step 2")
        );

        let mut non_resume_claude = helper_plan("echo", "hi");
        non_resume_claude.provider = AgentProvider::Claude;
        non_resume_claude.args = vec!["--print".into()];
        non_resume_claude.stdin_prompt = None;
        assert_eq!(effective_stdin_prompt(&non_resume_claude), None);

        let mut codex_with_c = helper_plan("echo", "hi");
        codex_with_c.provider = AgentProvider::Codex;
        codex_with_c.args = vec![
            "exec".into(),
            "-c".into(),
            "model_reasoning_effort=\"high\"".into(),
        ];
        codex_with_c.stdin_prompt = None;
        assert_eq!(effective_stdin_prompt(&codex_with_c), None);
    }

    #[test]
    fn idle_reap_policy_distinguishes_resumable_and_non_resumable_providers() {
        assert_eq!(RESUMABLE_IDLE_REAP_SECS, 120);
        assert_eq!(NON_RESUMABLE_IDLE_REAP_SECS, 1800);

        for resumable in ["claude", "CLAUDE", " codex ", "antigravity", "Antigravity", "agy"] {
            assert!(
                can_resume_after_restart(resumable),
                "expected resumable: {resumable:?}"
            );
            assert_eq!(
                idle_reap_timeout_secs(resumable, true),
                RESUMABLE_IDLE_REAP_SECS,
                "provider={resumable:?} with session_id"
            );
            assert_eq!(
                idle_reap_timeout_secs(resumable, false),
                NON_RESUMABLE_IDLE_REAP_SECS,
                "provider={resumable:?} without session_id"
            );
        }

        for non_resumable in ["bonsai", "freehand", "qwen4", "", "   ", "unknown"] {
            assert!(
                !can_resume_after_restart(non_resumable),
                "expected non-resumable: {non_resumable:?}"
            );
            assert_eq!(
                idle_reap_timeout_secs(non_resumable, true),
                NON_RESUMABLE_IDLE_REAP_SECS,
                "provider={non_resumable:?} with session_id"
            );
            assert_eq!(
                idle_reap_timeout_secs(non_resumable, false),
                NON_RESUMABLE_IDLE_REAP_SECS,
                "provider={non_resumable:?} without session_id"
            );
        }

        // Exact boundary checks for is_idle_reap_due.
        assert!(!is_idle_reap_due(
            "claude",
            true,
            Duration::from_secs(RESUMABLE_IDLE_REAP_SECS - 1)
        ));
        assert!(is_idle_reap_due(
            "claude",
            true,
            Duration::from_secs(RESUMABLE_IDLE_REAP_SECS)
        ));
        assert!(!is_idle_reap_due(
            "claude",
            false,
            Duration::from_secs(NON_RESUMABLE_IDLE_REAP_SECS - 1)
        ));
        assert!(is_idle_reap_due(
            "claude",
            false,
            Duration::from_secs(NON_RESUMABLE_IDLE_REAP_SECS)
        ));
    }

    #[test]
    fn reap_idle_runs_at_reaps_resumable_session_at_two_minutes_and_keeps_non_resumable() {
        let runner = runner_for_helper(30_000);
        let (tx, rx) = mpsc::channel();
        let sink = Arc::new(ChannelSink::new(tx));

        let mut resumable_req = sample_request("run-idle-resumable", "hang");
        resumable_req.provider = AgentProvider::Claude;
        let mut resumable_plan = helper_plan("hang", "hang");
        resumable_plan.provider = AgentProvider::Claude;
        resumable_plan
            .env
            .insert(SESSION_ID_ENV_KEY.to_owned(), "sess-persisted-1".to_owned());

        let mut no_session_req = sample_request("run-idle-no-session", "hang");
        no_session_req.provider = AgentProvider::Claude;
        let mut no_session_plan = helper_plan("hang", "hang");
        no_session_plan.provider = AgentProvider::Claude;

        runner
            .start(&resumable_req, &resumable_plan, sink.clone())
            .unwrap();
        runner
            .start(&no_session_req, &no_session_plan, sink.clone())
            .unwrap();

        // Wait for both hung helpers to emit READY so initial stdout updates last_activity.
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < ready_deadline {
            let r1 = runner
                .log_tail("run-idle-resumable", 64)
                .is_some_and(|(s, _)| s.contains("READY"));
            let r2 = runner
                .log_tail("run-idle-no-session", 64)
                .is_some_and(|(s, _)| s.contains("READY"));
            if r1 && r2 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let settled_at = Instant::now();

        // Just before 120s: neither run is reaped.
        let before_two_min = settled_at + Duration::from_secs(RESUMABLE_IDLE_REAP_SECS - 1);
        assert!(runner.reap_idle_runs_at(before_two_min).is_empty());
        assert_eq!(runner.active_count(), 2);

        // At 120s: only the resumable run with a persisted session ID is reaped.
        let at_two_min = settled_at + Duration::from_secs(RESUMABLE_IDLE_REAP_SECS);
        let reaped = runner.reap_idle_runs_at(at_two_min);
        assert_eq!(reaped, vec!["run-idle-resumable".to_owned()]);
        let ev1 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ev1.run_id, "run-idle-resumable");
        assert_eq!(ev1.state, DelegateState::Cancelled);
        assert_eq!(runner.active_count(), 1);

        // At 1800s: the run without a persisted session ID is reaped.
        let at_thirty_min = settled_at + Duration::from_secs(NON_RESUMABLE_IDLE_REAP_SECS);
        let reaped_late = runner.reap_idle_runs_at(at_thirty_min);
        assert_eq!(reaped_late, vec!["run-idle-no-session".to_owned()]);
        let ev2 = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(ev2.run_id, "run-idle-no-session");
        assert_eq!(ev2.state, DelegateState::Cancelled);
        assert_eq!(runner.active_count(), 0);
    }
}
