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
    abspath, atomic_write_bytes, check_leaf_regular, is_windows_device_path, read_bytes_bounded,
    ReadState,
};
use chrono::{DateTime, Utc};
use fw_core::redact::scrub_for_export;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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
/// Generic sidecar suffixes excluded from receipt scanning.
const SIDECAR_SUFFIXES: [&str; 2] = [".sidecar.json", ".meta.json"];
/// Verification section heading.
pub const VERIFICATION_HEADING: &str = "## Last verification";
/// Verification fallback line on error or unreadable/redirected folder.
pub const VERIFICATION_UNAVAILABLE: &str = "- Last verification: unavailable";
/// Dispatch section heading.
pub const DISPATCH_HEADING: &str = "## In-flight dispatches";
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
/// SHA-1 hex length for git commit SHAs.
const GIT_SHA1_HEX_LEN: usize = 40;
/// SHA-256 hex length for git commit SHAs and receipt digests.
const SHA256_HEX_LEN: usize = 64;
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
/// Minimum accepted positive value for numeric limit overrides in `hooks-config.json`.
const MIN_LIMIT_VALUE: usize = 1;
/// Hard ceiling for `limits.reference_bytes` (16 MiB).
const MAX_REFERENCE_BYTES_LIMIT: usize = 16 << 20;
/// Hard ceiling for `limits.state_bytes` (1 MiB).
const MAX_STATE_BYTES_LIMIT: usize = 1 << 20;
/// Hard ceiling for `limits.verification_scan_files`.
const MAX_VERIFICATION_SCAN_FILES: usize = 65_536;
/// Hard ceiling for `limits.verification_receipt_reads`.
const MAX_VERIFICATION_RECEIPT_READS: usize = 64;
/// Hard ceiling for `limits.verification_receipt_bytes` (1 MiB).
const MAX_VERIFICATION_RECEIPT_BYTES: usize = 1 << 20;
/// Number of retries for atomic file replacement on Windows sharing conflicts.
const ATOMIC_WRITE_RETRIES: usize = 5;
/// Base retry backoff in milliseconds for atomic file replacement.
const ATOMIC_WRITE_RETRY_BASE_MS: u64 = 25;
/// Length of session hash suffix in state and checkpoint filenames (`snapshot-<32hex>.json`, matching `hooks-pack/runtime.py`).
const SESSION_HASH_HEX_LEN: usize = 32;
/// Prefix used for `{session_key}` checkpoint path placeholders (`hooks-pack/runtime.py` `SESSION_FILE_SCOPE`).
const SESSION_FILE_SCOPE: &str = "checkpoint";
/// Maximum session_id length accepted for `session_key` (`hooks-pack/runtime.py`).
const MAX_SESSION_ID_CHARS: usize = 4_096;
/// Maximum provider length accepted for `session_key` (`hooks-pack/runtime.py`).
const MAX_PROVIDER_CHARS: usize = 40;
/// Maximum T3 thread ID length accepted (`hooks-pack/runtime.py` `THREAD_ID_PATTERN`).
const MAX_THREAD_ID_CHARS: usize = 200;
/// Readable prefix length for `{thread_key}` (`hooks-pack/runtime.py` `THREAD_KEY_READABLE_CHARS`).
const THREAD_KEY_READABLE_CHARS: usize = 48;
/// Digest suffix length for `{thread_key}` (`hooks-pack/runtime.py` `THREAD_KEY_DIGEST_CHARS`).
const THREAD_KEY_DIGEST_CHARS: usize = 12;
/// Sentinel value for automatic T3 thread binding (`hooks-pack/runtime.py` `T3_AUTO_THREAD`).
const T3_AUTO_THREAD: &str = "auto";
/// Sentinel value for automatic T3 source binding (`hooks-pack/runtime.py` `T3_AUTO_SOURCE`).
const T3_AUTO_SOURCE: &str = "auto";
/// Subagent thread ID prefix excluded from root thread binding (`hooks-pack/runtime.py`).
const T3_SUBAGENT_PREFIX: &str = "thread:subagent:";
/// Optional environment hint verified against resolved T3 thread (`hooks-pack/runtime.py`).
const T3_THREAD_ENV: &str = "T3CODE_THREAD_ID";
/// FAT filesystem mtime granularity tolerance (seconds) in `manual_kept` (`handoff_snapshot.py`).
const MANUAL_HANDOFF_FAT_TOLERANCE_SECS: f64 = 2.0;
/// Ellipsis suffix for truncated fields and lines.
const ELLIPSIS: &str = "...";
/// Excerpt truncation marker matching `handoff_snapshot.py`.
const EXCERPT_TRUNCATED: &str = " [...]";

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

// ---- Validation & Path Containment ----------------------------------------------------------

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn is_control_char(ch: char) -> bool {
    let code = ch as u32;
    code < 0x20 || (0x7F..=0x9F).contains(&code)
}

fn clean_inline(raw: &str) -> String {
    let stripped: String = raw
        .chars()
        .map(|c| if is_control_char(c) { ' ' } else { c })
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_field(value: Option<&str>) -> String {
    let Some(raw) = value.filter(|s| !s.is_empty()) else {
        return "unknown".to_owned();
    };
    let redacted = scrub_for_export(raw, None);
    let collapsed = clean_inline(&redacted);
    if collapsed.is_empty() {
        return "unknown".to_owned();
    }
    if collapsed.chars().count() <= FIELD_CHARS {
        collapsed
    } else {
        let prefix: String = collapsed.chars().take(FIELD_CHARS).collect();
        format!("{prefix}{ELLIPSIS}")
    }
}

fn validate_dispatch_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (1..=MAX_DISPATCH_ID_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

fn is_full_hex_sha(value: &str) -> bool {
    let len = value.len();
    (len == GIT_SHA1_HEX_LEN || len == SHA256_HEX_LEN)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_sha256_hex_lower(value: &str) -> bool {
    value.len() == SHA256_HEX_LEN
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn normalize_path_key(path: &Path) -> String {
    let abs = abspath(path);
    let s = abs.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if cfg!(windows) {
        trimmed.to_ascii_lowercase()
    } else {
        trimmed.to_owned()
    }
}

fn is_under_root(path: &Path, root: &Path) -> bool {
    let p = normalize_path_key(path);
    let r = normalize_path_key(root);
    if r.is_empty() {
        return false;
    }
    p == r || (p.len() > r.len() && p.starts_with(&r) && p.as_bytes()[r.len()] == b'/')
}

fn most_specific_root<'a>(path: &Path, roots: &'a [PathBuf]) -> Option<&'a PathBuf> {
    roots
        .iter()
        .filter(|root| is_under_root(path, root))
        .max_by_key(|root| normalize_path_key(root).len())
}

fn verify_relative_chain_no_reparse(path: &Path, root: &Path) -> io::Result<()> {
    let abs_path = abspath(path);
    let abs_root = abspath(root);
    let Ok(rel) = abs_path.strip_prefix(&abs_root) else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "path outside reference root",
        ));
    };
    let mut cur = abs_root;
    let components: Vec<Component<'_>> = rel.components().collect();
    if components.is_empty() {
        return Ok(());
    }
    for comp in &components[..components.len().saturating_sub(1)] {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                let meta = fs::symlink_metadata(&cur)?;
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "redirected or non-directory parent",
                    ));
                }
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid path component",
                ));
            }
        }
    }
    Ok(())
}

fn read_under_roots(path: &Path, roots: &[PathBuf], limit: usize) -> Option<Vec<u8>> {
    let root = most_specific_root(path, roots)?;
    verify_relative_chain_no_reparse(path, root).ok()?;
    let (bytes, state) = read_bytes_bounded(path, Some(root), limit);
    if state == ReadState::Ok {
        bytes
    } else {
        None
    }
}

fn read_small_text(path: &Path, roots: &[PathBuf]) -> Option<String> {
    let bytes = read_under_roots(path, roots, GIT_FILE_BYTES)?;
    String::from_utf8(bytes).ok().map(|s| s.trim().to_owned())
}

// ---- Event & Config Parsing -----------------------------------------------------------------

