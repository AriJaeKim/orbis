//! Authenticated whole-list skill preferences and read-only discovery.
use super::{Head, Path, Response, SCHEMA_VERSION, error, json_response};
use crate::{
    http::MAX_BODY_BYTES,
    shared_skills::{catalog, load, parse},
    storage,
};
use serde_json::json;
use std::path::PathBuf;

pub(super) fn respond(dir: Option<&Path>, head: &Head, dirs: &[PathBuf]) -> Response {
    let Some(dir) = dir else {
        return error(503, "endpoint_unavailable");
    };
    let path = dir.join("skills.json");
    let unavailable = || error(503, "skills_store_unavailable");
    let settings = if head.method == "PUT" {
        let Some(mut next) = parse(head.body) else {
            return error(400, "invalid_skills");
        };
        // Older clients edit metadata only. Preserve matching custom bodies.
        if next.instructions.is_none()
            && let Ok(Some(previous)) = load(&path)
        {
            next.instructions = previous.instructions.map(|mut bodies| {
                bodies.retain(|id, _| {
                    next.skills.iter().any(|s| {
                        s.id == *id
                            && previous
                                .skills
                                .iter()
                                .any(|old| old.id == *id && old.name == s.name)
                    })
                });
                bodies
            });
        }
        let Ok(bytes) = serde_json::to_vec(&next) else {
            return unavailable();
        };
        if bytes.len() > MAX_BODY_BYTES || parse(&bytes).is_none() {
            return error(400, "invalid_skills");
        }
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
            "catalog": catalog(dirs, settings.as_ref(), crate::toggles::ml_isolation_enabled(dir)),
            "instructions": settings.as_ref().and_then(|s| s.instructions.as_ref()).cloned().unwrap_or_default(),
            "skills": settings.map(|s| s.skills).unwrap_or_default(),
        }),
    )
}
