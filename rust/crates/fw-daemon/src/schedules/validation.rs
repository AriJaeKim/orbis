//! Input validation and normalization for schedule writes.

use super::preview::parse_preview_timezone;
use super::*;

pub(super) fn validate_short_label(
    label: &str,
    field: &str,
    max_len: usize,
) -> Result<String, ScheduleError> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(ScheduleError::InvalidInput(format!(
            "{field} must be 1..={max_len} chars"
        )));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ScheduleError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_optional_id(
    value: Option<String>,
    field: &str,
) -> Result<Option<String>, ScheduleError> {
    match value {
        None => Ok(None),
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            if trimmed.len() > 128
                || !trimmed
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
            {
                return Err(ScheduleError::InvalidInput(format!("invalid {field}")));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

pub(super) fn validate_prompt(raw: &str) -> Result<String, ScheduleError> {
    let prompt = raw.trim();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(ScheduleError::InvalidInput(format!(
            "prompt must be 1..={MAX_PROMPT_BYTES} bytes"
        )));
    }
    Ok(prompt.to_owned())
}

/// `active` and `paused` are the only statuses a caller may set; `completed`
/// is reached only by exhausting `max_iterations`.
pub(super) fn validate_requested_status(status: &ScheduleStatus) -> Result<(), ScheduleError> {
    match status {
        ScheduleStatus::Active | ScheduleStatus::Paused => Ok(()),
        ScheduleStatus::Completed => Err(ScheduleError::InvalidInput(
            "status must be active or paused".into(),
        )),
    }
}

/// Validate a display-only time zone and return its canonical label. An absent
/// or blank value means no stored time zone.
pub(super) fn validate_display_timezone(
    raw: Option<&str>,
) -> Result<Option<String>, ScheduleError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => parse_preview_timezone(value).map(|(_, label)| Some(label)),
    }
}

/// Validate an optional per-schedule `reasoning_effort` value against
/// [`VALID_REASONING_EFFORTS`] (`low`, `medium`, `high`, `xhigh`, `max`).
///
/// Trims and lowercases ASCII input; `None` or an empty/blank string normalizes to `None`.
pub fn validate_reasoning_effort(raw: Option<String>) -> Result<Option<String>, ScheduleError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            let normalized = trimmed.to_ascii_lowercase();
            if VALID_REASONING_EFFORTS.contains(&normalized.as_str()) {
                Ok(Some(normalized))
            } else {
                Err(ScheduleError::InvalidInput(format!(
                    "reasoning_effort must be one of: {}",
                    VALID_REASONING_EFFORTS.join(", ")
                )))
            }
        }
    }
}

pub(super) fn validate_core_id(id: Option<&str>) -> Result<(), ScheduleError> {
    if id.is_some_and(|v| v != "review" && !crate::cores::valid_slug(v)) {
        return Err(ScheduleError::InvalidInput("invalid core id".into()));
    }
    Ok(())
}
