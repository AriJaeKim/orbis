//! Family-prefix and live-catalog effort validation for [`super::build_request`].
//!
//! Keeps explicit per-model bounds for legacy models while safely admitting
//! newly discovered models in known families (`claude-*`, `gpt-6.*`/`gpt-7*`,
//! `gemini-*`) and catalog-reported lowercase slug effort tiers (e.g.
//! `ultracode`) without relaxing model or effort character validation.

use super::{EFFORTS, MAX_MODEL_BYTES, invalid};
use std::io;

/// Maximum length of a valid effort slug token.
pub const MAX_EFFORT_SLUG_BYTES: usize = 32;

/// Strict character validation for any reasoning/thinking effort identifier.
///
/// Requires 1..=32 lowercase ASCII characters starting with `a-z` and
/// containing only `a-z`, `0-9`, `_`, or `-`. Rejects flags (`--*`), quotes,
/// whitespace, control characters, and shell metacharacters.
#[must_use]
pub fn is_valid_effort_slug(effort: &str) -> bool {
    let bytes = effort.as_bytes();
    (1..=MAX_EFFORT_SLUG_BYTES).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn normalized_model_base(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    tail.split(':').next().unwrap_or(tail).to_owned()
}

fn is_newer_gpt_minor(base: &str, min_minor: u32) -> bool {
    if let Some(rest) = base.strip_prefix("gpt-") {
        let mut parts = rest.split(['.', '-']);
        let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
            return false;
        };
        if major > 6 {
            return true;
        }
        if major == 6 {
            return parts
                .next()
                .and_then(|p| p.parse::<u32>().ok())
                .is_some_and(|minor| minor >= min_minor);
        }
    }
    false
}

/// Static + safe family-prefix effort admission check.
///
/// Preserves narrow caps on known models (`gpt-6-luna` rejects `ultra`,
/// `gpt-6.2-*` rejects `persistent`, cross-family tiers are rejected) while
/// admitting newly discovered models in the matching family prefix (e.g.
/// `claude-opus-5-6` with `ultrathink`, `gpt-6.4-*` with `ultra`/`persistent`).
#[must_use]
pub(super) fn effort_allowed_for_model(model: &str, effort: &str) -> bool {
    if !EFFORTS.contains(&effort) {
        return false;
    }
    let base = normalized_model_base(model);
    match effort {
        "ultra" => {
            matches!(
                base.as_str(),
                "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra"
            ) || (base != "gpt-6-luna" && is_newer_gpt_minor(&base, 1))
        }
        "persistent" => {
            base == "gpt-6.3-astra"
                || (!matches!(
                    base.as_str(),
                    "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra" | "gpt-6-luna"
                ) && is_newer_gpt_minor(&base, 3))
        }
        "ultrathink" => {
            matches!(
                base.as_str(),
                "claude-opus-5-5"
                    | "claude-sonnet-5-5"
                    | "claude-haiku-5-5"
                    | "claude-fable-5-2"
            ) || (base.starts_with("claude-")
                && !base.starts_with("claude-2")
                && !base.starts_with("claude-3"))
        }
        _ => true,
    }
}

/// Admit an effort tier if it passes static/family-prefix rules OR is explicitly
/// reported by the live provider catalog as a valid effort slug.
#[must_use]
pub fn effort_allowed_with_catalog(model: &str, effort: &str, catalog_efforts: &[String]) -> bool {
    if !is_valid_effort_slug(effort) {
        return false;
    }
    effort_allowed_for_model(model, effort)
        || catalog_efforts
            .iter()
            .any(|candidate| is_valid_effort_slug(candidate) && candidate == effort)
}

pub(super) fn validate_model_identifier(model: &str) -> io::Result<()> {
    if model.is_empty()
        || model.len() > MAX_MODEL_BYTES
        || !model.as_bytes()[0].is_ascii_alphanumeric()
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:".contains(&b))
    {
        return Err(invalid("invalid provider model identifier"));
    }
    Ok(())
}

/// Validate a provider model ID and optional effort against static/family rules
/// plus optional live catalog-reported effort slugs.
pub fn validate_model_and_effort_with_catalog(
    model: &str,
    effort: Option<&str>,
    catalog_efforts: &[String],
) -> io::Result<()> {
    validate_model_identifier(model)?;
    if effort.is_some_and(|level| !effort_allowed_with_catalog(model, level, catalog_efforts)) {
        return Err(invalid("unsupported reasoning effort"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_prefix_admits_new_claude_and_gpt_models_without_loosening_guards() {
        assert!(effort_allowed_for_model("claude-opus-5-6", "ultrathink"));
        assert!(effort_allowed_for_model("anthropic/claude-sonnet-5-6", "ultrathink"));
        assert!(effort_allowed_for_model("claude-fable-5-3", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-3-5-sonnet", "ultrathink"));
        assert!(!effort_allowed_for_model("gemini-5-neon", "ultrathink"));

        assert!(effort_allowed_for_model("gpt-6.4-nova", "ultra"));
        assert!(effort_allowed_for_model("gpt-6.4-nova", "persistent"));
        assert!(effort_allowed_for_model("gpt-7-omega", "ultra"));
        assert!(effort_allowed_for_model("gpt-7-omega", "persistent"));
        assert!(!effort_allowed_for_model("gpt-6-luna", "ultra"));
        assert!(!effort_allowed_for_model("gpt-6.2-astra", "persistent"));
        assert!(!effort_allowed_for_model("claude-opus-5-6", "ultra"));
    }

    #[test]
    fn catalog_reported_effort_slugs_are_admitted_safely() {
        let catalog = vec!["low".into(), "high".into(), "ultracode".into()];
        assert!(
            validate_model_and_effort_with_catalog(
                "claude-opus-5-6",
                Some("ultracode"),
                &catalog
            )
            .is_ok()
        );
        assert!(
            validate_model_and_effort_with_catalog("claude-opus-5-6", Some("ultracode"), &[])
                .is_err()
        );
        // Hostile characters are always rejected even if present in catalog list.
        let hostile: Vec<String> = vec![
            "bad\"=true".to_owned(),
            "--inject".to_owned(),
            "has space".to_owned(),
        ];
        for bad in &hostile {
            assert!(!is_valid_effort_slug(bad));
            assert!(
                validate_model_and_effort_with_catalog("claude-opus-5-6", Some(bad), &hostile)
                    .is_err()
            );
        }
    }
}