/// Returns `true` only for a top-level idle `Stop` event.
#[must_use]
pub fn is_idle_stop(event: &Map<String, Value>) -> bool {
    event.get("hook_event_name").and_then(Value::as_str) == Some("Stop")
        && event.get("stop_hook_active").and_then(Value::as_bool) != Some(true)
        && event.get("continuation_active").and_then(Value::as_bool) != Some(true)
        && event.get("busy").and_then(Value::as_bool) != Some(true)
        && event.get("fully_idle").and_then(Value::as_bool) != Some(false)
}

fn usize_in_range(
    obj: &Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> usize {
    obj.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .filter(|&n| (min..=max).contains(&n))
        .unwrap_or(default)
}

/// Parse `hooks-config.json` into a [`HandoffSnapshotConfig`].
pub fn parse_config(value: &Value) -> Option<HandoffSnapshotConfig> {
    let root = value.as_object()?;
    let global_enabled = root
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let modules = root.get("modules").and_then(Value::as_object)?;
    let hs = modules
        .get(MODULE_NAME)
        .and_then(Value::as_object)?;

    let mut options = HandoffSnapshotOptions {
        enabled: hs.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        handoff_path: hs
            .get("handoff_path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        state_root: hs
            .get("state_root")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        max_bytes: usize_in_range(
            hs,
            "max_bytes",
            DEFAULT_MAX_BYTES,
            MIN_MAX_BYTES,
            MAX_CONFIG_BYTES_LIMIT,
        ),
        excerpt_chars: usize_in_range(hs, "excerpt_chars", DEFAULT_EXCERPT_CHARS, 0, MAX_EXCERPT_CHARS),
        manual_handoff: match hs.get("manual_handoff").and_then(Value::as_str) {
            Some("replace_stale") => ManualHandoffPolicy::ReplaceStale,
            _ => ManualHandoffPolicy::Preserve,
        },
        workspace_state: hs
            .get("workspace_state")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        verification_receipts_dir: hs
            .get("verification_receipts_dir")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        dispatch_ledger_path: hs
            .get("dispatch_ledger_path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        dispatch_ledger_max_items: usize_in_range(
            hs,
            "dispatch_ledger_max_items",
            DEFAULT_DISPATCH_MAX_ITEMS,
            MIN_DISPATCH_MAX_ITEMS,
            MAX_DISPATCH_MAX_ITEMS,
        ),
    };
    options.handoff_path = options.handoff_path.trim().to_owned();
    options.state_root = options.state_root.trim().to_owned();
    options.verification_receipts_dir = options.verification_receipts_dir.trim().to_owned();
    options.dispatch_ledger_path = options.dispatch_ledger_path.trim().to_owned();

    let limits_obj = root.get("limits").and_then(Value::as_object);
    let limits = if let Some(lim) = limits_obj {
        SnapshotLimits {
            reference_bytes: usize_in_range(
                lim,
                "reference_bytes",
                DEFAULT_REFERENCE_BYTES,
                MIN_LIMIT_VALUE,
                MAX_REFERENCE_BYTES_LIMIT,
            ),
            state_bytes: usize_in_range(
                lim,
                "state_bytes",
                DEFAULT_STATE_BYTES,
                MIN_LIMIT_VALUE,
                MAX_STATE_BYTES_LIMIT,
            ),
            verification_scan_files: usize_in_range(
                lim,
                "verification_scan_files",
                DEFAULT_VERIFICATION_SCAN_FILES,
                MIN_LIMIT_VALUE,
                MAX_VERIFICATION_SCAN_FILES,
            ),
            verification_receipt_reads: usize_in_range(
                lim,
                "verification_receipt_reads",
                DEFAULT_VERIFICATION_RECEIPT_READS,
                MIN_LIMIT_VALUE,
                MAX_VERIFICATION_RECEIPT_READS,
            ),
            verification_receipt_bytes: usize_in_range(
                lim,
                "verification_receipt_bytes",
                DEFAULT_VERIFICATION_RECEIPT_BYTES,
                MIN_LIMIT_VALUE,
                MAX_VERIFICATION_RECEIPT_BYTES,
            ),
            dispatch_ledger_bytes: usize_in_range(
                lim,
                "dispatch_ledger_bytes",
                DEFAULT_DISPATCH_LEDGER_BYTES,
                MIN_LIMIT_VALUE,
                MAX_DISPATCH_LEDGER_BYTES,
            ),
        }
    } else {
        SnapshotLimits::default()
    };

    let reference_roots = root
        .get("roots")
        .and_then(Value::as_object)
        .and_then(|r| r.get("references"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(|s| abspath(Path::new(s.trim())))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let auto_clear = modules
        .get("auto_clear")
        .and_then(Value::as_object)
        .map(|ac| AutoClearBinding {
            compact_mode: ac
                .get("compact_mode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            reset_mode: ac
                .get("reset_mode")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            t3_thread_id: ac
                .get("t3_thread_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
            t3_source_conversation_id: ac
                .get("t3_source_conversation_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned(),
        });

    let thread_id = auto_clear
        .as_ref()
        .map(|ac| ac.t3_thread_id.as_str())
        .filter(|s| !s.is_empty() && *s != T3_AUTO_THREAD)
        .map(ToOwned::to_owned);

    Some(HandoffSnapshotConfig {
        global_enabled,
        options,
        limits,
        reference_roots,
        thread_id,
        auto_clear,
    })
}

// ---- Section Builders -----------------------------------------------------------------------

fn read_git_state(cwd: &str, roots: &[PathBuf], ref_limit: usize) -> Option<(String, String)> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return None;
    }
    let start = abspath(Path::new(cwd));
    let _ = most_specific_root(&start, roots)?;
    let mut folder = start.clone();
    let mut dot_git: Option<PathBuf> = None;
    for _ in 0..GIT_SEARCH_DEPTH {
        let candidate = folder.join(".git");
        if most_specific_root(&candidate, roots).is_some() && candidate.exists() {
            dot_git = Some(candidate);
            break;
        }
        let parent = folder.parent()?;
        if parent == folder {
            return None;
        }
        folder = parent.to_path_buf();
    }
    let dot = dot_git?;
    let gitdir = if dot.is_file() {
        let pointer = read_small_text(&dot, roots)?;
        let raw_dir = pointer.strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(raw_dir);
        if p.is_absolute() {
            p
        } else {
            folder.join(p)
        }
    } else {
        dot
    };
    let head = read_small_text(&gitdir.join("HEAD"), roots)?;
    let Some(raw_ref) = head.strip_prefix("ref:") else {
        let short: String = head.chars().take(SHORT_SHA_CHARS).collect();
        return Some(("detached".to_owned(), short));
    };
    let ref_name = raw_ref.trim();
    let branch = ref_name
        .strip_prefix("refs/heads/")
        .unwrap_or(ref_name)
        .to_owned();
    let common = {
        let commondir_file = gitdir.join("commondir");
        if commondir_file.is_file() {
            if let Some(rel) = read_small_text(&commondir_file, roots) {
                let p = PathBuf::from(rel);
                if p.is_absolute() { p } else { gitdir.join(p) }
            } else {
                gitdir.clone()
            }
        } else {
            gitdir.clone()
        }
    };
    for base in [&gitdir, &common] {
        if let Some(sha) = read_small_text(&base.join(ref_name), roots) {
            let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
            return Some((branch, short));
        }
    }
    if let Some(packed_bytes) = read_under_roots(&common.join("packed-refs"), roots, ref_limit) {
        if let Ok(packed) = String::from_utf8(packed_bytes) {
            for line in packed.lines() {
                if let Some((sha, name)) = line.split_once(' ') {
                    if name.trim() == ref_name {
                        let short: String = sha.chars().take(SHORT_SHA_CHARS).collect();
                        return Some((branch, short));
                    }
                }
            }
        }
    }
    Some((branch, "unknown".to_owned()))
}

fn is_receipt_filename(name: &str) -> bool {
    if name.starts_with('.')
        || !name.ends_with(RECEIPT_SUFFIX)
        || SIDECAR_SUFFIXES.iter().any(|s| name.ends_with(s))
    {
        return false;
    }
    let stem = &name[..name.len() - RECEIPT_SUFFIX.len()];
    !stem.contains(RECEIPT_SUFFIX)
}

struct ParsedReceipt {
    status: String,
    head: String,
    dirty: bool,
    suites: Vec<(String, u64, u64, u64)>,
}

fn parse_receipt_doc(doc: &Map<String, Value>) -> Option<ParsedReceipt> {
    let head = doc.get("head").and_then(Value::as_str)?;
    let status = doc.get("status").and_then(Value::as_str)?;
    let dirty = doc.get("dirty").and_then(Value::as_bool)?;
    let suites_obj = doc.get("suites").and_then(Value::as_object)?;
    if !is_full_hex_sha(head) || !matches!(status, "passed" | "failed") {
        return None;
    }
    let selected: Vec<String> = match doc.get("selected_suites") {
        Some(Value::Array(arr)) => {
            let mut names = Vec::with_capacity(arr.len());
            for item in arr {
                names.push(item.as_str()?.to_owned());
            }
            names
        }
        Some(_) => return None,
        None => suites_obj.keys().cloned().collect(),
    };
    let mut rows = Vec::with_capacity(selected.len());
    for suite in selected {
        let counts = suites_obj.get(&suite).and_then(Value::as_object)?;
        let ran = counts.get("ran").and_then(Value::as_u64)?;
        let failed = counts.get("failed").and_then(Value::as_u64)?;
        let skipped = counts.get("skipped").and_then(Value::as_u64)?;
        rows.push((suite, ran, failed, skipped));
    }
    Some(ParsedReceipt {
        status: status.to_owned(),
        head: head.to_ascii_lowercase(),
        dirty,
        suites: rows,
    })
}

enum GateBinding {
    Absent,
    Invalid,
    Valid {
        pr: u64,
        pr_head: String,
        tested_merge: String,
        slot: Option<String>,
    },
}

fn read_gate_binding(
    receipt_path: &Path,
    receipt_bytes: &[u8],
    roots: &[PathBuf],
    limit: usize,
) -> GateBinding {
    let Some(name) = receipt_path.file_name().and_then(|n| n.to_str()) else {
        return GateBinding::Absent;
    };
    let sidecar = receipt_path.with_file_name(format!("{name}{GATE_SIDECAR_SUFFIX}"));
    match fs::symlink_metadata(&sidecar) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return GateBinding::Absent,
        Err(_) => return GateBinding::Invalid,
        Ok(meta) if is_reparse_or_symlink(&meta) || !meta.is_file() => return GateBinding::Invalid,
        Ok(_) => {}
    }
    let Some(raw) = read_under_roots(&sidecar, roots, limit) else {
        return GateBinding::Invalid;
    };
    let Ok(Value::Object(doc)) = parse_strict(&raw, JsonLimits::strict(limit, MAX_JSON_DEPTH))
    else {
        return GateBinding::Invalid;
    };
    let expected_digest = hex_encode_lower(&Sha256::digest(receipt_bytes));
    let Some(schema_version) = doc.get("schema_version").and_then(Value::as_u64) else {
        return GateBinding::Invalid;
    };
    let Some(digest) = doc.get("receipt_sha256").and_then(Value::as_str) else {
        return GateBinding::Invalid;
    };
    let Some(pr) = doc.get("pr").and_then(Value::as_u64) else {
        return GateBinding::Invalid;
    };
    let Some(pr_head) = doc.get("pr_head").and_then(Value::as_str) else {
        return GateBinding::Invalid;
    };
    let Some(tested_merge) = doc.get("tested_merge").and_then(Value::as_str) else {
        return GateBinding::Invalid;
    };
    if schema_version != GATE_SIDECAR_VERSION
        || !is_sha256_hex_lower(digest)
        || digest != expected_digest
        || pr == 0
        || !is_full_hex_sha(pr_head)
        || !is_full_hex_sha(tested_merge)
    {
        return GateBinding::Invalid;
    }
    let slot = doc
        .get("slot")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    GateBinding::Valid {
        pr,
        pr_head: pr_head.to_ascii_lowercase(),
        tested_merge: tested_merge.to_ascii_lowercase(),
        slot,
    }
}

fn verification_lines(
    dir_str: &str,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Vec<String> {
    if dir_str.is_empty() {
        return Vec::new();
    }
    let folder = abspath(Path::new(dir_str));
    let meta = match fs::symlink_metadata(&folder) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return vec![VERIFICATION_UNAVAILABLE.to_owned()],
    };
    if is_reparse_or_symlink(&meta) {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    }
    if !meta.is_dir() {
        return Vec::new();
    }
    let Some(root) = most_specific_root(&folder, roots) else {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    };
    if verify_relative_chain_no_reparse(&folder, root).is_err() {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    }
    let Ok(entries) = fs::read_dir(&folder) else {
        return vec![VERIFICATION_UNAVAILABLE.to_owned()];
    };
    let mut candidates: Vec<(i128, String, i64)> = Vec::new();
    for (idx, entry_res) in entries.enumerate() {
        if idx >= limits.verification_scan_files {
            break;
        }
        let Ok(entry) = entry_res else {
            continue;
        };
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        if !is_receipt_filename(&name) {
            continue;
        }
        let Ok(item_meta) = fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if item_meta.is_file() && !is_reparse_or_symlink(&item_meta) {
            let (mtime_ns, mtime_secs) = item_meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or((0i128, 0i64), |d| {
                    (d.as_nanos() as i128, d.as_secs() as i64)
                });
            candidates.push((-mtime_ns, name, mtime_secs));
        }
    }
    if candidates.is_empty() {
        return Vec::new();
    }
    candidates.sort();
    let mut skipped: usize = 0;
    for (_, name, mtime_secs) in candidates
        .into_iter()
        .take(limits.verification_receipt_reads)
    {
        let path = folder.join(&name);
        let Some(raw) = read_under_roots(&path, roots, limits.verification_receipt_bytes) else {
            skipped += 1;
            continue;
        };
        let Ok(Value::Object(doc)) = parse_strict(
            &raw,
            JsonLimits::strict(limits.verification_receipt_bytes, MAX_JSON_DEPTH),
        ) else {
            skipped += 1;
            continue;
        };
        let Some(parsed) = parse_receipt_doc(&doc) else {
            continue;
        };
        let binding = read_gate_binding(&path, &raw, roots, limits.verification_receipt_bytes);
        let suites_text = if parsed.suites.is_empty() {
            "none".to_owned()
        } else {
            parsed
                .suites
                .iter()
                .map(|(s, r, f, sk)| format!("{s} {r} ran, {f} failed, {sk} skipped"))
                .collect::<Vec<_>>()
                .join("; ")
        };
        let stamp = DateTime::<Utc>::from_timestamp(mtime_secs, 0)
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|| "unknown".to_owned());
        let dirty_suffix = if parsed.dirty { ", dirty" } else { "" };
        let short_head: String = parsed.head.chars().take(SHORT_SHA_CHARS).collect();
        let mut lines = vec![
            String::new(),
            VERIFICATION_HEADING.to_owned(),
            String::new(),
            format!(
                "- Receipt: {} ({}{dirty_suffix})",
                format_field(Some(&name)),
                parsed.status
            ),
            format!("- Suites: {}", format_field(Some(&suites_text))),
            format!("- Head: {short_head}"),
        ];
        match binding {
            GateBinding::Valid {
                pr,
                pr_head,
                tested_merge,
                slot,
            } => {
                let short_pr: String = pr_head.chars().take(SHORT_SHA_CHARS).collect();
                let short_merge: String = tested_merge.chars().take(SHORT_SHA_CHARS).collect();
                lines.push(format!(
                    "- Gate: PR #{pr} head {short_pr}, merge {short_merge}, slot {}",
                    format_field(slot.as_deref())
                ));
            }
            GateBinding::Invalid => {
                lines.push("- Gate: sidecar unreadable or not bound to this receipt".to_owned());
            }
            GateBinding::Absent => {}
        }
        lines.push(format!("- Finished: {stamp} (receipt mtime)"));
        if skipped > 0 {
            lines.push(format!(
                "- Skipped: {skipped} newer unreadable or malformed receipt file(s)"
            ));
        }
        return lines;
    }
    vec![VERIFICATION_UNAVAILABLE.to_owned()]
}

fn dispatch_lines(
    ledger_path_str: &str,
    max_items: usize,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Vec<String> {
    if ledger_path_str.is_empty() {
        return Vec::new();
    }
    let path = abspath(Path::new(ledger_path_str));
    let Some(root) = most_specific_root(&path, roots) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    if let Err(e) = verify_relative_chain_no_reparse(&path, root) {
        return if e.kind() == io::ErrorKind::NotFound {
            Vec::new()
        } else {
            vec![DISPATCH_UNAVAILABLE.to_owned()]
        };
    }
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => return vec![DISPATCH_UNAVAILABLE.to_owned()],
        Ok(meta) if is_reparse_or_symlink(&meta) || !meta.is_file() => {
            return vec![DISPATCH_UNAVAILABLE.to_owned()];
        }
        Ok(_) => {}
    }
    let Some(raw) = read_under_roots(&path, roots, limits.dispatch_ledger_bytes) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    let Ok(Value::Object(doc)) = parse_strict(
        &raw,
        JsonLimits::strict(limits.dispatch_ledger_bytes, MAX_JSON_DEPTH),
    ) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };
    if doc.get("schema").and_then(Value::as_u64) != Some(DISPATCH_LEDGER_SCHEMA) {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    }
    let Some(rows) = doc.get("rows").and_then(Value::as_object) else {
        return vec![DISPATCH_UNAVAILABLE.to_owned()];
    };

    let mut active: Vec<(usize, String, String)> = Vec::new();
    let mut skipped: usize = 0;
    for (key, val) in rows {
        let Some(row) = val.as_object() else {
            skipped += 1;
            continue;
        };
        let Some(state_str) = row.get("state").and_then(Value::as_str) else {
            continue;
        };
        let Some(rank) = DISPATCH_ACTIVE_STATES.iter().position(|s| *s == state_str) else {
            continue;
        };
        let id_ok = row.get("id").and_then(Value::as_str) == Some(key.as_str())
            && validate_dispatch_id(key);
        let owner_val = row.get("owner").and_then(Value::as_str);
        let task_val = row.get("task").and_then(Value::as_str);
        if !id_ok || owner_val.is_none() || task_val.is_none() {
            skipped += 1;
            continue;
        }
        let owner_clean = clean_inline(&scrub_for_export(owner_val.unwrap_or(""), None));
        let task_clean = clean_inline(&scrub_for_export(task_val.unwrap_or(""), None));
        let owner_disp = if owner_clean.is_empty() {
            "unknown"
        } else {
            owner_clean.as_str()
        };
        let task_disp = if task_clean.is_empty() {
            "(no task)"
        } else {
            task_clean.as_str()
        };
        let mut line = format!("- {key} [{state_str}] {owner_disp}: {task_disp}");
        let repo_clean = row
            .get("repo")
            .and_then(Value::as_str)
            .map(|r| clean_inline(&scrub_for_export(r, None)))
            .unwrap_or_default();
        let pr_num = row.get("pr").and_then(Value::as_u64).filter(|&n| n > 0);
        if let Some(pr) = pr_num {
            if !repo_clean.is_empty() {
                line.push_str(&format!(" ({repo_clean}#{pr})"));
            } else {
                line.push_str(&format!(" (PR #{pr})"));
            }
        } else if !repo_clean.is_empty() {
            line.push_str(&format!(" ({repo_clean})"));
        }
        if line.chars().count() > DISPATCH_LINE_CHARS {
            let prefix: String = line
                .chars()
                .take(DISPATCH_LINE_CHARS.saturating_sub(ELLIPSIS.len()))
                .collect();
            line = format!("{prefix}{ELLIPSIS}");
        }
        active.push((rank, key.clone(), line));
    }

    if active.is_empty() && skipped == 0 {
        return Vec::new();
    }
    active.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut lines = vec![String::new(), DISPATCH_HEADING.to_owned(), String::new()];
    for (_, _, line) in active.iter().take(max_items) {
        lines.push(line.clone());
    }
    if active.len() > max_items {
        lines.push(format!(
            "- ... {} more active dispatch(es) not shown",
            active.len() - max_items
        ));
    }
    if skipped > 0 {
        lines.push(format!("- Skipped: {skipped} malformed ledger row(s)"));
    }
    lines
}

fn transcript_last_assistant_message(
    transcript_path: &str,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Option<String> {
    if transcript_path.is_empty() {
        return None;
    }
    let path = abspath(Path::new(transcript_path));
    let root = most_specific_root(&path, roots)?;
    verify_relative_chain_no_reparse(&path, root).ok()?;
    check_leaf_regular(&path).ok()?;
    let mut file = File::open(&path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let budget = limits.reference_bytes as u64;
    let offset = file_len.saturating_sub(budget);
    let mut partial_row = false;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset - 1)).ok()?;
        let mut prev = [0u8; 1];
        if file.read_exact(&mut prev).is_ok() {
            partial_row = prev[0] != b'\n';
        }
    } else {
        file.seek(SeekFrom::Start(0)).ok()?;
    }
    let mut raw = Vec::new();
    file.take(budget).read_to_end(&mut raw).ok()?;
    let slice: &[u8] = if partial_row {
        match raw.iter().position(|&b| b == b'\n') {
            Some(pos) => &raw[pos + 1..],
            None => &[],
        }
    } else {
        &raw
    };
    for line in slice.split(|&b| b == b'\n').rev() {
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = parse_strict(
            trimmed,
            JsonLimits::strict(limits.reference_bytes, MAX_JSON_DEPTH),
        ) else {
            continue;
        };
        if obj.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(msg) = obj.get("message").and_then(Value::as_object) else {
            continue;
        };
        let is_assistant = obj.get("type").and_then(Value::as_str) == Some("assistant")
            || msg.get("role").and_then(Value::as_str) == Some("assistant");
        if !is_assistant {
            continue;
        }
        let parts: Vec<String> = match msg.get("content") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(blocks)) => blocks
                .iter()
                .filter_map(|b| {
                    let obj = b.as_object()?;
                    if obj.get("type").and_then(Value::as_str) == Some("text") {
                        obj.get("text").and_then(Value::as_str).map(ToOwned::to_owned)
                    } else {
                        None
                    }
                })
                .collect(),
            _ => Vec::new(),
        };
        let joined = parts
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !joined.is_empty() {
            return Some(joined);
        }
    }
    None
}

