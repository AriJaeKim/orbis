//! Gate queue configuration, path containment and close evidence checks.

mod receipts;

use self::receipts::{validate_bound_sidecar, validate_passed_receipt};
use super::super::{DispatchLedgerError, DispatchRow, GATE_SIDECAR_SUFFIX, MAX_JSON_DEPTH};
use super::{DispatchLedgerStore, strip_utf8_bom};
use crate::storage::{
    read, regular_exists_no_follow, verify_dir_no_reparse, verify_parent_no_reparse,
};
use fw_core::json::{Limits, parse_strict};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};

/// Maximum `gates/queue.json` size read during evidence-gated close verification (8 MiB).
const MAX_GATE_QUEUE_FILE_BYTES: usize = 8 * 1024 * 1024;
/// Maximum receipt file size read during close verification (16 MiB, matches `gate_receipt.py`).
const MAX_RECEIPT_FILE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum `.gate.json` sidecar size read during close verification (64 KiB, matches `gate_receipt.py`).
const MAX_SIDECAR_FILE_BYTES: usize = 64 * 1024;
/// Expected schema version for bound `.gate.json` sidecars.
const GATE_SIDECAR_SCHEMA_VERSION: u64 = 1;
/// Required full Git SHA-1 length for evidence-gated PR closes.
const FULL_GIT_SHA1_CHARS: usize = 40;
/// Full Git SHA-256 length accepted in receipt and sidecar commit fields.
const FULL_GIT_SHA256_CHARS: usize = 64;
/// Minimum abbreviated SHA prefix length accepted in queue entry expectations.
const MIN_GATE_SHA_PREFIX_CHARS: usize = 7;
/// Required verifier suite for PR / `fw_pr` evidence-gated closes.
const CLOSE_GATE_REQUIRED_SUITE: &str = "core";
/// Recognized Fleet Watch verifier suites (matches `gate_receipt.SUITES`).
const VALID_GATE_SUITES: [&str; 3] = ["core", "gui", "integration"];

