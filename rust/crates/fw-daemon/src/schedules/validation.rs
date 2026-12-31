//! Input validation and normalization for schedule writes.

use super::preview::parse_preview_timezone;
use super::*;

pub(super) fn schedule_target(req: &CreateScheduleRequest) -> Result<Option<String>, ScheduleError> {
    (req.route == RunRoute::Thread)
        .then(|| schedule_output::target(req.target_thread_id.clone().unwrap_or_default()))
        .transpose()
}

pub(super) fn validate_short_label(
    label: &str,
    field: &str,
    max_len: usize,
) -> Result<String, ScheduleError> {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(ScheduleError::invalid_input(format!(
            "{field} must be 1..={max_len} chars"
        )));
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ScheduleError::invalid_input(format!(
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
                return Err(ScheduleError::invalid_input(format!("invalid {field}")));
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

pub(super) fn validate_prompt(raw: &str) -> Result<String, ScheduleError> {
    let prompt = raw.trim();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return Err(ScheduleError::invalid_input(format!(
            "prompt must be 1..={MAX_PROMPT_BYTES} bytes"
        )));
    }
    Ok(prompt.to_owned())
}

/// `active` and `paused` are the only statuses a caller may set; `completed`
/// is reached only by exhausting `max_iterations`.
pub(super) fn validate_requested_status(status: &ScheduleStatus) -> Result<(), ScheduleError> {
    fw_contract::work::InitialScheduleStatus::try_from(status)
        .map(|_| ())
        .map_err(|message| ScheduleError::InvalidInput(message.into()))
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
                Err(ScheduleError::invalid_input(format!(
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

/// Why a stored route is inconsistent, or `None` when it is valid. This is the
/// invariant [`apply_routing`] enforces on writes, rechecked on load and at
/// dispatch so a hand-edited `schedules.json` fails closed.
fn routing_violation(
    route: RunRoute,
    execution_mode: ExecutionMode,
    core_id: Option<&str>,
    category: ScheduleCategory,
    target: Option<&str>,
    backlog_repo: Option<&str>,
) -> Option<&'static str> {
    match route {
        RunRoute::Thread => None,
        _ if core_id.is_some() || category == ScheduleCategory::ModelCalibration => {
            Some("route is not available for calibration or core schedules")
        }
        _ if explicit_target(target) => Some("route cannot carry target_thread_id"),
        RunRoute::WorkThread if execution_mode == ExecutionMode::Direct => {
            Some("route work_thread needs execution_mode console or delegate")
        }
        RunRoute::WorkThread => None,
        RunRoute::Backlog => match backlog_repo.map(crate::backlog::normalize_repo) {
            Some(Ok(_)) => None,
            _ => Some("route backlog requires a valid backlog_repo"),
        },
    }
}

impl ScheduleRecord {
    /// See [`routing_violation`].
    #[must_use]
    pub fn routing_violation(&self) -> Option<&'static str> {
        routing_violation(
            self.route,
            self.execution_mode,
            self.core_id.as_deref(),
            self.category,
            self.target_thread_id.as_deref(),
            self.backlog_repo.as_deref(),
        )
    }
}

impl DueScheduleRun {
    /// See [`routing_violation`].
    #[must_use]
    pub fn routing_violation(&self) -> Option<&'static str> {
        routing_violation(
            self.routing.route,
            self.execution_mode,
            self.core_id.as_deref(),
            self.category,
            self.target_thread_id.as_deref(),
            self.routing.backlog_repo.as_deref(),
        )
    }
}

/// Reject an explicit `target_thread_id` on routes that never use one. A blank
/// value counts as absent.
pub(super) fn explicit_target(raw: Option<&str>) -> bool {
    raw.is_some_and(|t| !t.trim().is_empty())
}

/// Apply a route patch, then check and normalize the record's routing.
///
/// `thread` keeps legacy `target_thread_id` behavior. `work_thread` and
/// `backlog` never carry a target, so neither can resolve to `main-console`.
/// `backlog` requires a repo that `/v1/backlog` would accept.
pub(super) fn apply_routing(
    record: &mut ScheduleRecord,
    route: Option<RunRoute>,
    backlog_repo: Option<String>,
    target_given: bool,
) -> Result<(), ScheduleError> {
    if let Some(route) = route {
        if route != record.route {
            record.legacy_target = false;
        }
        record.route = route;
    }
    if let Some(repo) = backlog_repo {
        record.backlog_repo = (!repo.trim().is_empty()).then_some(repo);
    }
    if !record.actions_mode.is_off()
        && record
            .backlog_repo
            .as_deref()
            .is_some_and(|repo| !fw_core::schedule_actions::valid_action_repo(repo))
    {
        return Err(ScheduleError::InvalidInput("invalid backlog_repo".into()));
    }
    if record.route != RunRoute::Backlog {
        record.backlog_repo = if record.actions_mode.is_off() {
            None
        } else {
            record
                .backlog_repo
                .as_deref()
                .map(crate::backlog::normalize_repo)
                .transpose()
                .map_err(|_| ScheduleError::InvalidInput("invalid backlog_repo".into()))?
        };
    }
    if !record.actions_mode.is_off()
        && record
            .backlog_repo
            .as_deref()
            .is_some_and(|repo| !fw_core::schedule_actions::valid_action_repo(repo))
    {
        return Err(ScheduleError::InvalidInput("invalid backlog_repo".into()));
    }
    let label = match record.route {
        RunRoute::Thread => {
            if record.execution_mode != ExecutionMode::Direct && record.target_thread_id.is_none() {
                record.target_thread_id = Some(crate::threads::MAIN_CONSOLE_THREAD_ID.into());
            }
            return Ok(());
        }
        RunRoute::WorkThread => "work_thread",
        RunRoute::Backlog => "backlog",
    };
    if target_given {
        return Err(ScheduleError::invalid_input(format!(
            "target_thread_id cannot be set when route is {label}"
        )));
    }
    if record.category == ScheduleCategory::ModelCalibration || record.core_id.is_some() {
        return Err(ScheduleError::invalid_input(format!(
            "route {label} is not available for calibration or core schedules"
        )));
    }
    record.target_thread_id = None;
    record.legacy_target = false;
    if record.route == RunRoute::WorkThread {
        if record.execution_mode == ExecutionMode::Direct {
            return Err(ScheduleError::InvalidInput(
                "route work_thread needs execution_mode console or delegate".into(),
            ));
        }
        return Ok(());
    }
    let repo = record
        .backlog_repo
        .as_deref()
        .ok_or_else(|| ScheduleError::InvalidInput("route backlog requires backlog_repo".into()))?;
    let repo = crate::backlog::normalize_repo(repo)
        .map_err(|_| ScheduleError::InvalidInput("invalid backlog_repo".into()))?;
    record.backlog_repo = Some(repo);
    Ok(())
}
