#![forbid(unsafe_code)]

use super::model::{
    MAIN_ORCHESTRATOR_PROVIDER, MAX_ID_LEN, MAX_MESSAGE_METADATA_BYTES, MAX_MODEL_LEN,
    MAX_OUTPUT_KIND_LEN, MAX_PROJECT_ID_LEN, MAX_TITLE_LEN, StoreError, VALID_MESSAGE_ROLES,
    WINDOWS_RESERVED_NAMES,
};
use crate::storage::nonce;
use chrono::DateTime;
use fw_core::json::{Limits, parse_strict};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io;

/// Normalize a saved effort against the canonical levels. Blank means the default.
pub(super) fn normalize_effort(raw: Option<&str>) -> Result<Option<String>, StoreError> {
    let level = raw.map(|raw| raw.trim().to_ascii_lowercase()).filter(|level| !level.is_empty());
    match level {
        Some(level) if !crate::provider_ingest::CANONICAL_EFFORT_LEVELS.contains(&level.as_str()) => {
            Err(StoreError::InvalidInput("invalid_effort".into()))
        }
        level => Ok(level),
    }
}

/// Validate a path-safe record identifier.
///
/// IDs must be 1..=[`MAX_ID_LEN`] ASCII characters, start with an alphanumeric
/// character, contain only `[A-Za-z0-9_-]`, and never match a Windows reserved
/// device name. No separators, dots, colons, or control characters are permitted.
pub fn validate_id(id: &str) -> Result<(), StoreError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(StoreError::InvalidInput(
            "id must be 1..=64 ASCII characters".into(),
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(StoreError::InvalidInput(
            "id must start with an ASCII alphanumeric character".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "id may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| id.eq_ignore_ascii_case(reserved))
    {
        return Err(StoreError::InvalidInput(
            "id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Validate a message role against [`VALID_MESSAGE_ROLES`].
pub fn validate_role(role: &str) -> Result<(), StoreError> {
    if VALID_MESSAGE_ROLES.contains(&role) {
        Ok(())
    } else {
        Err(StoreError::InvalidInput(
            "role must be one of: user, assistant, system, delegate".into(),
        ))
    }
}

/// Validate an optional message finish reason (non-empty safe ASCII token, <= 64 chars).
pub fn validate_finish_reason(reason: &str) -> Result<(), StoreError> {
    if reason.is_empty() || reason.len() > 64 {
        return Err(StoreError::InvalidInput(
            "finish_reason must be 1..=64 characters".into(),
        ));
    }
    if !reason
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_-.:/".contains(&b))
    {
        return Err(StoreError::InvalidInput(
            "finish_reason contains unsupported characters".into(),
        ));
    }
    Ok(())
}

/// Validate a model identifier (non-empty, safe printable ASCII, no leading `-`).
pub fn validate_model(model: &str) -> Result<(), StoreError> {
    if model.is_empty() || model.len() > MAX_MODEL_LEN {
        return Err(StoreError::InvalidInput(
            "model must be 1..=128 characters".into(),
        ));
    }
    if model.starts_with('-') {
        return Err(StoreError::InvalidInput(
            "model must not start with '-'".into(),
        ));
    }
    if !model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"._:/@-".contains(&b))
    {
        return Err(StoreError::InvalidInput(
            "model contains unsupported characters".into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_title(title: &str) -> Result<String, StoreError> {
    let trimmed = title.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_TITLE_LEN {
        return Err(StoreError::InvalidInput(
            "title must be 1..=256 bytes after trimming".into(),
        ));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(StoreError::InvalidInput(
            "title must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate a project identifier for per-project threads.
///
/// Project IDs must be 1..=[`MAX_PROJECT_ID_LEN`] ASCII characters from `[a-zA-Z0-9._-]`,
/// must not be `.` or contain `..` (preventing path traversal), and must not match a
/// Windows reserved device name. Slashes and whitespace are rejected by the charset.
pub fn validate_project_id(project_id: &str) -> Result<(), StoreError> {
    if project_id.is_empty() || project_id.len() > MAX_PROJECT_ID_LEN {
        return Err(StoreError::InvalidInput(
            "project_id must be 1..=64 ASCII characters".into(),
        ));
    }
    if !project_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "project_id may only contain ASCII letters, digits, '.', '_' and '-'".into(),
        ));
    }
    if project_id == "." || project_id.contains("..") {
        return Err(StoreError::InvalidInput(
            "project_id must not be '.' or contain '..'".into(),
        ));
    }
    let stem = project_id.split('.').next().unwrap_or(project_id);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return Err(StoreError::InvalidInput(
            "project_id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Deterministically map a validated `project_id` to its single canonical output thread ID.
///
/// Clean `[A-Za-z0-9_-]` IDs up to 59 bytes map to `proj_<project_id>`. IDs containing `.`
/// or exceeding 59 bytes map to `proj_<sanitized_prefix>_<12-hex-sha256>` so the result
/// always satisfies [`validate_id`] (`<= 64` bytes, no dots) without collisions.
pub fn canonical_project_thread_id(project_id: &str) -> Result<String, StoreError> {
    validate_project_id(project_id)?;
    const PREFIX: &str = "proj_";
    let clean_charset = project_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let id = if clean_charset && PREFIX.len() + project_id.len() <= MAX_ID_LEN {
        format!("{PREFIX}{project_id}")
    } else {
        let mut sanitized = String::with_capacity(project_id.len().min(46));
        for ch in project_id.chars().take(46) {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                sanitized.push(ch);
            } else {
                sanitized.push('_');
            }
        }
        let digest = Sha256::digest(project_id.as_bytes());
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut suffix = String::with_capacity(12);
        for byte in &digest[..6] {
            suffix.push(HEX[(byte >> 4) as usize] as char);
            suffix.push(HEX[(byte & 0x0f) as usize] as char);
        }
        format!("{PREFIX}{sanitized}_{suffix}")
    };
    validate_id(&id)?;
    Ok(id)
}

/// Validate a project output kind token (`1..=64` ASCII `[A-Za-z0-9_-]`).
pub fn validate_output_kind(kind: &str) -> Result<(), StoreError> {
    if kind.is_empty() || kind.len() > MAX_OUTPUT_KIND_LEN {
        return Err(StoreError::InvalidInput(
            "kind must be 1..=64 ASCII characters".into(),
        ));
    }
    if !kind
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "kind may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_message_metadata(metadata: &serde_json::Value) -> Result<(), StoreError> {
    let bytes = serde_json::to_vec(metadata).map_err(io::Error::other)?;
    if bytes.len() > MAX_MESSAGE_METADATA_BYTES {
        return Err(StoreError::InvalidInput(
            "metadata exceeds maximum size of 16384 bytes".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_thread_role(role: &str) -> Result<(), StoreError> {
    if role.is_empty() || role.len() > MAX_ID_LEN {
        return Err(StoreError::InvalidInput(
            "thread role must be 1..=64 ASCII characters".into(),
        ));
    }
    if !role
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(StoreError::InvalidInput(
            "thread role may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_provider_name(provider: &str) -> Result<String, StoreError> {
    let normalized = provider.trim().to_ascii_lowercase();
    if matches!(
        normalized.as_str(),
        "claude" | "codex" | "agy" | "bonsai" | "freehand"
    ) {
        Ok(normalized)
    } else {
        Err(StoreError::InvalidInput(
            "provider must be one of: claude, codex, agy, bonsai, freehand".into(),
        ))
    }
}

pub(super) fn validate_thread_provider_name(provider: &str) -> Result<String, StoreError> {
    let normalized = provider.trim().to_ascii_lowercase();
    if normalized == MAIN_ORCHESTRATOR_PROVIDER || normalized == "auto" {
        Ok(normalized)
    } else {
        validate_provider_name(provider)
    }
}

pub(super) fn validate_worktree(worktree: Option<String>) -> Result<Option<String>, StoreError> {
    match worktree {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(StoreError::InvalidInput(
                    "worktree must not be empty when provided".into(),
                ));
            }
            if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(StoreError::InvalidInput(
                    "worktree must not contain control characters".into(),
                ));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

pub(super) fn validate_timestamp(ts: &str) -> Result<(), StoreError> {
    DateTime::parse_from_rfc3339(ts)
        .map(|_| ())
        .map_err(|_| StoreError::Corrupt("invalid RFC 3339 timestamp".into()))
}

pub(crate) fn generate_id(prefix: &str) -> Result<String, StoreError> {
    let hex = nonce()?;
    Ok(format!("{prefix}_{}", &hex[..24]))
}

pub(super) fn parse_strict_record<T: for<'de> Deserialize<'de>>(
    bytes: &[u8],
    max_bytes: usize,
) -> Result<T, StoreError> {
    let limits = Limits {
        max_bytes,
        ..Limits::default()
    };
    let value = parse_strict(bytes, limits).map_err(|e| StoreError::Corrupt(e.to_string()))?;
    serde_json::from_value(value).map_err(|e| StoreError::Corrupt(e.to_string()))
}