fn excerpt_text(
    event: &Map<String, Value>,
    options: &HandoffSnapshotOptions,
    limits: SnapshotLimits,
    roots: &[PathBuf],
) -> Option<String> {
    if options.excerpt_chars == 0 {
        return None;
    }
    let raw = event
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            event
                .get("transcript_path")
                .and_then(Value::as_str)
                .and_then(|p| transcript_last_assistant_message(p, limits, roots))
        })?;
    let redacted = scrub_for_export(raw.trim(), None);
    let trimmed = redacted.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.chars().count() <= options.excerpt_chars {
        Some(trimmed.to_owned())
    } else {
        let prefix: String = trimmed.chars().take(options.excerpt_chars).collect();
        Some(format!("{}{EXCERPT_TRUNCATED}", prefix.trim_end()))
    }
}

/// Build deterministic, bounded, secret-redacted UTF-8 snapshot bytes.
#[must_use]
pub fn build_snapshot(
    event: &Map<String, Value>,
    options: &HandoffSnapshotOptions,
    limits: SnapshotLimits,
    roots: &[PathBuf],
    thread: Option<&str>,
    now_secs: i64,
) -> Vec<u8> {
    let stamp = DateTime::<Utc>::from_timestamp(now_secs, 0)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned());
    let mut lines = vec![
        MARKER.to_owned(),
        "# Handoff snapshot".to_owned(),
        String::new(),
        "Automatic zero-LLM snapshot written by Fleet Watch at an idle Stop. \
         A handoff the agent writes itself replaces it."
            .to_owned(),
        String::new(),
        format!("- Written: {stamp}"),
        format!(
            "- Provider: {}",
            format_field(event.get("provider").and_then(Value::as_str))
        ),
        format!(
            "- Session: {}",
            format_field(event.get("session_id").and_then(Value::as_str))
        ),
        format!("- Thread: {}", format_field(thread)),
        format!(
            "- Working directory: {}",
            format_field(event.get("cwd").and_then(Value::as_str))
        ),
    ];

    if options.workspace_state {
        let git = event
            .get("cwd")
            .and_then(Value::as_str)
            .and_then(|cwd| read_git_state(cwd, roots, limits.reference_bytes));
        match git {
            Some((branch, head)) => lines.push(format!(
                "- Git: branch {} at {}",
                format_field(Some(&branch)),
                format_field(Some(&head))
            )),
            None => lines.push("- Git: unavailable".to_owned()),
        }
    }

    lines.extend(verification_lines(
        &options.verification_receipts_dir,
        limits,
        roots,
    ));
    lines.extend(dispatch_lines(
        &options.dispatch_ledger_path,
        options.dispatch_ledger_max_items,
        limits,
        roots,
    ));

    if let Some(excerpt) = excerpt_text(event, options, limits, roots) {
        lines.push(String::new());
        lines.push("## Last assistant message (excerpt)".to_owned());
        lines.push(String::new());
        for line in excerpt.lines() {
            if line.is_empty() {
                lines.push(">".to_owned());
            } else {
                lines.push(format!("> {line}"));
            }
        }
    }

    let mut joined = lines.join("\n");
    joined.push('\n');
    let clean = joined.replace('\0', "\u{FFFD}");
    let bytes = clean.into_bytes();
    let limit = options.max_bytes;
    if bytes.len() <= limit {
        return bytes;
    }
    let tail = TRUNCATED_SUFFIX.as_bytes();
    let keep = limit.saturating_sub(tail.len());
    let mut cut = keep;
    while cut > 0 && !std::str::from_utf8(&bytes[..cut]).is_ok() {
        cut -= 1;
    }
    let mut out = Vec::with_capacity(cut + tail.len());
    out.extend_from_slice(&bytes[..cut]);
    out.extend_from_slice(tail);
    out
}

