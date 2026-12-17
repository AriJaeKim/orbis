//! Pre-build guidance. No repository content or task text is sent by the daemon.
use crate::toggles::{ToggleError, ToggleState};
use serde_json::{Value, json};

const LICENSES: [&str; 6] = [
    "MIT",
    "Apache-2.0",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "ISC",
    "Unlicense",
];

pub(crate) fn defaults() -> Vec<String> {
    LICENSES.iter().map(|s| s.to_string()).collect()
}

pub(crate) fn validate(ids: &[String]) -> Result<(), ToggleError> {
    if ids.is_empty()
        || ids.len() > LICENSES.len()
        || ids
            .iter()
            .enumerate()
            .any(|(i, id)| !LICENSES.contains(&id.as_str()) || ids[..i].contains(id))
    {
        return Err(ToggleError::InvalidInput("invalid_oss_reuse_licenses"));
    }
    Ok(())
}

/// Return attribution fields for one verified owner/repo and exact SPDX identifier.
/// The caller must still retain upstream license, copyright and applicable NOTICE text.
pub fn attribution(settings: &ToggleState, repo: &str, spdx: &str) -> Option<Value> {
    validate(&settings.oss_reuse_licenses).ok()?;
    let (owner, name) = repo.split_once('/')?;
    if !settings.oss_reuse_licenses.iter().any(|id| id == spdx)
        || [owner, name].iter().any(|s| {
            s.is_empty()
                || s.len() > 100
                || s.starts_with('.')
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    {
        return None;
    }
    Some(json!({"THANKS.md":format!("- {repo} ({spdx})"),
        "NOTICE":{"repository":repo,"license":spdx,"retain_upstream_notices":true}}))
}

pub(crate) fn is_build(category: &str, prompt: &str) -> bool {
    use crate::auto_policy::{CATEGORY_CODING_REFACTORING, CATEGORY_GENERAL_CHAT};
    category == CATEGORY_CODING_REFACTORING
        || (category == CATEGORY_GENERAL_CHAT
            && prompt
                .split_ascii_whitespace()
                .any(|word| word.eq_ignore_ascii_case("build")))
}

pub(crate) fn append(prompt: &mut String, settings: &ToggleState) {
    if let Some(check) = directive(settings, true) {
        prompt.push_str(&format!("\n\n{check}"));
    }
}

pub(crate) fn directive(settings: &ToggleState, writes: bool) -> Option<Value> {
    if !writes || !settings.oss_reuse_check {
        return None;
    }
    validate(&settings.oss_reuse_licenses).ok()?;
    Some(json!({
        "step":"oss_reuse_check",
        "search":if settings.air_gap_mode {"local only"} else {"local and authorized public sources using generic terms only"},
        "allowed_spdx":settings.oss_reuse_licenses,
        "instruction":concat!(
            "Before coding, search OSS projects for reusable code. Report candidates or why none fit. ",
            "Verify the exact license of each file at a pinned revision. Skip unknown, mixed or unlisted licenses. ",
            "Respect scope and install restrictions. For reused code record source and revision in THANKS.md, ",
            "preserve license and copyright text and applicable NOTICE entries."
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oss_reuse_filters_and_attributes() {
        let mut s = ToggleState::default();
        for id in LICENSES {
            let a = attribution(&s, "org/project", id).unwrap();
            assert_eq!(a["NOTICE"]["license"], id);
            assert_eq!(a["THANKS.md"], format!("- org/project ({id})"));
        }
        for id in [
            "GPL-3.0-only",
            "AGPL-3.0",
            "ELv2",
            "unknown",
            "",
            "MIT OR GPL-2.0",
            "MIT ",
        ] {
            assert!(attribution(&s, "org/project", id).is_none());
        }
        assert!(attribution(&s, "org/project\n# fake", "MIT").is_none());
        s.oss_reuse_licenses = vec!["ISC".into()];
        assert!(attribution(&s, "org/project", "MIT").is_none());
        s.oss_reuse_licenses.push("ELv2".into());
        assert!(attribution(&s, "org/project", "ELv2").is_none());
    }

    #[test]
    fn oss_reuse_respects_scope_and_air_gap() {
        let mut s = ToggleState::default();
        assert!(directive(&s, false).is_none());
        s.air_gap_mode = true;
        assert_eq!(directive(&s, true).unwrap()["search"], "local only");
        s.oss_reuse_check = false;
        assert!(directive(&s, true).is_none());
    }
}
