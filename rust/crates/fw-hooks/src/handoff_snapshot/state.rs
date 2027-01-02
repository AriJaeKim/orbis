//! Session/thread keys, T3 thread binding, `state_root` validation, and manual handoff guard.

use super::lifecycle;
use super::paths::{
    is_control_char, is_reparse_or_symlink, most_specific_root, verify_relative_chain_no_reparse,
};
use super::{
    AutoClearBinding, ManualHandoffPolicy, MARKER, STATE_PREFIX, T3_AUTO_THREAD,
    T3_SUBAGENT_PREFIX,
};
use crate::core_compat::storage::{abspath, check_leaf_regular, is_windows_device_path};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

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
/// Sentinel value for automatic T3 source binding (`hooks-pack/runtime.py` `T3_AUTO_SOURCE`).
const T3_AUTO_SOURCE: &str = "auto";
/// FAT filesystem mtime granularity tolerance (seconds) in `manual_kept` (`handoff_snapshot.py`).
const MANUAL_HANDOFF_FAT_TOLERANCE_SECS: f64 = 2.0;

pub(super) fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode_lower(&Sha256::digest(bytes))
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

pub(super) fn resolve_auto_thread_with_env(
    event: &Map<String, Value>,
    env_hint: Option<&str>,
) -> Option<String> {
    if lifecycle::is_subagent(event) {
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

pub(super) fn auto_clear_source_allowed_with_env(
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
pub(super) fn validate_state_root(raw: &str) -> io::Result<PathBuf> {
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

pub(super) fn ensure_state_root_safe(raw: &str) -> io::Result<PathBuf> {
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

pub(super) fn session_state_path(state_root: &Path, event: &Map<String, Value>) -> Option<PathBuf> {
    let key = session_key(STATE_PREFIX, event)?;
    let path = state_root.join(format!("{key}.json"));
    if is_windows_device_path(&path) {
        return None;
    }
    Some(path)
}

pub(super) fn manual_kept(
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

pub(super) fn resolve_handoff_path(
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