// ---- Manual Handoff Protection & Evaluation -------------------------------------------------

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn validate_t3_thread_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_THREAD_ID_CHARS).contains(&bytes.len())
        && value != T3_AUTO_THREAD
        && !value.starts_with(T3_SUBAGENT_PREFIX)
        && bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn resolve_auto_thread_with_env(
    event: &Map<String, Value>,
    env_hint: Option<&str>,
) -> Option<String> {
    if event.get("subagent").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let candidate = event
        .get("t3_thread_id")
        .or_else(|| event.get("thread_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| validate_t3_thread_id(s))?;
    if let Some(hint) = env_hint.map(str::trim).filter(|s| !s.is_empty()) {
        if hint != candidate {
            return None;
        }
    }
    Some(candidate.to_owned())
}

fn auto_clear_source_allowed_with_env(
    event: &Map<String, Value>,
    ac: &AutoClearBinding,
    env_hint: Option<&str>,
) -> bool {
    if ac.compact_mode != "t3_compact" && ac.reset_mode != "t3_fresh_context" {
        return true;
    }
    let source = ac.t3_source_conversation_id.as_str();
    let pinned = ac.t3_thread_id.as_str();
    let session_id = event.get("session_id").and_then(Value::as_str);
    if pinned == T3_AUTO_THREAD {
        return resolve_auto_thread_with_env(event, env_hint).is_some()
            && (source.is_empty() || session_id == Some(source));
    }
    if source == T3_AUTO_SOURCE {
        return !pinned.is_empty()
            && resolve_auto_thread_with_env(event, env_hint).as_deref() == Some(pinned);
    }
    !source.is_empty()
        && event.get("provider").and_then(Value::as_str) == Some("antigravity")
        && event.get("conversation_id").and_then(Value::as_str) == Some(source)
        && session_id == Some(source)
}

/// Enforce `auto_clear` source/thread binding (`hooks-pack/runtime.py` `auto_clear_source_allowed`).
#[must_use]
pub fn auto_clear_source_allowed(event: &Map<String, Value>, ac: &AutoClearBinding) -> bool {
    let env_hint = std::env::var(T3_THREAD_ENV).ok();
    auto_clear_source_allowed_with_env(event, ac, env_hint.as_deref())
}

/// Per-session file-safe digest scoped by provider and session ID (`hooks-pack/runtime.py` `session_key`).
#[must_use]
pub fn session_key(prefix: &str, event: &Map<String, Value>) -> Option<String> {
    let session = event.get("session_id").and_then(Value::as_str)?;
    if session.trim().is_empty() || session.chars().count() > MAX_SESSION_ID_CHARS {
        return None;
    }
    let provider = match event.get("provider") {
        None => "",
        Some(Value::String(s)) if s.chars().count() <= MAX_PROVIDER_CHARS => s.as_str(),
        _ => return None,
    };
    let encoded = serde_json::to_vec(&json!([provider, session])).ok()?;
    let digest = hex_encode_lower(&Sha256::digest(&encoded));
    let clean_prefix = prefix.replace('_', "-");
    Some(format!("{clean_prefix}-{}", &digest[..SESSION_HASH_HEX_LEN]))
}

/// File-safe per-thread key matching `hooks-pack/runtime.py` `thread_key`.
fn thread_key(thread: &str) -> String {
    let mut readable = String::new();
    let mut prev_underscore = false;
    for ch in thread.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            readable.push(ch);
            prev_underscore = false;
        } else if !prev_underscore {
            readable.push('_');
            prev_underscore = true;
        }
    }
    let trimmed = readable.trim_matches('_');
    let capped: String = trimmed.chars().take(THREAD_KEY_READABLE_CHARS).collect();
    let digest = hex_encode_lower(&Sha256::digest(thread.as_bytes()));
    let short = &digest[..THREAD_KEY_DIGEST_CHARS];
    if capped.is_empty() {
        short.to_owned()
    } else {
        format!("{capped}-{short}")
    }
}

