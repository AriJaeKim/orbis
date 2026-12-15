//! Model, thread-id, path, provider, and effort validators.

use super::*;

/// Returns `true` when `model` matches any entry in the forbidden model denylist
/// (case-insensitive, including provider-prefixed forms like `antigravity/gemini-4-carbon`).
#[must_use]
pub fn is_forbidden_model(model: &str) -> bool {
    let normalized = model.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    FORBIDDEN_MODELS.iter().any(|forbidden| {
        let f = forbidden.to_ascii_lowercase();
        normalized == f
            || normalized.ends_with(&format!("/{f}"))
            || normalized.ends_with(&format!(":{f}"))
            || normalized.contains(&f)
    })
}

/// Validates a `thread_id` for `GET /api/thread-output?id=<thread_id>`.
///
/// Accepts only ASCII alphanumeric characters plus `:`, `_`, `-`, `.` (length `1..=128`),
/// and strictly rejects `..`, `/`, `\`, `%`, whitespace, and all control characters.
#[must_use]
pub fn is_valid_thread_output_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_THREAD_ID_LEN {
        return false;
    }
    if id.contains("..") || id == "." {
        return false;
    }
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
}

pub(crate) fn has_parent_dir_component(path: &Path) -> bool {
    path.components()
        .any(|component| matches!(component, Component::ParentDir))
}

/// Validate a configured static web-host file path fail-closed: non-empty, no `..`,
/// no symlink/reparse point along any ancestor or the file itself, and regular file.
pub(crate) fn validate_regular_file_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty file path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_file_no_reparse(path)
}

/// Validate a configured web-host directory path fail-closed: non-empty, no `..`,
/// existing directory with no symlink/reparse point along any ancestor or target.
pub(crate) fn validate_dir_path(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(invalid("empty directory path"));
    }
    if has_parent_dir_component(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "parent traversal is forbidden",
        ));
    }
    verify_dir_no_reparse(path)?;
    let meta = fs::symlink_metadata(path)?;
    if is_reparse_or_symlink(&meta) {
        return Err(invalid("redirected directory"));
    }
    if !meta.is_dir() {
        return Err(invalid("expected directory"));
    }
    Ok(())
}

pub(super) fn valid_provider_name(provider: &str) -> bool {
    (1..=64).contains(&provider.len())
        && provider
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

pub(super) fn valid_effort(effort: &str) -> bool {
    matches!(effort, "auto" | "low" | "medium" | "high" | "xhigh" | "max")
}

pub(super) fn infer_provider_from_model(model: &str) -> Option<&'static str> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("qwen") {
        if lower.contains("iq2") || lower.contains("colab") {
            Some("colab")
        } else {
            Some("qwen4")
        }
    } else if lower.starts_with("bonsai") {
        Some("bonsai")
    } else if lower.starts_with("claude") {
        Some("claude")
    } else if lower.starts_with("gpt")
        || lower.starts_with("codex")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        Some("codex")
    } else if lower.starts_with("gemini") {
        Some("gemini")
    } else {
        None
    }
}

pub(super) fn is_cli_quota_exhausted_message(lower: &str) -> bool {
    lower.contains("hit your usage limit")
        || lower.contains("usage limit")
        || lower.contains("quota exceeded")
        || lower.contains("rate limit")
        || lower.contains("hit your limit")
}
