//! Authenticated whole-list skill preferences, fail-closed guard scanning, and discovery.
use super::{Head, Path, Response, SCHEMA_VERSION, error, json_response};
use crate::shared_skills::{
    PutError, catalog, load, load_for_put, parse_for_put, save, verify_before_save,
};
use serde_json::json;
use std::{path::PathBuf, sync::Mutex};

static SKILLS_WRITE_LOCK: Mutex<()> = Mutex::new(());

fn blocked_response(blocked: crate::shared_skills::GuardBlocked) -> Response {
    json_response(
        400,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "error": {
                "code": "skill_guard_blocked",
                "message": "Skill failed threat screening and was blocked before activation.",
                "skill": blocked.skill_name,
                "guard": {
                    "verdict": blocked.report.verdict,
                    "complete": blocked.report.is_complete(),
                    "trust_tier": blocked.trust_tier,
                    "content_sha256": blocked.report.content_sha256,
                    "findings": blocked.report.findings,
                }
            }
        }),
    )
}

pub(super) fn respond(dir: Option<&Path>, head: &Head, dirs: &[PathBuf]) -> Response {
    let Some(dir) = dir else {
        return error(503, "endpoint_unavailable");
    };
    let path = dir.join("skills.json");
    let unavailable = || error(503, "skills_store_unavailable");
    let settings = if head.method == "PUT" {
        let _write_guard = SKILLS_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = match parse_for_put(head.body) {
            Ok(parsed) => parsed,
            Err(PutError::Invalid) => return error(400, "invalid_skills"),
            Err(PutError::GuardBlocked(blocked)) => return blocked_response(*blocked),
        };
        let metadata_only = next.instructions.is_none();
        let previous = match load_for_put(&path) {
            Ok(saved) => saved,
            Err(_) => return unavailable(),
        };
        if !previous.keep_external(&mut next) {
            return error(400, "invalid_skills");
        }
        if let Some(previous) = &previous.settings {
            // Older clients edit metadata only. Preserve matching custom bodies.
            if metadata_only {
                next.instructions = previous.instructions.clone().map(|mut bodies| {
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
        }
        if let Err(err) = verify_before_save(dirs, &mut next, previous.settings.as_ref()) {
            return match err {
                PutError::Invalid => error(400, "invalid_skills"),
                PutError::GuardBlocked(blocked) => blocked_response(*blocked),
            };
        }
        if let Err(err) = save(dir, &next) {
            return match err.kind() {
                std::io::ErrorKind::InvalidInput => error(400, "invalid_skills"),
                _ => unavailable(),
            };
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
            "provenance": settings.as_ref().and_then(|s| s.provenance.as_ref()).cloned().unwrap_or_default(),
            "skills": settings.map(|s| s.skills).unwrap_or_default(),
        }),
    )
}