/// Validate `state_root` and every ancestor/component against symlinks, Windows reparse points,
/// junctions, ADS streams, and device paths.
fn validate_state_root(raw: &str) -> io::Result<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(is_control_char) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid state_root",
        ));
    }
    let raw_path = Path::new(trimmed);
    if is_windows_device_path(raw_path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "device path state_root",
        ));
    }
    let abs = abspath(raw_path);
    if is_windows_device_path(&abs) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "device path state_root",
        ));
    }
    let mut cur = PathBuf::new();
    let mut missing = false;
    for comp in abs.components() {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
                continue;
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
                continue;
            }
            Component::Normal(seg) => {
                #[cfg(windows)]
                if seg.to_string_lossy().contains(':') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "alternate data stream in state_root",
                    ));
                }
                cur.push(seg);
                if is_windows_device_path(&cur) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "device path component in state_root",
                    ));
                }
            }
            Component::CurDir | Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid path component in state_root",
                ));
            }
        }
        if missing {
            continue;
        }
        match fs::symlink_metadata(&cur) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) || !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "redirected or non-directory state_root ancestor",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing = true;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(abs)
}

fn ensure_state_root_safe(raw: &str) -> io::Result<PathBuf> {
    let safe_root = validate_state_root(raw)?;
    fs::create_dir_all(&safe_root)?;
    let verified = validate_state_root(&safe_root.to_string_lossy())?;
    let meta = fs::symlink_metadata(&verified)?;
    if is_reparse_or_symlink(&meta) || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "redirected or non-directory state_root",
        ));
    }
    Ok(verified)
}

fn session_state_path(state_root: &Path, event: &Map<String, Value>) -> Option<PathBuf> {
    let key = session_key(STATE_PREFIX, event)?;
    let path = state_root.join(format!("{key}.json"));
    if is_windows_device_path(&path) {
        return None;
    }
    Some(path)
}

