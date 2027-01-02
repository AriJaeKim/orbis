//! Input validation and ID allocation helpers for feature requests.
#![forbid(unsafe_code)]

use super::*;

/// Validate a path/URL-safe feature request ID (`1..=64` ASCII `[A-Za-z0-9_-]`,
/// starting with ASCII alphanumeric, never a Windows reserved device name).
pub fn validate_id(id: &str) -> Result<(), FeatureRequestError> {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(FeatureRequestError::InvalidInput(
            "id must be 1..=64 ASCII characters".into(),
        ));
    }
    let bytes = id.as_bytes();
    if !bytes[0].is_ascii_alphanumeric() {
        return Err(FeatureRequestError::InvalidInput(
            "id must start with an ASCII alphanumeric character".into(),
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(FeatureRequestError::InvalidInput(
            "id may only contain ASCII letters, digits, '_' and '-'".into(),
        ));
    }
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| id.eq_ignore_ascii_case(reserved))
    {
        return Err(FeatureRequestError::InvalidInput(
            "id must not be a reserved device name".into(),
        ));
    }
    Ok(())
}

/// Validate and trim a `project_id` (`1..=128` bytes, no control characters).
pub fn validate_project_id(raw: &str) -> Result<String, FeatureRequestError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROJECT_ID_LEN {
        return Err(FeatureRequestError::InvalidInput(format!(
            "project_id must be 1..={MAX_PROJECT_ID_LEN} bytes after trimming"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FeatureRequestError::InvalidInput(
            "project_id must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Validate and trim a `prompt` (`1..=8192` bytes, no control characters other
/// than `\t`, `\n`, and `\r`).
pub fn validate_prompt(raw: &str) -> Result<String, FeatureRequestError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_PROMPT_BYTES {
        return Err(FeatureRequestError::InvalidInput(format!(
            "prompt must be 1..={MAX_PROMPT_BYTES} bytes after trimming"
        )));
    }
    if trimmed
        .chars()
        .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r'))
    {
        return Err(FeatureRequestError::InvalidInput(
            "prompt must not contain control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_optional_label(
    raw: Option<&str>,
    field: &str,
    max_len: usize,
) -> Result<Option<String>, FeatureRequestError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > max_len {
        return Err(FeatureRequestError::InvalidInput(format!(
            "{field} must be 1..={max_len} bytes after trimming"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FeatureRequestError::InvalidInput(format!(
            "{field} must not contain control characters"
        )));
    }
    Ok(Some(trimmed.to_owned()))
}

pub(super) fn validate_depends_on(
    self_id: Option<&str>,
    deps: &[String],
) -> Result<Vec<String>, FeatureRequestError> {
    if deps.len() > MAX_DEPENDS_ON {
        return Err(FeatureRequestError::InvalidInput(format!(
            "depends_on may contain at most {MAX_DEPENDS_ON} ids"
        )));
    }
    let mut normalized = Vec::with_capacity(deps.len());
    let mut seen = HashSet::with_capacity(deps.len());
    for dep in deps {
        validate_id(dep)?;
        if self_id.is_some_and(|sid| sid == dep) {
            return Err(FeatureRequestError::InvalidInput(
                "feature request cannot depend on itself".into(),
            ));
        }
        if seen.insert(dep.as_str()) {
            normalized.push(dep.clone());
        }
    }
    Ok(normalized)
}

pub(super) fn check_dag_acyclic(items: &[FeatureRequestRecord]) -> Result<(), FeatureRequestError> {
    use std::collections::HashMap;
    let map: HashMap<&str, &[String]> = items
        .iter()
        .map(|it| (it.id.as_str(), it.depends_on.as_slice()))
        .collect();
    // 0 = unvisited, 1 = visiting, 2 = visited
    let mut state: HashMap<&str, u8> = HashMap::with_capacity(items.len());
    fn dfs<'a>(
        node: &'a str,
        map: &HashMap<&'a str, &'a [String]>,
        state: &mut HashMap<&'a str, u8>,
    ) -> Result<(), FeatureRequestError> {
        state.insert(node, 1);
        if let Some(deps) = map.get(node) {
            for dep in *deps {
                match state.get(dep.as_str()).copied().unwrap_or(0) {
                    1 => {
                        return Err(FeatureRequestError::InvalidInput(
                            "dependency cycle detected".into(),
                        ));
                    }
                    0 if map.contains_key(dep.as_str()) => {
                        dfs(dep.as_str(), map, state)?;
                    }
                    _ => {}
                }
            }
        }
        state.insert(node, 2);
        Ok(())
    }
    for item in items {
        if state.get(item.id.as_str()).copied().unwrap_or(0) == 0 {
            dfs(item.id.as_str(), &map, &mut state)?;
        }
    }
    Ok(())
}

pub(super) fn validate_record(record: &FeatureRequestRecord) -> Result<(), FeatureRequestError> {
    validate_id(&record.id)?;
    let _ = validate_project_id(&record.project_id)?;
    let _ = validate_prompt(&record.prompt)?;
    let _ = validate_optional_label(record.source.as_deref(), "source", MAX_SOURCE_LEN)?;
    let _ = validate_optional_label(
        record.target_thread_id.as_deref(),
        "target_thread_id",
        MAX_THREAD_ID_LEN,
    )?;
    let _ = validate_depends_on(Some(&record.id), &record.depends_on)?;
    Ok(())
}

pub(super) fn generate_id(existing: &[FeatureRequestRecord]) -> Result<String, FeatureRequestError> {
    for _ in 0..16 {
        let hex = nonce()
            .map_err(|e| FeatureRequestError::StoreUnavailable(format!("id entropy failed: {e}")))?;
        let candidate = format!("fr_{}", &hex[..24]);
        if !existing.iter().any(|item| item.id == candidate) {
            return Ok(candidate);
        }
    }
    Err(FeatureRequestError::StoreUnavailable(
        "unable to allocate unique feature request id".into(),
    ))
}
