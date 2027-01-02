//! Event, `hooks-config.json`, verification receipt, gate sidecar, and transcript parsing.

use super::paths::{
    is_full_hex_sha, is_reparse_or_symlink, is_sha256_hex_lower, most_specific_root,
    read_under_roots, verify_relative_chain_no_reparse,
};
use super::state::hex_encode_lower;
use super::{
    AutoClearBinding, HandoffSnapshotConfig, HandoffSnapshotOptions, ManualHandoffPolicy,
    SnapshotLimits, DEFAULT_DISPATCH_LEDGER_BYTES, DEFAULT_DISPATCH_MAX_ITEMS,
    DEFAULT_EXCERPT_CHARS, DEFAULT_MAX_BYTES, DEFAULT_REFERENCE_BYTES, DEFAULT_STATE_BYTES,
    DEFAULT_VERIFICATION_RECEIPT_BYTES, DEFAULT_VERIFICATION_RECEIPT_READS,
    DEFAULT_VERIFICATION_SCAN_FILES, GATE_SIDECAR_SUFFIX, GATE_SIDECAR_VERSION,
    MAX_CONFIG_BYTES_LIMIT, MAX_DISPATCH_LEDGER_BYTES, MAX_DISPATCH_MAX_ITEMS, MAX_EXCERPT_CHARS,
    MAX_JSON_DEPTH, MIN_DISPATCH_MAX_ITEMS, MIN_MAX_BYTES, MODULE_NAME, RECEIPT_SUFFIX,
    T3_AUTO_THREAD,
};
use crate::core_compat::json::{parse_strict, JsonLimits};
use crate::core_compat::storage::{abspath, check_leaf_regular};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Generic sidecar suffixes excluded from receipt scanning.
const SIDECAR_SUFFIXES: [&str; 2] = [".sidecar.json", ".meta.json"];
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

/// Returns `true` only for a top-level idle `Stop` event.
#[must_use]
pub fn is_idle_stop(event: &Map<String, Value>) -> bool {
    event.get("hook_event_name").and_then(Value::as_str) == Some("Stop")
        && event.get("stop_hook_active").and_then(Value::as_bool) != Some(true)
        && event.get("continuation_active").and_then(Value::as_bool) != Some(true)
        && event.get("busy").and_then(Value::as_bool) != Some(true)
        && event.get("fully_idle").and_then(Value::as_bool) != Some(false)
}

pub(super) fn usize_in_range(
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
    let hs = modules.get(MODULE_NAME).and_then(Value::as_object)?;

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
        excerpt_chars: usize_in_range(
            hs,
            "excerpt_chars",
            DEFAULT_EXCERPT_CHARS,
            0,
            MAX_EXCERPT_CHARS,
        ),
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

pub(super) fn is_receipt_filename(name: &str) -> bool {
    if name.starts_with('.')
        || !name.ends_with(RECEIPT_SUFFIX)
        || SIDECAR_SUFFIXES.iter().any(|s| name.ends_with(s))
    {
        return false;
    }
    let stem = &name[..name.len() - RECEIPT_SUFFIX.len()];
    !stem.contains(RECEIPT_SUFFIX)
}

pub(super) struct ParsedReceipt {
    pub(super) status: String,
    pub(super) head: String,
    pub(super) dirty: bool,
    pub(super) suites: Vec<(String, u64, u64, u64)>,
}

pub(super) fn parse_receipt_doc(doc: &Map<String, Value>) -> Option<ParsedReceipt> {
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

pub(super) enum GateBinding {
    Absent,
    Invalid,
    Valid {
        pr: u64,
        pr_head: String,
        tested_merge: String,
        slot: Option<String>,
    },
}

pub(super) fn read_gate_binding(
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

pub(super) fn transcript_last_assistant_message(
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
