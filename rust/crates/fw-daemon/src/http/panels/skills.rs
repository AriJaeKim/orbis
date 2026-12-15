//! Whole-list skill preferences. Skill paths are metadata, never filesystem inputs.
use super::{Head, Path, Response, SCHEMA_VERSION, error, json_response};
use crate::{http::MAX_BODY_BYTES, storage};
use fw_core::json::{Limits, parse_strict};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashSet;

const MAX_SKILLS: usize = 128;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Skill {
    id: String,
    name: String,
    path: String,
    trigger_description: String,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    skills: Vec<Skill>,
}

fn identifier(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn parse(bytes: &[u8]) -> Option<Settings> {
    let value = parse_strict(
        bytes,
        Limits {
            max_bytes: MAX_BODY_BYTES,
            max_depth: 5,
        },
    )
    .ok()?;
    let settings: Settings = serde_json::from_value(value).ok()?;
    let mut ids = HashSet::new();
    let mut names = HashSet::new();
    let valid = settings.skills.len() <= MAX_SKILLS
        && settings.skills.iter().all(|skill| {
            identifier(&skill.id)
                && ids.insert(&skill.id)
                && identifier(&skill.name)
                && names.insert(skill.name.to_ascii_lowercase())
                && skill.path == format!(".agents/skills/{}/SKILL.md", skill.name)
                && skill.trigger_description.chars().count() <= 1024
                && !skill.trigger_description.chars().any(char::is_control)
        });
    valid.then_some(settings)
}

fn load(path: &Path) -> std::io::Result<Option<Settings>> {
    storage::verify_parent_no_reparse(path)?;
    if !storage::regular_exists_no_follow(path)? {
        return Ok(None);
    }
    let bytes = storage::read(path, MAX_BODY_BYTES)?;
    parse(&bytes)
        .map(Some)
        .ok_or_else(|| std::io::ErrorKind::InvalidData.into())
}

pub(super) fn respond(dir: Option<&Path>, head: &Head) -> Response {
    let Some(dir) = dir else {
        return error(503, "endpoint_unavailable");
    };
    let path = dir.join("skills.json");
    let unavailable = || error(503, "skills_store_unavailable");
    let settings = if head.method == "PUT" {
        let Some(next) = parse(head.body) else {
            return error(400, "invalid_skills");
        };
        let Ok(bytes) = serde_json::to_vec(&next) else {
            return unavailable();
        };
        if storage::ensure_dir_no_reparse(dir)
            .and_then(|()| storage::atomic_private(&path, &bytes))
            .is_err()
        {
            return unavailable();
        }
        Some(next)
    } else {
        match load(&path) {
            Ok(saved) => saved,
            Err(_) => return unavailable(),
        }
    };
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "configured": settings.is_some(),
            "skills": settings.map(|s| s.skills).unwrap_or_default(),
        }),
    )
}
