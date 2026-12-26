//! Dispatch row validation, normalization and redaction.

use super::{
    DispatchLedgerError, DispatchRow, MAX_HEAD_SHA_CHARS, MAX_ID_CHARS, MAX_NEXT_CHECK_CHARS,
    MAX_OWNER_CHARS, MAX_PR_NUMBER, MAX_PROFILE_NAME_CHARS, MAX_REPO_SEGMENT_CHARS, MAX_TASK_CHARS,
    MAX_THREAD_ID_CHARS, MIN_HEAD_SHA_CHARS,
};
use crate::ports::redaction::redact_text;
use chrono::{DateTime, Utc};

pub(super) fn has_control_char(s: &str) -> bool {
    s.bytes().any(|b| b < 0x20 || b == 0x7F)
}

/// Validate a dispatch row `id`: `[A-Za-z0-9][A-Za-z0-9._:-]{0,63}`.
#[must_use]
pub fn validate_dispatch_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_ID_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

/// Validate a dispatch row `owner`: `[A-Za-z0-9][A-Za-z0-9._-]{0,31}`.
#[must_use]
pub fn validate_owner(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_OWNER_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a `repo` slug: `[A-Za-z0-9][A-Za-z0-9._-]{0,99}(/[A-Za-z0-9._-]{1,100})?`.
#[must_use]
pub fn validate_repo(value: &str) -> bool {
    if value.is_empty() {
        return false;
    }
    let mut parts = value.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    let second = parts.next();
    if parts.next().is_some() {
        return false;
    }
    let fb = first.as_bytes();
    if !(1..=MAX_REPO_SEGMENT_CHARS).contains(&fb.len())
        || !fb[0].is_ascii_alphanumeric()
        || !fb[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    if let Some(seg) = second {
        let sb = seg.as_bytes();
        if !(1..=MAX_REPO_SEGMENT_CHARS).contains(&sb.len())
            || !sb
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return false;
        }
    }
    true
}

/// Validate and normalize a git commit `head_sha` (`[0-9a-f]{7,64}`, lowercased).
pub fn normalize_head_sha(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    if (MIN_HEAD_SHA_CHARS..=MAX_HEAD_SHA_CHARS).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
    {
        Some(lower)
    } else {
        None
    }
}

/// Validate a `thread_id`: `[A-Za-z0-9][A-Za-z0-9._:/-]*`, trimmed, <= 128 chars.
#[must_use]
pub fn validate_thread_id(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_THREAD_ID_CHARS
        || has_control_char(trimmed)
    {
        return false;
    }
    let bytes = trimmed.as_bytes();
    bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'/' | b'-'))
}

/// Validate a dispatch row `dod_profile` reference: `[A-Za-z0-9][A-Za-z0-9._-]{0,63}`.
#[must_use]
pub fn validate_dispatch_profile_ref(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=MAX_PROFILE_NAME_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_alphanumeric()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Validate a DoD profile definition name (`dod_profiles.py`): `[a-z][a-z0-9_-]*`.
#[must_use]
pub fn validate_dod_profile_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=MAX_PROFILE_NAME_CHARS).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

pub(super) fn validate_pr(pr: u64) -> bool {
    (1..=MAX_PR_NUMBER).contains(&pr)
}

pub(super) fn validate_timestamp(value: &str) -> bool {
    !value.is_empty() && !has_control_char(value) && DateTime::parse_from_rfc3339(value).is_ok()
}

pub(super) fn format_utc_iso(now: DateTime<Utc>) -> String {
    now.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

pub(super) fn clean_and_redact_text(
    raw: &str,
    max_chars: usize,
    allow_empty: bool,
    err_code: &'static str,
) -> Result<Option<String>, DispatchLedgerError> {
    let trimmed = raw.trim();
    if has_control_char(trimmed) {
        return Err(DispatchLedgerError::InvalidInput(err_code));
    }
    if trimmed.is_empty() {
        return if allow_empty {
            Ok(None)
        } else {
            Err(DispatchLedgerError::InvalidInput(err_code))
        };
    }
    if trimmed.chars().count() > max_chars {
        return Err(DispatchLedgerError::InvalidInput(err_code));
    }
    let redacted = redact_text(trimmed);
    let clean = redacted.trim();
    if clean.chars().count() <= max_chars {
        Ok(Some(clean.to_owned()))
    } else {
        Ok(Some(clean.chars().take(max_chars).collect()))
    }
}

pub(super) fn validate_row(
    key: &str,
    row: &DispatchRow,
) -> Result<DispatchRow, DispatchLedgerError> {
    if row.id != key || !validate_dispatch_id(&row.id) {
        return Err(DispatchLedgerError::InvalidInput("invalid_id"));
    }
    if !validate_owner(&row.owner) {
        return Err(DispatchLedgerError::InvalidInput("invalid_owner"));
    }
    let task = clean_and_redact_text(&row.task, MAX_TASK_CHARS, false, "invalid_task")?
        .ok_or(DispatchLedgerError::InvalidInput("invalid_task"))?;
    let repo = match row.repo.as_deref() {
        None | Some("") => None,
        Some(r) if validate_repo(r) => Some(r.to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_repo")),
    };
    let pr = match row.pr {
        None => None,
        Some(n) if validate_pr(n) => Some(n),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_pr")),
    };
    let head_sha = match row.head_sha.as_deref() {
        None | Some("") => None,
        Some(sha) => Some(
            normalize_head_sha(sha).ok_or(DispatchLedgerError::InvalidInput("invalid_head_sha"))?,
        ),
    };
    let next_check = match row.next_check.as_deref() {
        None | Some("") => None,
        Some(s) => clean_and_redact_text(s, MAX_NEXT_CHECK_CHARS, true, "invalid_next_check")?,
    };
    let thread_id = match row.thread_id.as_deref() {
        None | Some("") => None,
        Some(t) if validate_thread_id(t) => Some(t.trim().to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_thread_id")),
    };
    let dod_profile = match row.dod_profile.as_deref() {
        None | Some("") => None,
        Some(p) if validate_dispatch_profile_ref(p) => Some(p.to_owned()),
        Some(_) => return Err(DispatchLedgerError::InvalidInput("invalid_dod_profile")),
    };
    if !validate_timestamp(&row.created_at) || !validate_timestamp(&row.updated_at) {
        return Err(DispatchLedgerError::InvalidInput("invalid_timestamp"));
    }
    Ok(DispatchRow {
        id: row.id.clone(),
        owner: row.owner.clone(),
        task,
        repo,
        pr,
        head_sha,
        state: row.state,
        next_check,
        thread_id,
        dod_profile,
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
    })
}