fn manual_kept(
    path: &Path,
    policy: ManualHandoffPolicy,
    turn_started: Option<f64>,
    roots: &[PathBuf],
) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "redirected or irregular handoff",
        ));
    }
    let Some(root) = most_specific_root(path, roots) else {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "handoff outside reference roots",
        ));
    };
    verify_relative_chain_no_reparse(path, root)?;
    check_leaf_regular(path)?;
    let marker = MARKER.as_bytes();
    let file = File::open(path)?;
    let mut head_bytes = Vec::with_capacity(marker.len());
    file.take(marker.len() as u64).read_to_end(&mut head_bytes)?;
    if head_bytes.starts_with(marker) {
        return Ok(false);
    }
    if policy != ManualHandoffPolicy::ReplaceStale {
        return Ok(true);
    }
    let Some(started) = turn_started else {
        return Ok(true);
    };
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(f64::INFINITY, |d| d.as_secs_f64());
    Ok(mtime >= started - MANUAL_HANDOFF_FAT_TOLERANCE_SECS)
}

fn resolve_handoff_path(
    template: &str,
    event: &Map<String, Value>,
    thread: Option<&str>,
) -> Option<PathBuf> {
    if template.is_empty() {
        return None;
    }
    let mut expanded = template.to_owned();
    if expanded.contains("{session_key}") {
        let key = session_key(SESSION_FILE_SCOPE, event)?;
        expanded = expanded.replace("{session_key}", &key);
    }
    if expanded.contains("{thread_key}") {
        let tid = thread?.trim();
        if tid.is_empty() || tid == T3_AUTO_THREAD {
            return None;
        }
        expanded = expanded.replace("{thread_key}", &thread_key(tid));
    }
    Some(abspath(Path::new(&expanded)))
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
    if event.get("subagent").and_then(Value::as_bool) == Some(true) {
        return Ok(false);
    }
    let now_f64 = current_epoch_secs();
    let event_name = event.get("hook_event_name").and_then(Value::as_str);

    if event_name == Some("UserPromptSubmit") {
        if config.options.manual_handoff == ManualHandoffPolicy::ReplaceStale {
            if let Ok(safe_state_root) = ensure_state_root_safe(&config.options.state_root) {
                if let Some(state_path) = session_state_path(&safe_state_root, event) {
                    if check_leaf_regular(&state_path).is_ok() {
                        let payload = serde_json::to_vec(&json!({ "turn_started_at": now_f64 }))
                            .unwrap_or_default();
                        let _ = atomic_write_bytes(
                            &state_path,
                            &payload,
                            true,
                            ATOMIC_WRITE_RETRIES,
                            ATOMIC_WRITE_RETRY_BASE_MS,
                        );
                    }
                }
            }
        }
        return Ok(false);
    }

    if !is_idle_stop(event) {
        return Ok(false);
    }

    let effective_thread_id: Option<String> = if let Some(ref ac) = config.auto_clear {
        if !auto_clear_source_allowed_with_env(event, ac, env_hint) {
            return Ok(false);
        }
        if ac.t3_thread_id == T3_AUTO_THREAD {
            let Some(resolved) = resolve_auto_thread_with_env(event, env_hint) else {
                return Ok(false);
            };
            if !ac.t3_source_conversation_id.is_empty()
                && event.get("session_id").and_then(Value::as_str)
                    != Some(ac.t3_source_conversation_id.as_str())
            {
                return Ok(false);
            }
            Some(resolved)
        } else if !ac.t3_thread_id.is_empty() {
            Some(ac.t3_thread_id.clone())
        } else {
            config.thread_id.clone()
        }
    } else {
        config.thread_id.clone()
    };

    let Some(handoff_path) = resolve_handoff_path(
        &config.options.handoff_path,
        event,
        effective_thread_id.as_deref(),
    ) else {
        return Ok(false);
    };
    let Some(root) = most_specific_root(&handoff_path, &config.reference_roots) else {
        return Ok(false);
    };
    verify_relative_chain_no_reparse(&handoff_path, root)?;

    let turn_started = if config.options.manual_handoff == ManualHandoffPolicy::ReplaceStale {
        validate_state_root(&config.options.state_root)
            .ok()
            .filter(|root_dir| {
                fs::symlink_metadata(root_dir)
                    .map(|m| !is_reparse_or_symlink(&m) && m.is_dir())
                    .unwrap_or(false)
            })
            .and_then(|safe_state_root| {
                let sp = session_state_path(&safe_state_root, event)?;
                let (bytes, state) =
                    read_bytes_bounded(&sp, Some(&safe_state_root), config.limits.state_bytes);
                if state != ReadState::Ok {
                    return None;
                }
                let val = parse_strict(
                    &bytes?,
                    JsonLimits::strict(config.limits.state_bytes, MAX_JSON_DEPTH),
                )
                .ok()?;
                val.get("turn_started_at").and_then(Value::as_f64)
            })
    } else {
        None
    };

    if manual_kept(
        &handoff_path,
        config.options.manual_handoff,
        turn_started,
        &config.reference_roots,
    )? {
        return Ok(false);
    }

    let data = build_snapshot(
        event,
        &config.options,
        config.limits,
        &config.reference_roots,
        effective_thread_id.as_deref(),
        now_f64 as i64,
    );

    if !manual_kept(
        &handoff_path,
        config.options.manual_handoff,
        turn_started,
        &config.reference_roots,
    )? {
        atomic_write_bytes(
            &handoff_path,
            &data,
            true,
            ATOMIC_WRITE_RETRIES,
            ATOMIC_WRITE_RETRY_BASE_MS,
        )?;
        if read_under_roots(&handoff_path, &config.reference_roots, data.len()).as_deref()
            != Some(data.as_slice())
        {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "snapshot verification failed"));
        }
        return Ok(true);
    }
    Ok(false)
}

