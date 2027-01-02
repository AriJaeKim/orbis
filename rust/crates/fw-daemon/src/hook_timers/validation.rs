use super::*;

/// Validate a hook timer ID (`ht-` followed by hex digits or safe identifier chars).
pub fn validate_hook_timer_id(id: &str) -> Result<(), HookTimerError> {
    if id.is_empty()
        || id.len() > MAX_HOOK_TIMER_NAME_LEN
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(HookTimerError::InvalidInput("invalid hook timer id".into()));
    }
    Ok(())
}

pub(super) fn validate_label(raw: &str, field: &str, max_len: usize) -> Result<String, HookTimerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(HookTimerError::InvalidInput(format!(
            "{field} must be 1..={max_len} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_optional_description(raw: Option<String>) -> Result<Option<String>, HookTimerError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            validate_label(trimmed, "description", MAX_HOOK_TIMER_DESCRIPTION_LEN).map(Some)
        }
    }
}

pub(super) fn is_forbidden_hook_script(path: &Path) -> bool {
    is_forbidden_shell_script(path)
        || normalized_win32_file_name(path)
            .and_then(|name| Path::new(name).extension())
            .and_then(OsStr::to_str)
            .is_some_and(|ext| {
                let lower = ext.to_ascii_lowercase();
                FORBIDDEN_SCRIPT_EXTENSIONS.contains(&lower.as_str())
            })
}

pub(super) fn is_forbidden_shell_program(path: &Path) -> bool {
    normalized_win32_file_name(path)
        .and_then(|name| Path::new(name).file_stem())
        .and_then(OsStr::to_str)
        .is_some_and(|stem| {
            let lower = stem.to_ascii_lowercase();
            FORBIDDEN_SHELL_STEMS.contains(&lower.as_str())
        })
}

fn has_parent_dir_component(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// Validate a hook timer `command` for shell-free `Command::new` safety.
///
/// Accepts either:
/// - a bare executable name (`[A-Za-z0-9._-]+`, no separators, not a shell interpreter or `.cmd`/`.bat`), or
/// - an absolute path to an existing regular file with no `..` components, no symlink/reparse
///   traversal, not a shell interpreter, and not a `.cmd`/`.bat` batch script.
pub fn validate_command(raw: &str) -> Result<String, HookTimerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_HOOK_TIMER_COMMAND_LEN {
        return Err(HookTimerError::InvalidInput(format!(
            "command must be 1..={MAX_HOOK_TIMER_COMMAND_LEN} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(
            "command must not contain control characters".into(),
        ));
    }

    let path = Path::new(trimmed);
    if has_invalid_win32_path_component(Path::new(raw)) || has_invalid_win32_path_component(path) {
        return Err(HookTimerError::InvalidInput(
            "command path components must not end in '.' or ' ' or contain ':' stream specifiers"
                .into(),
        ));
    }
    if has_parent_dir_component(path) {
        return Err(HookTimerError::InvalidInput(
            "command must not contain parent directory traversal ('..')".into(),
        ));
    }
    if is_forbidden_hook_script(path) {
        return Err(HookTimerError::InvalidInput(
            "shell and script files (.cmd/.bat/.com/.ps1/.vbs/.wsf/.sh/.bash) are forbidden for shell-free safety"
                .into(),
        ));
    }

    let file_name = path
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| HookTimerError::InvalidInput("command must name an executable".into()))?;
    if is_forbidden_shell_program(path) {
        return Err(HookTimerError::InvalidInput(format!(
            "shell interpreter '{file_name}' is forbidden; configure the target executable directly"
        )));
    }

    let is_bare = !trimmed.contains('/') && !trimmed.contains('\\') && !path.is_absolute();
    if is_bare {
        if trimmed == "." || trimmed == ".." || trimmed.contains("..") {
            return Err(HookTimerError::InvalidInput(
                "invalid bare command name".into(),
            ));
        }
        if !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(HookTimerError::InvalidInput(
                "bare command name may only contain ASCII letters, digits, '.', '_', and '-'".into(),
            ));
        }
        return Ok(trimmed.to_owned());
    }

    if !path.is_absolute() {
        return Err(HookTimerError::InvalidInput(
            "relative command paths are not allowed; use a bare executable name or an absolute path"
                .into(),
        ));
    }

    verify_file_no_reparse(path).map_err(|err| {
        HookTimerError::InvalidInput(format!(
            "command path is not a valid non-redirected regular file: {err}"
        ))
    })?;

    Ok(trimmed.to_owned())
}

