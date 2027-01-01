//! Family-prefix and live-catalog effort validation for [`super::build_request`].
//!
//! Keeps explicit per-model bounds for legacy models while safely admitting
//! newly discovered models in known families (`claude-*`, `gpt-6.*`/`gpt-7*`,
//! `gemini-*`) and catalog-reported lowercase slug effort tiers (e.g.
//! `ultracode`) without relaxing model or effort character validation.

use super::{CARBON_EFFORTS, EFFORTS, MAX_MODEL_BYTES, invalid, is_carbon, is_helium};
use super::{CARBON_DEFAULT, carbon_parts};
use std::io;

pub fn agy_effort<'a>(model: &str, effort: Option<&'a str>) -> Option<&'a str> {
    let (base, suffix) = carbon_parts(model);
    if base.eq_ignore_ascii_case("gemini-helium") {
        let candidate = effort.or(suffix);
        return Some(match candidate {
            Some(e) if e.eq_ignore_ascii_case("low") => "low",
            Some(e) if e.eq_ignore_ascii_case("medium") => "medium",
            Some(e) if e.eq_ignore_ascii_case("xhigh") || e.eq_ignore_ascii_case("max") => "xhigh",
            _ => "high",
        });
    }
    if base.eq_ignore_ascii_case("gemini-4-carbon") {
        let candidate = effort.or(suffix);
        Some(
            candidate
                .and_then(|e| CARBON_EFFORTS.iter().copied().find(|c| e.eq_ignore_ascii_case(c)))
                .unwrap_or(CARBON_DEFAULT),
        )
    } else {
        effort
    }
}

/// Maximum length of a valid effort slug token.
pub const MAX_EFFORT_SLUG_BYTES: usize = 32;

const BASE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const GPT_ULTRA_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max", "ultra"];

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

pub(super) fn normalized_model_base(model: &str) -> String {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    tail.split(':').next().unwrap_or(tail).to_owned()
}

/// Parse an explicit numeric major version from a `claude-*` identifier.
///
/// Accepts `claude-<family>-<major>...` (e.g. `claude-opus-5-6`,
/// `claude-opus-4-6`) and `claude-<major>...` (e.g. `claude-3-5-sonnet`,
/// `claude-2.1`). Returns `None` for non-numeric or ambiguous tokens.
fn claude_major_version(base: &str) -> Option<u32> {
    let rest = base.strip_prefix("claude-")?;
    let mut parts = rest.split('-');
    let first = parts.next()?;
    let version_token = if first.as_bytes().first().is_some_and(u8::is_ascii_digit) {
        first
    } else if !first.is_empty() && first.bytes().all(|b| b.is_ascii_alphabetic()) {
        parts.next()?
    } else {
        return None;
    };
    let major_str = version_token.split('.').next()?;
    if major_str.is_empty() || !major_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    major_str.parse::<u32>().ok()
}

/// Parse `gpt-<major>` or `gpt-<major>.<minor>` strictly across a literal `.`
/// before the first `-`, so date suffixes like `gpt-6-20260401` are never
/// mistaken for minor versions.
fn is_newer_gpt_minor(base: &str, min_minor: u32) -> bool {
    let Some(rest) = base.strip_prefix("gpt-") else {
        return false;
    };
    let ver = rest.split('-').next().unwrap_or("");
    if let Some((maj_str, min_str)) = ver.split_once('.') {
        if min_str.contains('.') {
            return false;
        }
        let (Ok(major), Ok(minor)) = (maj_str.parse::<u32>(), min_str.parse::<u32>()) else {
            return false;
        };
        major > 6 || (major == 6 && minor >= min_minor)
    } else {
        ver.parse::<u32>().is_ok_and(|major| major > 6)
    }
}

/// Explicit hard effort caps for known legacy models. Enforced before static
/// family admission AND before live catalog-reported effort slugs.
pub(super) fn legacy_effort_cap(model: &str) -> Option<&'static [&'static str]> {
    if is_carbon(model) {
        return Some(&CARBON_EFFORTS);
    }
    if is_helium(model) {
        return Some(BASE_EFFORTS);
    }
    let base = normalized_model_base(model);
    if base == "gpt-6-luna" || base.starts_with("gpt-6-luna-") {
        return Some(BASE_EFFORTS);
    }
    if base == "gpt-6.1-terra"
        || base.starts_with("gpt-6.1-terra-")
        || base == "gpt-6.2"
        || base.starts_with("gpt-6.2-")
    {
        return Some(GPT_ULTRA_EFFORTS);
    }
    if claude_major_version(&base).is_some_and(|major| major < 5) {
        return Some(BASE_EFFORTS);
    }
    None
}