impl DispatchLedgerStore {
    fn load_gate_queue_config(&self) -> Result<GateQueueConfig, DispatchLedgerError> {
        let Some(skill_dir) = self
            .skill_dir
            .as_deref()
            .filter(|d| !d.as_os_str().is_empty())
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(config) = self.read_skill_config(None)? else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(rules) = config.get("workflow_rules").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(slots_obj) = rules.get("slots").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        if slots_obj.is_empty() {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        }
        let mut slots = BTreeMap::new();
        let mut seen_lower = std::collections::BTreeSet::new();
        for (slot_name, suite_val) in slots_obj {
            if !is_valid_gate_slot(slot_name) {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            }
            if !seen_lower.insert(slot_name.to_ascii_lowercase()) {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            }
            let Some(suite) = suite_val.as_str() else {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            };
            if !VALID_GATE_SUITES.contains(&suite) {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            }
            slots.insert(slot_name.clone(), suite.to_owned());
        }

        let Some(gq) = rules.get("gate_queue").and_then(Value::as_object) else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(github_repo) = gq
            .get("github_repo")
            .and_then(Value::as_str)
            .and_then(canonical_github_repo)
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(queue_file) = gq
            .get("queue_file")
            .and_then(Value::as_str)
            .filter(|s| is_safe_relative_subpath(s, false))
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };
        let Some(receipt_subdir) = gq
            .get("receipt_subdir")
            .and_then(Value::as_str)
            .filter(|s| is_safe_relative_subpath(s, true))
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "gate_queue_config_invalid",
            ));
        };

        let raw_state_root = match rules.get("state_dir") {
            Some(Value::String(own)) if is_safe_absolute_path(own) => PathBuf::from(own),
            Some(Value::Null) | None => {
                let Some(subdir) = rules
                    .get("state_subdir")
                    .and_then(Value::as_str)
                    .filter(|s| is_safe_relative_subpath(s, false))
                else {
                    return Err(DispatchLedgerError::InvalidInput(
                        "gate_queue_config_invalid",
                    ));
                };
                skill_dir.join("daemon").join(subdir)
            }
            Some(_) => {
                return Err(DispatchLedgerError::InvalidInput(
                    "gate_queue_config_invalid",
                ));
            }
        };

        verify_dir_no_reparse(&raw_state_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let state_root = std::fs::canonicalize(&raw_state_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;

        let raw_queue_path = raw_state_root.join(queue_file);
        verify_parent_no_reparse(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let queue_exists = regular_exists_no_follow(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !queue_exists {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }
        let canonical_queue = std::fs::canonicalize(&raw_queue_path)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !canonical_queue.starts_with(&state_root) || canonical_queue == state_root {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }

        let raw_receipts_root = raw_state_root.join(receipt_subdir);
        verify_dir_no_reparse(&raw_receipts_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let receipts_root = std::fs::canonicalize(&raw_receipts_root)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        if !receipts_root.starts_with(&state_root) {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        }

        Ok(GateQueueConfig {
            queue_path: raw_queue_path,
            receipts_root,
            github_repo: github_repo.to_owned(),
            slots,
        })
    }

    pub(super) fn verify_gate_close_evidence(
        &self,
        row: &DispatchRow,
        gate_entry: Option<u64>,
    ) -> Result<(), DispatchLedgerError> {
        let Some(repo) = row.repo.as_deref().and_then(canonical_github_repo) else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(pr) = row.pr else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(head) = row
            .head_sha
            .as_deref()
            .filter(|h| h.len() == FULL_GIT_SHA1_CHARS && h.bytes().all(|b| b.is_ascii_hexdigit()))
        else {
            return Err(DispatchLedgerError::InvalidInput(
                "evidence_gated_close_missing_identity",
            ));
        };
        let Some(entry_id) = gate_entry.filter(|&id| id > 0) else {
            return Err(DispatchLedgerError::InvalidInput("missing_gate_entry"));
        };

        let cfg = self.load_gate_queue_config()?;

        // Ledger row repo must match configured workflow_rules.gate_queue.github_repo.
        if !repo.eq_ignore_ascii_case(&cfg.github_repo) {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"));
        }

        let queue_raw = read(&cfg.queue_path, MAX_GATE_QUEUE_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let queue_val = parse_strict(
            strip_utf8_bom(&queue_raw),
            Limits {
                max_bytes: MAX_GATE_QUEUE_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_queue_unavailable"))?;
        let Some(entries) = queue_val.get("entries").and_then(Value::as_array) else {
            return Err(DispatchLedgerError::InvalidInput("gate_queue_unavailable"));
        };

        let Some(entry) = entries.iter().find_map(|item| {
            let obj = item.as_object()?;
            (obj.get("id").and_then(Value::as_u64) == Some(entry_id)).then_some(obj)
        }) else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_not_found"));
        };

        let entry_state = entry
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if entry_state != "passed" {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_not_passed"));
        }

        let entry_head = entry
            .get("head")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let entry_pr = entry.get("pr").and_then(Value::as_u64);
        let entry_repo = entry
            .get("repo")
            .and_then(Value::as_str)
            .and_then(canonical_github_repo);
        let entry_slot = entry
            .get("slot")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mapped_suite = cfg.slots.get(entry_slot).map(String::as_str);

        if !entry_head.eq_ignore_ascii_case(head)
            || entry_pr != Some(pr)
            || entry_repo.is_none_or(|r| !r.eq_ignore_ascii_case(&cfg.github_repo))
            || mapped_suite != Some(CLOSE_GATE_REQUIRED_SUITE)
        {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_mismatch"));
        }

        let bound_run = entry.get("bound_run").and_then(Value::as_bool) == Some(true);
        let sidecar_ver = entry.get("sidecar_schema_version").and_then(Value::as_u64);
        let Some(entry_base) = entry
            .get("base")
            .and_then(Value::as_str)
            .filter(|s| is_valid_sha_prefix(s))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        let Some(entry_merge) = entry
            .get("merge")
            .and_then(Value::as_str)
            .filter(|s| is_valid_sha_prefix(s))
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        let Some(receipt_str) = entry
            .get("receipt")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        };
        if !bound_run || sidecar_ver != Some(GATE_SIDECAR_SCHEMA_VERSION) {
            return Err(DispatchLedgerError::InvalidInput("gate_entry_unbound"));
        }

        let (receipt_path, sidecar_path) =
            resolve_contained_receipt_paths(&cfg.receipts_root, receipt_str)?;

        let receipt_bytes = read(&receipt_path, MAX_RECEIPT_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
        let receipt_val = parse_strict(
            strip_utf8_bom(&receipt_bytes),
            Limits {
                max_bytes: MAX_RECEIPT_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;

        let receipt_head = validate_passed_receipt(&receipt_val, CLOSE_GATE_REQUIRED_SUITE)?;

        let sidecar_bytes = read(&sidecar_path, MAX_SIDECAR_FILE_BYTES)
            .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
        let sidecar_val = parse_strict(
            strip_utf8_bom(&sidecar_bytes),
            Limits {
                max_bytes: MAX_SIDECAR_FILE_BYTES,
                max_depth: MAX_JSON_DEPTH,
            },
        )
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;

        let expected_digest = hex::encode(Sha256::digest(&receipt_bytes));
        validate_bound_sidecar(
            &sidecar_val,
            &receipt_val,
            &BoundReceiptExpectations {
                receipt_head: &receipt_head,
                expected_digest: &expected_digest,
                cfg: &cfg,
                pr,
                pr_head: head,
                entry_base,
                entry_merge,
                entry_slot,
                required_suite: CLOSE_GATE_REQUIRED_SUITE,
            },
        )
    }
}

pub(super) fn requires_evidence_gate(dod_profile: Option<&str>, pr: Option<u64>) -> bool {
    pr.is_some() || dod_profile.is_some_and(|p| p.eq_ignore_ascii_case("fw_pr"))
}

struct GateQueueConfig {
    queue_path: PathBuf,
    receipts_root: PathBuf,
    github_repo: String,
    slots: BTreeMap<String, String>,
}

struct BoundReceiptExpectations<'a> {
    receipt_head: &'a str,
    expected_digest: &'a str,
    cfg: &'a GateQueueConfig,
    pr: u64,
    pr_head: &'a str,
    entry_base: &'a str,
    entry_merge: &'a str,
    entry_slot: &'a str,
    required_suite: &'a str,
}

fn is_windows_reserved_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_safe_path_str(value: &str) -> bool {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return false;
    }
    if value.starts_with(r"\\?\") || value.starts_with(r"\\.\") {
        return false;
    }
    let path = Path::new(value);
    for (idx, comp) in path.components().enumerate() {
        match comp {
            Component::Prefix(prefix) => {
                if idx != 0 {
                    return false;
                }
                let raw = prefix.as_os_str().to_string_lossy();
                let bytes = raw.as_bytes();
                if !(bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':') {
                    return false;
                }
            }
            Component::RootDir | Component::CurDir | Component::ParentDir => {}
            Component::Normal(seg) => {
                let Some(s) = seg.to_str() else {
                    return false;
                };
                if s.is_empty()
                    || s.ends_with(' ')
                    || s.ends_with('.')
                    || s.contains(':')
                    || is_windows_reserved_name(s)
                {
                    return false;
                }
            }
        }
    }
    let mut comps = path.components();
    !matches!(comps.next(), Some(Component::Prefix(_)))
        || matches!(comps.next(), Some(Component::RootDir))
}

fn is_safe_absolute_path(value: &str) -> bool {
    if !is_safe_path_str(value) {
        return false;
    }
    let path = Path::new(value);
    path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir))
}

fn is_safe_relative_subpath(value: &str, allow_dot: bool) -> bool {
    if !is_safe_path_str(value) || value.starts_with('/') || value.starts_with('\\') {
        return false;
    }
    let path = Path::new(value);
    if path.is_absolute() {
        return false;
    }
    let mut normal_count = 0usize;
    for comp in path.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir | Component::ParentDir => return false,
            Component::CurDir => {}
            Component::Normal(_) => normal_count += 1,
        }
    }
    normal_count > 0 || allow_dot
}

fn is_valid_gate_slot(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && !is_windows_reserved_name(value)
}

fn canonical_github_repo(value: &str) -> Option<&str> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let trimmed = value.trim();
    let (owner, name) = trimmed.split_once('/')?;
    if name.contains('/') || owner.is_empty() || name.is_empty() {
        return None;
    }
    if owner == "." || owner == ".." || name == "." || name == ".." {
        return None;
    }
    let owner_ok = owner
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && owner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    let name_ok = name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
    (owner_ok && name_ok).then_some(trimmed)
}