pub(crate) fn validate_args(args: Vec<String>) -> Result<Vec<String>, HookTimerError> {
    if args.len() > MAX_HOOK_TIMER_ARGS {
        return Err(HookTimerError::InvalidInput(format!(
            "args count must be <= {MAX_HOOK_TIMER_ARGS}"
        )));
    }
    for (idx, arg) in args.iter().enumerate() {
        if arg.len() > MAX_HOOK_TIMER_ARG_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "args[{idx}] exceeds {MAX_HOOK_TIMER_ARG_LEN} bytes"
            )));
        }
        if arg.bytes().any(|b| b == 0) {
            return Err(HookTimerError::InvalidInput(format!(
                "args[{idx}] must not contain NUL bytes"
            )));
        }
    }
    Ok(args)
}

pub(crate) fn validate_working_dir(raw: Option<String>) -> Result<Option<String>, HookTimerError> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > MAX_HOOK_TIMER_WORKDIR_LEN {
        return Err(HookTimerError::InvalidInput(format!(
            "working_dir exceeds {MAX_HOOK_TIMER_WORKDIR_LEN} bytes"
        )));
    }
    if trimmed
        .bytes()
        .any(|b| b < ASCII_CONTROL_LIMIT || b == ASCII_DEL)
    {
        return Err(HookTimerError::InvalidInput(
            "working_dir must not contain control characters".into(),
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(HookTimerError::InvalidInput(
            "working_dir must be an absolute path".into(),
        ));
    }
    if has_parent_dir_component(path) {
        return Err(HookTimerError::InvalidInput(
            "working_dir must not contain parent directory traversal ('..')".into(),
        ));
    }
    verify_dir_no_reparse(path).map_err(|err| {
        HookTimerError::InvalidInput(format!(
            "working_dir failed symlink/reparse check: {err}"
        ))
    })?;
    let meta = fs::symlink_metadata(path).map_err(|err| {
        HookTimerError::InvalidInput(format!("working_dir does not exist or is unreadable: {err}"))
    })?;
    if !meta.is_dir() {
        return Err(HookTimerError::InvalidInput(
            "working_dir must be an existing directory".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

pub(super) fn validate_env(env: &BTreeMap<String, String>) -> Result<(), HookTimerError> {
    if env.len() > MAX_HOOK_TIMER_ENV_VARS {
        return Err(HookTimerError::InvalidInput(format!(
            "env may contain at most {MAX_HOOK_TIMER_ENV_VARS} entries"
        )));
    }
    for (key, value) in env {
        if key.is_empty() || key.len() > MAX_HOOK_TIMER_ENV_KEY_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "env key must be 1..={MAX_HOOK_TIMER_ENV_KEY_LEN} chars"
            )));
        }
        let first = key.as_bytes()[0];
        if !(first.is_ascii_alphabetic() || first == b'_')
            || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(HookTimerError::InvalidInput(format!(
                "invalid env key '{key}'"
            )));
        }
        let upper = key.to_ascii_uppercase();
        if FORBIDDEN_ENV_KEYS.contains(&upper.as_str()) {
            return Err(HookTimerError::InvalidInput(format!(
                "env key '{key}' is forbidden"
            )));
        }
        if fw_core::secrets::is_forbidden_secret_field(key) {
            return Err(HookTimerError::InvalidInput(format!(
                "env key '{key}' is a forbidden credential field"
            )));
        }
        if value.len() > MAX_HOOK_TIMER_ENV_VAL_LEN {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' exceeds {MAX_HOOK_TIMER_ENV_VAL_LEN} bytes"
            )));
        }
        if value.bytes().any(|b| b == 0) {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' must not contain NUL bytes"
            )));
        }
        if fw_core::secrets::looks_like_raw_secret(value, false)
            || fw_core::secrets::has_url_credentials(value)
        {
            return Err(HookTimerError::InvalidInput(format!(
                "env value for '{key}' must not contain raw secrets or URL credentials"
            )));
        }
    }
    Ok(())
}

