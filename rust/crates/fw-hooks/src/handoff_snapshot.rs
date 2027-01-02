//! Opt-in zero-LLM `handoff_snapshot` hook module for `fw-hook-shim`.
//!
//! Ports `hooks-pack/handlers/handoff_snapshot.py` into native Rust:
//! - No model call, no subprocess launch, no network I/O.
//! - Builds a deterministic, bounded, secret-redacted Markdown handoff snapshot
//!   at an idle `Stop` event from:
//!   - Event metadata (`provider`, `session_id`, `thread`, `cwd`)
//!   - Optional `.git` workspace state (`branch` + short `HEAD` SHA, no `git` CLI)
//!   - Optional read-only verification receipt scan (`verify.py` / `gate_queue`)
//!   - Optional read-only `dispatch-ledger.json` active-row summary
//!   - Optional bounded last assistant message excerpt (event field or transcript tail)
//! - Manual-handoff protection (`preserve` vs `replace_stale` with `UserPromptSubmit`
//!   turn-start timestamp tracking under `state_root`).
//! - Fail-closed symlink/reparse and reference-root containment checks on every file read/write.
#![forbid(unsafe_code)]

use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{
    abspath, atomic_write_bytes, read_bytes_bounded, ReadState,
};
use serde_json::{Map, Value};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

mod compact;
mod delta;
mod lifecycle;
mod nudge;
mod parse;
mod paths;
mod render;
mod state;
#[cfg(test)]
mod tests;
mod write;

pub use parse::{is_idle_stop, parse_config};
pub use render::build_snapshot;
pub use state::session_key;
pub(crate) use paths::git_branch;
pub(crate) use state::sha256_hex;

use parse::usize_in_range;
use paths::{
    is_reparse_or_symlink, most_specific_root, read_under_roots, verify_relative_chain_no_reparse,
};
use state::{
    auto_clear_source_allowed_with_env, ensure_state_root_safe, manual_kept,
    resolve_auto_thread_with_env, resolve_handoff_path, session_state_path, validate_state_root,
};
use write::{resolve_target, write_snapshot, WrittenSnapshot};