fn is_full_sha(value: &str) -> bool {
    (value.len() == FULL_GIT_SHA1_CHARS || value.len() == FULL_GIT_SHA256_CHARS)
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_valid_sha_prefix(value: &str) -> bool {
    (MIN_GATE_SHA_PREFIX_CHARS..=FULL_GIT_SHA256_CHARS).contains(&value.len())
        && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn sha_matches(full: &str, expected: &str) -> bool {
    if !is_full_sha(full) || !is_valid_sha_prefix(expected) {
        return false;
    }
    let full_lower = full.to_ascii_lowercase();
    let expected_lower = expected.to_ascii_lowercase();
    if is_full_sha(&expected_lower) {
        full_lower == expected_lower
    } else {
        full_lower.starts_with(&expected_lower)
    }
}

fn resolve_contained_receipt_paths(
    receipts_root: &Path,
    receipt_str: &str,
) -> Result<(PathBuf, PathBuf), DispatchLedgerError> {
    if !is_safe_absolute_path(receipt_str) {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let receipt_path = PathBuf::from(receipt_str);
    verify_parent_no_reparse(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !regular_exists_no_follow(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let canonical_receipt = std::fs::canonicalize(&receipt_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !canonical_receipt.starts_with(receipts_root) || canonical_receipt == receipts_root {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    let mut sidecar_os = receipt_path.as_os_str().to_os_string();
    sidecar_os.push(GATE_SIDECAR_SUFFIX);
    let sidecar_path = PathBuf::from(sidecar_os);
    verify_parent_no_reparse(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !regular_exists_no_follow(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?
    {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }
    let canonical_sidecar = std::fs::canonicalize(&sidecar_path)
        .map_err(|_| DispatchLedgerError::InvalidInput("gate_receipt_invalid"))?;
    if !canonical_sidecar.starts_with(receipts_root) || canonical_sidecar == receipts_root {
        return Err(DispatchLedgerError::InvalidInput("gate_receipt_invalid"));
    }

    Ok((receipt_path, sidecar_path))
}