/// CLI entry point for `fw-hook-shim --module handoff_snapshot [--config PATH] [--skill-dir DIR]`.
///
/// Always fails open and writes `{}` to stdout so an idle `Stop` is never blocked.
pub fn run(config_path: Option<&Path>, skill_dir: Option<&Path>) {
    let mut stdin_buf = Vec::new();
    let _ = io::stdin()
        .take(MAX_STDIN_BYTES as u64 + 1)
        .read_to_end(&mut stdin_buf);

    if stdin_buf.len() <= MAX_STDIN_BYTES {
        let cfg_file = config_path
            .map(PathBuf::from)
            .or_else(|| skill_dir.map(|d| d.join(HOOKS_CONFIG_FILE)));
        if let Some(path) = cfg_file {
            let (raw_cfg, state) = read_bytes_bounded(&path, None, MAX_CONFIG_BYTES);
            if state == ReadState::Ok {
                if let Some(cfg_bytes) = raw_cfg {
                    if let Ok(cfg_val) = parse_strict(
                        &cfg_bytes,
                        JsonLimits::strict(MAX_CONFIG_BYTES, MAX_JSON_DEPTH),
                    ) {
                        if let Some(cfg) = parse_config(&cfg_val) {
                            if let Ok(Value::Object(event)) = parse_strict(
                                &stdin_buf,
                                JsonLimits::strict(MAX_STDIN_BYTES, MAX_JSON_DEPTH),
                            ) {
                                let _ = evaluate_event(&event, &cfg);
                            }
                        }
                    }
                }
            }
        }
    }

    let mut out = io::stdout().lock();
    let _ = out.write_all(b"{}\n");
    let _ = out.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(prefix: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn build_snapshot_includes_dispatch_ledger_and_redacts_secrets() {
        let root = temp_dir("fw-hs-build");
        let ledger_path = root.join("dispatch-ledger.json");
        let fake_proj_token = format!("{}{}", "sk-proj-", "abcdefghijklmnopqrstuvwxyz123456");
        let ledger = json!({
            "schema": 1,
            "updated_at": "2026-12-10T10:00:00Z",
            "rows": {
                "pr-10": {
                    "id": "pr-10",
                    "owner": "neon",
                    "task": format!("Ship with {fake_proj_token}"),
                    "repo": "AriJaeKim/fleet-watch",
                    "pr": 10,
                    "state": "awaiting_review"
                },
                "pr-01": {
                    "id": "pr-01",
                    "owner": "worker",
                    "task": "Active task",
                    "state": "in_flight"
                },
                "pr-99": {
                    "id": "pr-99",
                    "owner": "worker",
                    "task": "Closed task",
                    "state": "done"
                }
            }
        });
        fs::write(&ledger_path, serde_json::to_vec(&ledger).unwrap()).unwrap();

        let mut event = Map::new();
        event.insert("hook_event_name".into(), json!("Stop"));
        event.insert("provider".into(), json!("claude"));
        event.insert("session_id".into(), json!("sess-1"));
        event.insert("cwd".into(), json!(root.to_string_lossy().to_string()));
        event.insert(
            "last_assistant_message".into(),
            json!("Done! Authorization: Bearer secretvalue1234567890abcdef"),
        );

        let options = HandoffSnapshotOptions {
            enabled: true,
            handoff_path: root.join("handoff.md").to_string_lossy().to_string(),
            dispatch_ledger_path: ledger_path.to_string_lossy().to_string(),
            workspace_state: false,
            ..Default::default()
        };
        let bytes = build_snapshot(
            &event,
            &options,
            SnapshotLimits::default(),
            std::slice::from_ref(&root),
            Some("thr-1"),
            1_796_900_000,
        );
        let text = String::from_utf8(bytes).expect("valid utf8");
        assert!(text.starts_with(MARKER));
        assert!(text.contains("## In-flight dispatches"));
        // in_flight (pr-01) must precede awaiting_review (pr-10); closed (pr-99) excluded.
        let pos_01 = text.find("pr-01 [in_flight]").expect("pr-01 present");
        let pos_10 = text.find("pr-10 [awaiting_review]").expect("pr-10 present");
        assert!(pos_01 < pos_10);
        assert!(!text.contains("pr-99"));
        // Secrets must be redacted from both dispatch rows and assistant excerpt.
        assert!(!text.contains("abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!text.contains("secretvalue1234567890"));
        assert!(text.contains("<redacted>"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_handoff_preserve_blocks_overwrite_but_marker_allows_refresh() {
        let root = temp_dir("fw-hs-manual");
        let handoff = root.join("handoff.md");
        fs::write(&handoff, "# Hand-written handoff\nDo not overwrite.\n").unwrap();

        let cfg = HandoffSnapshotConfig {
            global_enabled: true,
            options: HandoffSnapshotOptions {
                enabled: true,
                handoff_path: handoff.to_string_lossy().to_string(),
                manual_handoff: ManualHandoffPolicy::Preserve,
                workspace_state: false,
                ..Default::default()
            },
            limits: SnapshotLimits::default(),
            reference_roots: vec![root.clone()],
            thread_id: None,
            auto_clear: None,
        };
        let mut event = Map::new();
        event.insert("hook_event_name".into(), json!("Stop"));
        event.insert("session_id".into(), json!("sess-2"));

        let wrote = evaluate_event(&event, &cfg).expect("evaluate preserve");
        assert!(!wrote);
        let content = fs::read_to_string(&handoff).unwrap();
        assert!(content.starts_with("# Hand-written handoff"));

        // Overwriting an existing automatic snapshot (starting with MARKER) succeeds.
        fs::write(&handoff, format!("{MARKER}\nold snapshot\n")).unwrap();
        let wrote_auto = evaluate_event(&event, &cfg).expect("evaluate overwrite auto");
        assert!(wrote_auto);
        let refreshed = fs::read_to_string(&handoff).unwrap();
        assert!(refreshed.contains("# Handoff snapshot"));
        assert!(refreshed.contains("- Session: sess-2"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_snapshot_respects_max_bytes_and_truncates_utf8_safely() {
        let root = temp_dir("fw-hs-trunc");
        let mut event = Map::new();
        event.insert("hook_event_name".into(), json!("Stop"));
        event.insert("session_id".into(), json!("sess-trunc"));
        event.insert("last_assistant_message".into(), json!("é".repeat(2_000)));

        let options = HandoffSnapshotOptions {
            enabled: true,
            max_bytes: MIN_MAX_BYTES,
            excerpt_chars: 3_000,
            workspace_state: false,
            ..Default::default()
        };
        let bytes = build_snapshot(
            &event,
            &options,
            SnapshotLimits::default(),
            std::slice::from_ref(&root),
            None,
            1_796_900_000,
        );
        assert!(bytes.len() <= MIN_MAX_BYTES);
        let text = String::from_utf8(bytes).expect("valid utf8 after truncation");
        assert!(text.ends_with(TRUNCATED_SUFFIX));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn build_snapshot_reads_git_verification_receipt_and_transcript_tail() {
        let root = temp_dir("fw-hs-full");
        // Set up fake .git directory under root.
        let git_dir = root.join(".git");
        fs::create_dir_all(git_dir.join("refs/heads/feat")).unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/feat/test-branch\n").unwrap();
        fs::write(
            git_dir.join("refs/heads/feat/test-branch"),
            "0123456789abcdef0123456789abcdef01234567\n",
        )
        .unwrap();

        // Set up verification receipt + bound gate sidecar.
        let receipts_dir = root.join("receipts");
        fs::create_dir_all(&receipts_dir).unwrap();
        let receipt_path = receipts_dir.join("core-pass.json");
        let receipt_bytes = serde_json::to_vec(&json!({
            "head": "0123456789abcdef0123456789abcdef01234567",
            "status": "passed",
            "dirty": false,
            "selected_suites": ["core"],
            "suites": { "core": { "ran": 42, "failed": 0, "skipped": 1 } }
        }))
        .unwrap();
        fs::write(&receipt_path, &receipt_bytes).unwrap();
        let receipt_digest = hex_encode_lower(&Sha256::digest(&receipt_bytes));
        let sidecar_path = receipts_dir.join("core-pass.json.gate.json");
        fs::write(
            &sidecar_path,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "receipt_sha256": receipt_digest,
                "pr": 1480,
                "pr_head": "0123456789abcdef0123456789abcdef01234567",
                "tested_merge": "fedcba9876543210fedcba9876543210fedcba98",
                "slot": "slot-1"
            }))
            .unwrap(),
        )
        .unwrap();

        // Set up transcript JSONL with a sidechain entry after the main assistant reply.
        let transcript = root.join("transcript.jsonl");
        let fake_gh_token = format!("{}{}", "ghp_", "Z9y8X7w6V5u4T3s2R1q0P9o8");
        let t_lines = [
            json!({"type": "assistant", "message": {"role": "assistant", "content": [{"type": "text", "text": format!("Main reply with {fake_gh_token}")}]}}).to_string(),
            json!({"type": "assistant", "isSidechain": true, "message": {"role": "assistant", "content": "Sidechain noise"}}).to_string(),
        ]
        .join("\n");
        fs::write(&transcript, t_lines).unwrap();

        let mut event = Map::new();
        event.insert("hook_event_name".into(), json!("Stop"));
        event.insert("provider".into(), json!("claude"));
        event.insert("session_id".into(), json!("sess-full"));
        event.insert("cwd".into(), json!(root.to_string_lossy().to_string()));
        event.insert(
            "transcript_path".into(),
            json!(transcript.to_string_lossy().to_string()),
        );

        let options = HandoffSnapshotOptions {
            enabled: true,
            workspace_state: true,
            verification_receipts_dir: receipts_dir.to_string_lossy().to_string(),
            dispatch_ledger_path: std::env::temp_dir()
                .join("outside-root-ledger.json")
                .to_string_lossy()
                .to_string(),
            ..Default::default()
        };
        let bytes = build_snapshot(
            &event,
            &options,
            SnapshotLimits::default(),
            std::slice::from_ref(&root),
            Some("thr-full"),
            1_796_900_000,
        );
        let text = String::from_utf8(bytes).expect("valid utf8");
        assert!(text.contains("- Git: branch feat/test-branch at 0123456789ab"));
        assert!(text.contains("## Last verification"));
        assert!(text.contains("- Receipt: core-pass.json (passed)"));
        assert!(text.contains("- Gate: PR #1480 head 0123456789ab, merge fedcba987654, slot slot-1"));
        assert!(text.contains(DISPATCH_UNAVAILABLE));
        assert!(text.contains("> Main reply with <redacted>"));
        assert!(!text.contains("Sidechain noise"));
        assert!(!text.contains("Z9y8X7w6V5u4T3s2R1q0P9o8"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn session_key_hashes_provider_and_session_to_32_hex_without_cross_provider_collision() {
        let mut ev_claude = Map::new();
        ev_claude.insert("provider".into(), json!("claude_code"));
        ev_claude.insert("session_id".into(), json!("shared-sess-1"));

        let mut ev_codex = Map::new();
        ev_codex.insert("provider".into(), json!("codex"));
        ev_codex.insert("session_id".into(), json!("shared-sess-1"));

        let k_claude = session_key(STATE_PREFIX, &ev_claude).expect("claude key");
        let k_codex = session_key(STATE_PREFIX, &ev_codex).expect("codex key");

        assert!(k_claude.starts_with("snapshot-"));
        assert_eq!(k_claude.len(), "snapshot-".len() + 32);
        assert_eq!(k_codex.len(), "snapshot-".len() + 32);
        assert_ne!(k_claude, k_codex);

        let expected = hex_encode_lower(&Sha256::digest(
            serde_json::to_vec(&json!(["claude_code", "shared-sess-1"])).unwrap(),
        ));
        assert_eq!(k_claude, format!("snapshot-{}", &expected[..32]));

        let p_claude = resolve_handoff_path("/tmp/{session_key}/handoff.md", &ev_claude, None)
            .expect("claude path");
        let p_codex = resolve_handoff_path("/tmp/{session_key}/handoff.md", &ev_codex, None)
            .expect("codex path");
        assert_ne!(p_claude, p_codex);
        assert!(p_claude.to_string_lossy().contains("checkpoint-"));
    }

    #[test]
    fn state_root_rejects_device_paths_and_redirected_directories() {
        assert!(validate_state_root("").is_err());
        assert!(validate_state_root("   ").is_err());
        #[cfg(windows)]
        {
            assert!(validate_state_root(r"\\.\NUL").is_err());
            assert!(validate_state_root(r"C:\Temp\CON").is_err());
            assert!(validate_state_root(r"C:\Temp\state:stream").is_err());
        }

        let base = temp_dir("fw-hs-state-root");
        let target = temp_dir("fw-hs-state-target");
        let link = base.join("redirected-state");

        #[cfg(windows)]
        let linked = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&target, &link).is_ok();

        if linked {
            assert!(validate_state_root(&link.to_string_lossy()).is_err());
            assert!(validate_state_root(&link.join("nested").to_string_lossy()).is_err());

            // UserPromptSubmit must refuse to write through redirected state_root.
            let cfg = HandoffSnapshotConfig {
                global_enabled: true,
                options: HandoffSnapshotOptions {
                    enabled: true,
                    handoff_path: base.join("handoff.md").to_string_lossy().to_string(),
                    state_root: link.to_string_lossy().to_string(),
                    manual_handoff: ManualHandoffPolicy::ReplaceStale,
                    workspace_state: false,
                    ..Default::default()
                },
                limits: SnapshotLimits::default(),
                reference_roots: vec![base.clone()],
                thread_id: None,
                auto_clear: None,
            };
            let mut prompt_ev = Map::new();
            prompt_ev.insert("hook_event_name".into(), json!("UserPromptSubmit"));
            prompt_ev.insert("provider".into(), json!("codex"));
            prompt_ev.insert("session_id".into(), json!("sess-redir"));
            assert!(!evaluate_event(&prompt_ev, &cfg).unwrap());
            assert!(fs::read_dir(&target).unwrap().next().is_none());
        }

        let _ = fs::remove_dir_all(&base);
        let _ = fs::remove_dir_all(&target);
    }

    #[test]
    fn auto_clear_source_binding_and_auto_thread_resolution() {
        let root = temp_dir("fw-hs-auto-clear");
        let raw_cfg = json!({
            "enabled": true,
            "roots": { "references": [root.to_string_lossy().to_string()] },
            "modules": {
                "auto_clear": {
                    "reset_mode": "t3_fresh_context",
                    "t3_thread_id": "auto",
                    "t3_source_conversation_id": ""
                },
                "handoff_snapshot": {
                    "enabled": true,
                    "handoff_path": root.join("{thread_key}-handoff.md").to_string_lossy().to_string(),
                    "workspace_state": false
                }
            }
        });
        let cfg = parse_config(&raw_cfg).expect("parse auto_clear config");
        assert_eq!(
            cfg.auto_clear.as_ref().map(|a| a.t3_thread_id.as_str()),
            Some("auto")
        );

        // Without resolvable thread_id on event, t3_thread_id == "auto" must stay inert.
        let mut ev_unresolved = Map::new();
        ev_unresolved.insert("hook_event_name".into(), json!("Stop"));
        ev_unresolved.insert("provider".into(), json!("codex"));
        ev_unresolved.insert("session_id".into(), json!("sess-auto-1"));
        assert!(!evaluate_event_with_env_hint(&ev_unresolved, &cfg, None)
            .expect("unresolved stays inert"));

        // Disagreeing T3CODE_THREAD_ID env hint must also stay inert.
        let mut ev_resolved = ev_unresolved.clone();
        ev_resolved.insert("t3_thread_id".into(), json!("mcp:launch:abc123"));
        assert!(!evaluate_event_with_env_hint(
            &ev_resolved,
            &cfg,
            Some("mcp:launch:different")
        )
        .expect("disagreeing env hint stays inert"));

        // With explicit t3_thread_id on event (and no disagreeing env hint), "auto" resolves and writes.
        assert!(evaluate_event_with_env_hint(&ev_resolved, &cfg, None)
            .expect("resolved auto writes"));

        // Pinned source binding rejects mismatched provider/conversation and allows exact match.
        let pinned_cfg = parse_config(&json!({
            "enabled": true,
            "roots": { "references": [root.to_string_lossy().to_string()] },
            "modules": {
                "auto_clear": {
                    "reset_mode": "t3_fresh_context",
                    "t3_thread_id": "mcp:launch:pinned-1",
                    "t3_source_conversation_id": "conv-expected"
                },
                "handoff_snapshot": {
                    "enabled": true,
                    "handoff_path": root.join("pinned-handoff.md").to_string_lossy().to_string(),
                    "workspace_state": false
                }
            }
        }))
        .expect("parse pinned config");

        let mut wrong_ev = Map::new();
        wrong_ev.insert("hook_event_name".into(), json!("Stop"));
        wrong_ev.insert("provider".into(), json!("codex"));
        wrong_ev.insert("session_id".into(), json!("conv-expected"));
        wrong_ev.insert("conversation_id".into(), json!("conv-expected"));
        assert!(!evaluate_event(&wrong_ev, &pinned_cfg).expect("wrong provider rejected"));

        let mut right_ev = Map::new();
        right_ev.insert("hook_event_name".into(), json!("Stop"));
        right_ev.insert("provider".into(), json!("antigravity"));
        right_ev.insert("session_id".into(), json!("conv-expected"));
        right_ev.insert("conversation_id".into(), json!("conv-expected"));
        assert!(evaluate_event(&right_ev, &pinned_cfg).expect("matching source allowed"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manual_kept_applies_two_second_fat_tolerance_and_git_rejects_empty_cwd() {
        let root = temp_dir("fw-hs-fat-tol");
        let handoff = root.join("handoff.md");
        fs::write(&handoff, "# Manual handoff\n").unwrap();
        let mtime = fs::symlink_metadata(&handoff)
            .unwrap()
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();

        // Within 2.0s FAT rounding window: keep the manual handoff.
        assert!(
            manual_kept(
                &handoff,
                ManualHandoffPolicy::ReplaceStale,
                Some(mtime + 1.5),
                std::slice::from_ref(&root),
            )
            .unwrap()
        );
        // Beyond 2.0s window: manual handoff is stale and replaceable.
        assert!(
            !manual_kept(
                &handoff,
                ManualHandoffPolicy::ReplaceStale,
                Some(mtime + 5.0),
                std::slice::from_ref(&root),
            )
            .unwrap()
        );

        // Empty or whitespace-only cwd must return None rather than resolving process CWD.
        assert_eq!(read_git_state("", std::slice::from_ref(&root), DEFAULT_REFERENCE_BYTES), None);
        assert_eq!(
            read_git_state("   ", std::slice::from_ref(&root), DEFAULT_REFERENCE_BYTES),
            None
        );

        let _ = fs::remove_dir_all(&root);
    }
}