pub(super) fn build_hook_child_env(
    record_env: &BTreeMap<String, String>,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    let mut out = Vec::with_capacity(BASELINE_ENV_VARS.len() + record_env.len());
    for key in BASELINE_ENV_VARS {
        if let Some(val) = lookup(key) {
            out.push((OsString::from(key), val));
        }
    }
    for (k, v) in record_env {
        out.push((OsString::from(k), OsString::from(v)));
    }
    out
}

pub(crate) fn validate_timeout_ms(timeout_ms: u64) -> Result<u64, HookTimerError> {
    if !(MIN_HOOK_TIMER_TIMEOUT_MS..=MAX_HOOK_TIMER_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(HookTimerError::InvalidInput(format!(
            "timeout_ms must be between {MIN_HOOK_TIMER_TIMEOUT_MS} and {MAX_HOOK_TIMER_TIMEOUT_MS}"
        )));
    }
    Ok(timeout_ms)
}

pub(super) fn validate_requested_status(status: HookTimerStatus) -> Result<(), HookTimerError> {
    match status {
        HookTimerStatus::Active | HookTimerStatus::Paused => Ok(()),
        HookTimerStatus::Completed => Err(HookTimerError::InvalidInput(
            "status must be active or paused".into(),
        )),
    }
}

pub(super) fn compute_next_run_ms(cadence: &HookTimerCadence, after_ms: i64) -> Result<i64, HookTimerError> {
    match cadence {
        HookTimerCadence::Interval { interval_secs }
        | HookTimerCadence::Once {
            delay_secs: interval_secs,
        } => {
            if !(MIN_HOOK_TIMER_INTERVAL_SECS..=MAX_HOOK_TIMER_INTERVAL_SECS)
                .contains(interval_secs)
            {
                return Err(HookTimerError::InvalidInput(format!(
                    "interval/delay must be between {MIN_HOOK_TIMER_INTERVAL_SECS} and {MAX_HOOK_TIMER_INTERVAL_SECS} seconds"
                )));
            }
            let delta_ms = i64::try_from(*interval_secs)
                .ok()
                .and_then(|s| s.checked_mul(MILLIS_PER_SECOND))
                .ok_or_else(|| HookTimerError::InvalidInput("interval overflow".into()))?;
            after_ms
                .checked_add(delta_ms)
                .ok_or_else(|| HookTimerError::InvalidInput("timestamp overflow".into()))
        }
        HookTimerCadence::Cron { expression } => {
            if expression.len() > MAX_CRON_EXPR_LEN {
                return Err(HookTimerError::InvalidInput(format!(
                    "cron expression exceeds {MAX_CRON_EXPR_LEN} bytes"
                )));
            }
            let parsed = ParsedCron::parse(expression)
                .map_err(|e| HookTimerError::InvalidInput(e.to_string()))?;
            parsed
                .next_after_ms(after_ms)
                .map_err(|e| HookTimerError::InvalidInput(e.to_string()))
        }
    }
}

/// Redact secrets line-by-line and bound the result to `max_bytes` on a UTF-8 boundary.
pub fn redact_and_bound_text(raw: &str, max_bytes: usize) -> (String, bool) {
    let mut redacted = String::with_capacity(raw.len().min(max_bytes));
    for (idx, line) in raw.split('\n').enumerate() {
        if idx > 0 {
            redacted.push('\n');
        }
        let cleaned = line.trim_end_matches('\r');
        redacted.push_str(&redact_stream_line(cleaned));
    }
    if redacted.len() <= max_bytes {
        (redacted, false)
    } else {
        (truncate_utf8_str(&redacted, max_bytes).to_owned(), true)
    }
}

/// Redact secrets, replace control characters, and bound a single-line error summary.
pub fn sanitize_error_summary(raw: &str) -> String {
    let single_line: String = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let redacted = redact_stream_line(single_line.trim());
    truncate_utf8_str(&redacted, MAX_HOOK_TIMER_ERROR_SUMMARY_BYTES)
        .trim_end()
        .to_owned()
}