/// Static + safe family-prefix effort admission check.
///
/// Preserves narrow caps on known legacy models (`gpt-6-luna` rejects `ultra`,
/// `gpt-6.2-*`/`gpt-6.1-terra` reject `persistent`, `gemini-4-carbon` caps at
/// `low|medium|high`, Claude 2/3/4 reject `ultrathink`, cross-family tiers are
/// rejected) while admitting newly discovered models in the matching family
/// prefix (e.g. `claude-opus-5-6` with `ultrathink`, `gpt-6.4-*` with
/// `ultra`/`persistent`).
#[must_use]
pub(super) fn effort_allowed_for_model(model: &str, effort: &str) -> bool {
    if !EFFORTS.contains(&effort) {
        return false;
    }
    if let Some(allowed) = legacy_effort_cap(model) {
        return allowed.contains(&effort);
    }
    let base = normalized_model_base(model);
    match effort {
        "ultra" => {
            matches!(
                base.as_str(),
                "gpt-6.3-astra" | "gpt-6.2-astra" | "gpt-6.2-sol" | "gpt-6.1-terra"
            ) || is_newer_gpt_minor(&base, 1)
        }
        "persistent" => base == "gpt-6.3-astra" || is_newer_gpt_minor(&base, 3),
        "ultrathink" => {
            matches!(
                base.as_str(),
                "claude-opus-5-5"
                    | "claude-sonnet-5-5"
                    | "claude-haiku-5-5"
                    | "claude-fable-5-2"
            ) || claude_major_version(&base).is_some_and(|major| major >= 5)
        }
        _ => true,
    }
}

/// Admit an effort tier if it respects explicit legacy model caps AND passes
/// static/family-prefix rules OR is explicitly reported by the live provider
/// catalog as a valid effort slug.
#[must_use]
pub fn effort_allowed_with_catalog(model: &str, effort: &str, catalog_efforts: &[String]) -> bool {
    if !is_valid_effort_slug(effort) {
        return false;
    }
    if let Some(allowed) = legacy_effort_cap(model) {
        return allowed.contains(&effort);
    }
    effort_allowed_for_model(model, effort)
        || catalog_efforts
            .iter()
            .any(|candidate| is_valid_effort_slug(candidate) && candidate == effort)
}