/// Hook module name accepted by `fw-hook-shim --module handoff_snapshot`.
pub const MODULE_NAME: &str = "handoff_snapshot";
/// First line marker distinguishing automatic snapshots from manual handoffs.
pub const MARKER: &str = "<!-- fleet-watch:handoff-snapshot v1 -->";
/// Suffix appended when a snapshot exceeds `max_bytes`.
pub const TRUNCATED_SUFFIX: &str = "\n\n[snapshot truncated]\n";
/// Maximum characters kept in single-line metadata fields (`session`, `thread`, `cwd`, `git`).
pub const FIELD_CHARS: usize = 300;
/// Maximum parent directories walked when locating `.git`.
pub const GIT_SEARCH_DEPTH: usize = 32;
/// Maximum bytes read from `.git`, `HEAD`, `commondir`, and loose ref files.
pub const GIT_FILE_BYTES: usize = 4_096;
/// Prefix used for per-session state files in `state_root`.
pub const STATE_PREFIX: &str = "snapshot";
/// Hex characters of commit SHA shown in git and verification lines.
pub const SHORT_SHA_CHARS: usize = 12;
/// Receipt file extension.
pub const RECEIPT_SUFFIX: &str = ".json";
/// Gate binding sidecar suffix.
pub const GATE_SIDECAR_SUFFIX: &str = ".gate.json";
/// Expected `schema_version` in a `<receipt>.gate.json` sidecar.
pub const GATE_SIDECAR_VERSION: u64 = 1;
/// Verification section heading.
pub const VERIFICATION_HEADING: &str = "## Last verification";
/// Verification fallback line on error or unreadable/redirected folder.
pub const VERIFICATION_UNAVAILABLE: &str = "- Last verification: unavailable";
/// Dispatch section heading.
pub const DISPATCH_HEADING: &str = "## In-flight dispatches";
/// Assistant excerpt section heading; everything before it is comparable metadata.
const EXCERPT_HEADING: &str = "## Last assistant message (excerpt)";
/// Dispatch fallback line on error or unreadable/redirected ledger.
pub const DISPATCH_UNAVAILABLE: &str = "- In-flight dispatches: unavailable";
/// Active dispatch states in render order (matches `dispatch_ledger.py` `ACTIVE_STATES`).
pub const DISPATCH_ACTIVE_STATES: [&str; 4] = [
    "in_flight",
    "awaiting_review",
    "awaiting_core",
    "blocked",
];
/// Maximum characters for a single rendered dispatch line.
pub const DISPATCH_LINE_CHARS: usize = 240;
/// Maximum characters for a dispatch ID (`[A-Za-z0-9][A-Za-z0-9._:-]{0,63}`).
pub const MAX_DISPATCH_ID_CHARS: usize = 64;
/// Expected dispatch ledger JSON schema version.
pub const DISPATCH_LEDGER_SCHEMA: u64 = 1;
/// Default hooks config filename inside `<skill_dir>`.
pub const HOOKS_CONFIG_FILE: &str = "hooks-config.json";
/// Maximum stdin payload bytes accepted from the host harness (1 MiB).
pub const MAX_STDIN_BYTES: usize = 1 << 20;
/// Maximum hooks-config JSON size accepted (1 MiB).
pub const MAX_CONFIG_BYTES: usize = 1 << 20;
/// Maximum JSON nesting depth accepted for config, events, receipts, and ledgers.
pub const MAX_JSON_DEPTH: usize = 64;
/// Default maximum snapshot bytes (`hooks-pack/schema.json`).
pub const DEFAULT_MAX_BYTES: usize = 4_096;
/// Minimum configurable snapshot bytes.
pub const MIN_MAX_BYTES: usize = 1_024;
/// Maximum configurable snapshot bytes.
pub const MAX_CONFIG_BYTES_LIMIT: usize = 65_536;
/// Default assistant excerpt character limit.
pub const DEFAULT_EXCERPT_CHARS: usize = 1_500;
/// Maximum configurable assistant excerpt character limit.
pub const MAX_EXCERPT_CHARS: usize = 8_000;
/// Default maximum active dispatch rows shown.
pub const DEFAULT_DISPATCH_MAX_ITEMS: usize = 8;
/// Minimum configurable active dispatch rows shown.
pub const MIN_DISPATCH_MAX_ITEMS: usize = 1;
/// Maximum configurable active dispatch rows shown.
pub const MAX_DISPATCH_MAX_ITEMS: usize = 20;
/// Default transcript / reference read budget (256 KiB).
pub const DEFAULT_REFERENCE_BYTES: usize = 262_144;
/// Default max directory entries scanned in `verification_receipts_dir`.
pub const DEFAULT_VERIFICATION_SCAN_FILES: usize = 4_096;
/// Default max newest receipt files read before reporting unavailable.
pub const DEFAULT_VERIFICATION_RECEIPT_READS: usize = 8;
/// Default max bytes per receipt or gate sidecar file.
pub const DEFAULT_VERIFICATION_RECEIPT_BYTES: usize = 262_144;
/// Default max bytes read for `dispatch_ledger_path` (1 MiB).
pub const DEFAULT_DISPATCH_LEDGER_BYTES: usize = 1_048_576;
/// Hard ceiling for `dispatch_ledger_bytes` (4 MiB).
pub const MAX_DISPATCH_LEDGER_BYTES: usize = 4_194_304;
/// Default max state file bytes under `state_root`.
pub const DEFAULT_STATE_BYTES: usize = 16_384;
/// Number of retries for atomic file replacement on Windows sharing conflicts.
const ATOMIC_WRITE_RETRIES: usize = 5;
/// Base retry backoff in milliseconds for atomic file replacement.
const ATOMIC_WRITE_RETRY_BASE_MS: u64 = 25;
/// Sentinel value for automatic T3 thread binding (`hooks-pack/runtime.py` `T3_AUTO_THREAD`).
const T3_AUTO_THREAD: &str = "auto";
/// Subagent thread ID prefix excluded from root thread binding (`hooks-pack/runtime.py`).
pub(crate) const T3_SUBAGENT_PREFIX: &str = "thread:subagent:";
/// Optional environment hint verified against resolved T3 thread (`hooks-pack/runtime.py`).
pub(crate) const T3_THREAD_ENV: &str = "T3CODE_THREAD_ID";

/// Manual handoff overwrite policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualHandoffPolicy {
    Preserve,
    ReplaceStale,
}

/// Resolved options for the `handoff_snapshot` module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffSnapshotOptions {
    pub enabled: bool,
    pub handoff_path: String,
    pub state_root: String,
    pub max_bytes: usize,
    pub excerpt_chars: usize,
    pub manual_handoff: ManualHandoffPolicy,
    pub workspace_state: bool,
    pub verification_receipts_dir: String,
    pub dispatch_ledger_path: String,
    pub dispatch_ledger_max_items: usize,
}

impl Default for HandoffSnapshotOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            handoff_path: String::new(),
            state_root: String::new(),
            max_bytes: DEFAULT_MAX_BYTES,
            excerpt_chars: DEFAULT_EXCERPT_CHARS,
            manual_handoff: ManualHandoffPolicy::Preserve,
            workspace_state: true,
            verification_receipts_dir: String::new(),
            dispatch_ledger_path: String::new(),
            dispatch_ledger_max_items: DEFAULT_DISPATCH_MAX_ITEMS,
        }
    }
}

