//! Model, thread-id, path, provider, and effort validators.

use super::*;

/// Returns `true` when `model` matches any entry in the forbidden model denylist
/// (case-insensitive, including provider-prefixed forms).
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

pub(super) fn model_effort(model: Option<&str>, effort: &str) -> bool {
    let normalized = model.map(|m| m.trim().to_ascii_lowercase());
    valid_effort(effort)
        || matches!(
            (normalized.as_deref(), effort),
            (
                Some("gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra"),
                "ultra"
            ) | (Some("gpt-6.3-astra"), "persistent")
                | (
                    Some(
                        "claude-opus-5-5"
                            | "claude-sonnet-5-5"
                            | "claude-haiku-5-5"
                            | "claude-fable-5-2"
                    ),
                    "ultrathink"
                )
        )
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


#[cfg(test)]
mod tests {
    use super::model_effort;

    #[test]
    fn model_effort_matches_catalog_per_model_tiers() {
        for model in ["gpt-6.3-astra", "gpt-6.2-astra", "gpt-6.2-sol", "gpt-6.1-terra"] {
            assert!(model_effort(Some(model), "ultra"), "{model} ultra");
        }
        assert!(!model_effort(Some("gpt-6-luna"), "ultra"));
        assert!(!model_effort(None, "ultra"));

        assert!(model_effort(Some("gpt-6.3-astra"), "persistent"));
        assert!(!model_effort(Some("gpt-6.2-astra"), "persistent"));
        assert!(!model_effort(None, "persistent"));

        for model in [
            "claude-opus-5-5",
            "claude-sonnet-5-5",
            "claude-haiku-5-5",
            "claude-fable-5-2",
        ] {
            assert!(model_effort(Some(model), "ultrathink"), "{model} ultrathink");
        }
        assert!(!model_effort(Some("gpt-6.3-astra"), "ultrathink"));
        assert!(!model_effort(None, "ultrathink"));

        // Case-insensitive model matching.
        assert!(model_effort(Some("GPT-6.3-ASTRA"), "ultra"));
        assert!(model_effort(Some("GPT-6.3-ASTRA"), "persistent"));
        assert!(!model_effort(Some("GPT-6.3-ASTRA"), "ultrathink"));
        assert!(model_effort(Some("CLAUDE-OPUS-5-5"), "ultrathink"));
    }
}