/// The AGY CLI strips an effort suffix before passing the model to the provider.
pub fn validate_agy_model(model: &str) -> io::Result<()> {
    let (base, _) = super::split_effort_suffix(model.trim());
    if ["pro", "flash", "flash_lite"].iter().any(|alias| base.eq_ignore_ascii_case(alias)) {
        return Err(invalid("Antigravity requires an explicit model ID or inherit"));
    }
    Ok(())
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
    fn agy_rejects_bare_aliases_even_with_a_catalog_or_effort_suffix() {
        use super::super::{Provider, build_request_with_catalog};
        let build = |provider, model| {
            build_request_with_catalog(provider, model, None, &["high".into()], "hello")
        };
        for alias in ["pro", "flash", "flash_lite", "FLASH", "pro-high"] {
            assert!(build(Provider::Agy, alias).is_err(), "{alias}");
        }
        for model in ["inherit", "gemini-4-neon", "gemini-4-flash"] {
            assert!(build(Provider::Agy, model).is_ok(), "{model}");
        }
        assert!(build(Provider::Codex, "pro").is_ok());
    }

    #[test]
    fn family_prefix_admits_new_claude_and_gpt_models_without_loosening_guards() {
        assert!(effort_allowed_for_model("claude-opus-5-6", "ultrathink"));
        assert!(effort_allowed_for_model("anthropic/claude-sonnet-5-6", "ultrathink"));
        assert!(effort_allowed_for_model("claude-fable-5-3", "ultrathink"));
        assert!(effort_allowed_for_model("claude-opus-6-0", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-opus-4-6", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-sonnet-4-5", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-opus-4", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-4-opus", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-3-5-sonnet", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-2.1", "ultrathink"));
        assert!(!effort_allowed_for_model("claude-opus-latest", "ultrathink"));
        assert!(!effort_allowed_for_model("gemini-5-neon", "ultrathink"));

        assert!(effort_allowed_for_model("gpt-6.4-nova", "ultra"));
        assert!(effort_allowed_for_model("gpt-6.4-nova", "persistent"));
        assert!(effort_allowed_for_model("gpt-7-omega", "ultra"));
        assert!(effort_allowed_for_model("gpt-7-omega", "persistent"));
        assert!(!effort_allowed_for_model("gpt-6-luna", "ultra"));
        assert!(!effort_allowed_for_model("gpt-6-20260401", "ultra"));
        assert!(!effort_allowed_for_model("gpt-6-20260401", "persistent"));
        assert!(!effort_allowed_for_model("gpt-6-2026-04-01", "ultra"));
        assert!(!effort_allowed_for_model("gpt-6.2-astra", "persistent"));
        assert!(!effort_allowed_for_model("gpt-6.1-terra", "persistent"));
        assert!(!effort_allowed_for_model("gemini-4-carbon", "xhigh"));
        assert!(!effort_allowed_for_model("claude-opus-5-6", "ultra"));
    }

    #[test]
    fn legacy_model_caps_cannot_be_bypassed_by_catalog_efforts() {
        let all_efforts: Vec<String> = [
            "low",
            "medium",
            "high",
            "xhigh",
            "max",
            "ultra",
            "persistent",
            "ultrathink",
            "ultracode",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();

        assert!(effort_allowed_with_catalog("gpt-6-luna", "max", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6-luna", "ultra", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6-luna", "persistent", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6-luna", "ultracode", &all_efforts));

        assert!(effort_allowed_with_catalog("gpt-6.2-astra", "ultra", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6.2-astra", "persistent", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6.2-sol", "persistent", &all_efforts));
        assert!(!effort_allowed_with_catalog("gpt-6.1-terra", "persistent", &all_efforts));

        assert!(effort_allowed_with_catalog("gemini-4-carbon", "high", &all_efforts));
        assert!(!effort_allowed_with_catalog("gemini-4-carbon", "xhigh", &all_efforts));
        assert!(!effort_allowed_with_catalog("antigravity/gemini-4-carbon:latest", "max", &all_efforts));

        for allowed_helium in ["low", "medium", "high", "xhigh", "max"] {
            assert!(
                effort_allowed_with_catalog("gemini-helium", allowed_helium, &all_efforts),
                "{allowed_helium}"
            );
        }
        for rejected_helium in ["ultra", "persistent", "ultrathink", "ultracode"] {
            assert!(
                !effort_allowed_with_catalog("gemini-helium", rejected_helium, &all_efforts),
                "{rejected_helium}"
            );
            assert!(
                !effort_allowed_with_catalog(
                    "antigravity/gemini-helium:latest",
                    rejected_helium,
                    &all_efforts,
                ),
                "{rejected_helium}"
            );
        }
        assert!(
            super::super::build_request_with_catalog(
                super::super::Provider::Agy,
                "gemini-helium",
                Some("ultracode"),
                &all_efforts,
                "hi",
            )
            .is_err()
        );

        for claude_legacy in [
            "claude-2.1",
            "claude-3-5-sonnet",
            "claude-opus-4",
            "claude-opus-4-6",
            "claude-sonnet-4-5",
        ] {
            assert!(effort_allowed_with_catalog(claude_legacy, "max", &all_efforts));
            assert!(
                !effort_allowed_with_catalog(claude_legacy, "ultrathink", &all_efforts),
                "{claude_legacy}"
            );
            assert!(
                !effort_allowed_with_catalog(claude_legacy, "ultracode", &all_efforts),
                "{claude_legacy}"
            );
        }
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
        // Catalog-backed build_request_with_catalog wires through direct_cli_runner.
        assert!(
            super::super::build_request_with_catalog(
                super::super::Provider::Claude,
                "claude-opus-5-6",
                Some("ultracode"),
                &catalog,
                "hi",
            )
            .is_ok()
        );
        assert!(
            super::super::build_request_with_catalog(
                super::super::Provider::Claude,
                "claude-opus-4-6",
                Some("ultracode"),
                &catalog,
                "hi",
            )
            .is_err()
        );
    }
}