/// Bounded I/O limits resolved from `hooks-config.json` `limits`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotLimits {
    pub reference_bytes: usize,
    pub state_bytes: usize,
    pub verification_scan_files: usize,
    pub verification_receipt_reads: usize,
    pub verification_receipt_bytes: usize,
    pub dispatch_ledger_bytes: usize,
}

impl Default for SnapshotLimits {
    fn default() -> Self {
        Self {
            reference_bytes: DEFAULT_REFERENCE_BYTES,
            state_bytes: DEFAULT_STATE_BYTES,
            verification_scan_files: DEFAULT_VERIFICATION_SCAN_FILES,
            verification_receipt_reads: DEFAULT_VERIFICATION_RECEIPT_READS,
            verification_receipt_bytes: DEFAULT_VERIFICATION_RECEIPT_BYTES,
            dispatch_ledger_bytes: DEFAULT_DISPATCH_LEDGER_BYTES,
        }
    }
}

/// Source and thread binding settings read from `modules.auto_clear`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AutoClearBinding {
    pub compact_mode: String,
    pub reset_mode: String,
    pub t3_thread_id: String,
    pub t3_source_conversation_id: String,
}

/// Parsed runtime configuration for `handoff_snapshot`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HandoffSnapshotConfig {
    pub global_enabled: bool,
    pub options: HandoffSnapshotOptions,
    pub limits: SnapshotLimits,
    pub reference_roots: Vec<PathBuf>,
    pub thread_id: Option<String>,
    pub auto_clear: Option<AutoClearBinding>,
}

fn current_epoch_secs() -> f64 {
    if let Some(now) = crate::contract_now() {
        return now;
    }
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Evaluate one hook event against a parsed [`HandoffSnapshotConfig`].
///
/// Returns `Ok(true)` when a snapshot file was written, `Ok(false)` when skipped/no-op.
pub fn evaluate_event(
    event: &Map<String, Value>,
    config: &HandoffSnapshotConfig,
) -> io::Result<bool> {
    let env_hint = std::env::var(T3_THREAD_ENV).ok();
    evaluate_event_with_env_hint(event, config, env_hint.as_deref())
}

fn evaluate_event_with_env_hint(
    event: &Map<String, Value>,
    config: &HandoffSnapshotConfig,
    env_hint: Option<&str>,
) -> io::Result<bool> {
    if !config.global_enabled || !config.options.enabled {
        return Ok(false);
    }
    if lifecycle::is_subagent(event) {
        return Ok(false);
    }
    let now_f64 = current_epoch_secs();
    let event_name = event.get("hook_event_name").and_then(Value::as_str);

    if event_name == Some("UserPromptSubmit") {
        if config.options.manual_handoff == ManualHandoffPolicy::ReplaceStale {
            let _ = lifecycle::record_turn_start(event, config, now_f64);
        }
        return Ok(false);
    }

    if !is_idle_stop(event) {
        return Ok(false);
    }

    Ok(write_snapshot(event, config, env_hint, now_f64)?.is_some())
}

/// CLI entry point for `fw-hook-shim --module handoff_snapshot [--config PATH] [--skill-dir DIR]`.
///
/// Fails open with the event's no-op reply. Only an opted-in, proactive Claude Code
/// `PreCompact` can exit 2, at most once per session.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    let mut stdin_buf = Vec::new();
    let _ = io::stdin()
        .take(MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut stdin_buf);
    let parse = |bytes: &[u8], max| parse_strict(bytes, JsonLimits::strict(max, MAX_JSON_DEPTH)).ok();
    let (wire, event) = match parse(&stdin_buf, MAX_STDIN_BYTES).and_then(crate::event::decode) {
        Some((wire, Value::Object(event))) => (wire, event),
        _ => Default::default(),
    };
    let mut reply = lifecycle::Reply::idle(lifecycle::event_name(&event));
    let cfg_file = config_path
        .map(PathBuf::from)
        .or_else(|| skill_dir.map(|d| d.join(HOOKS_CONFIG_FILE)));
    if let Some(path) = cfg_file {
        let (raw_cfg, _) = read_bytes_bounded(&path, None, MAX_CONFIG_BYTES);
        let value = raw_cfg.and_then(|bytes| parse(&bytes, MAX_CONFIG_BYTES));
        if let Some((value, config)) = value.and_then(|v| parse_config(&v).map(|c| (v, c))) {
            reply = lifecycle::dispatch(&lifecycle::Context {
                event: &event,
                config: &config,
                options: &lifecycle::LifecycleOptions::from_config(&value),
                env_hint: std::env::var(T3_THREAD_ENV).ok().as_deref(),
                now: current_epoch_secs(),
            });
        }
    }
    let _ = io::stderr().write_all(reply.stderr.as_bytes());
    let code = reply.code;
    reply.send(
        wire,
        &event,
        skill_dir.or_else(|| config_path.and_then(Path::parent)),
        io::stdout().lock(),
    );
    if code != 0 {
        std::process::exit(code);
    }
}
