//! Authenticated whole-list skill preferences, fail-closed guard scanning, and discovery.
use super::{Head, Path, Response, SCHEMA_VERSION, error, json_response};
use crate::shared_skills::{
    PutError, catalog_and_index, discovery_dirs, load, load_for_put, parse_for_put, save,
    verify_before_save,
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

pub(super) fn respond(
    dir: Option<&Path>,
    head: &Head,
    dirs: &[PathBuf],
    repo: Option<&Path>,
) -> Response {
    let Some(dir) = dir else {
        return error(503, "endpoint_unavailable");
    };
    let dirs = discovery_dirs(dirs, repo);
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
        if let Some(previous) = &previous.settings {
            // Older clients edit metadata only. Preserve matching custom bodies
            // before external-trust tracking compares retained vs removed bodies.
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
        if !previous.keep_external(&mut next) {
            return error(400, "invalid_skills");
        }
        if let Err(err) = verify_before_save(&dirs, &mut next, previous.settings.as_ref()) {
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
    let isolate = crate::toggles::ml_isolation_enabled(dir);
    let (catalog, index) = catalog_and_index(&dirs, settings.as_ref(), isolate, repo);
    json_response(
        200,
        &json!({
            "schema_version": SCHEMA_VERSION,
            "ok": true,
            "configured": settings.is_some(),
            "catalog": catalog,
            "index": index,
            "instructions": settings.as_ref().and_then(|s| s.instructions.as_ref()).cloned().unwrap_or_default(),
            "provenance": settings.as_ref().and_then(|s| s.provenance.as_ref()).cloned().unwrap_or_default(),
            "skills": settings.map(|s| s.into_api_skills()).unwrap_or_default(),
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared_skills::SKILLS_PROVENANCE_FILE;
    use crate::storage::tests::TempDir;
    use fw_core::skills_guard::ledger::sha256_hex;
    use serde_json::Value;

    fn put_skills(dir: &Path, body: &Value) -> (u16, Value) {
        let bytes = body.to_string().into_bytes();
        let head = Head {
            tls_group: "",
            secure_cookie: false,
            host: None,
            origin: None,
            method: "PUT",
            path: "/v1/skills",
            query: None,
            if_match: None,
            if_none_match: None,
            if_modified_since: None,
            range: None,
            if_range: None,
            authorization: None,
            cookie: None,
            accept: None,
            accept_encoding: None,
            last_event_id: None,
            fw_run_id: None,
            content_type: Some("application/json"),
            content_length: Some(bytes.len() as u64),
            body_start: 0,
            body: &bytes,
        };
        let resp = respond(Some(dir), &head, &[], None);
        let json: Value = serde_json::from_slice(&resp.body).unwrap();
        (resp.status, json)
    }

    fn sidecar_json(dir: &Path) -> Value {
        let raw = std::fs::read(dir.join(SKILLS_PROVENANCE_FILE)).unwrap();
        serde_json::from_slice(&raw).unwrap()
    }

    fn skill_entry(id: &str, name: &str, enabled: bool, tier: Option<&str>) -> Value {
        let mut entry = json!({
            "id": id,
            "name": name,
            "path": format!(".agents/skills/{name}/SKILL.md"),
            "triggerDescription": "Use when reviewing changes.",
            "enabled": enabled,
        });
        if let Some(tier) = tier {
            entry["trustTier"] = json!(tier);
        }
        entry
    }

    #[test]
    fn metadata_only_put_preserves_external_custom_skill_without_recording_removed_body() {
        let temp = TempDir::new("panels-skills-metadata-external");
        let body = "Check local diffs carefully before replying.";
        let (status, _) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-ext", "ext", false, Some("untrusted_external"))],
                "instructions": {"id-ext": body},
            }),
        );
        assert_eq!(status, 200);
        assert!(sidecar_json(temp.path()).get("removed").is_none());

        // Metadata-only PUT (no `instructions`) toggles `enabled` while keeping `id-ext`.
        let (status, resp) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-ext", "ext", true, None)],
            }),
        );
        assert_eq!(status, 200);
        assert_eq!(resp["instructions"]["id-ext"], body);
        assert_eq!(resp["skills"][0]["trustTier"], "untrusted_external");
        assert!(
            sidecar_json(temp.path()).get("removed").is_none(),
            "still-present external custom skill body must not be added to removed.bodySha256"
        );

        // Escalating a recorded external skill via metadata-only PUT is still rejected.
        let (status, _) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-ext", "ext", true, Some("trusted_local"))],
            }),
        );
        assert_eq!(status, 400);
    }

    #[test]
    fn metadata_only_put_trust_tier_upgrade_clears_removed_body_digest() {
        let temp = TempDir::new("panels-skills-metadata-upgrade");
        let body = "Check local diffs carefully before replying.";
        let digest = sha256_hex(body.as_bytes());
        let (status, _) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-a", "a", false, Some("trusted_local"))],
                "instructions": {"id-a": body},
            }),
        );
        assert_eq!(status, 200);

        // Simulate a stale sidecar (so `load` marks `id-a` external, unrecorded by id/name)
        // whose `removed.bodySha256` already contains this custom skill's body digest.
        let stale_sidecar = json!({
            "skillsSha256": "0".repeat(64),
            "removed": {
                "ids": [],
                "names": [],
                "bodySha256": [digest],
                "overflowed": false,
            }
        });
        std::fs::write(
            temp.path().join(SKILLS_PROVENANCE_FILE),
            stale_sidecar.to_string(),
        )
        .unwrap();

        // Metadata-only PUT explicitly upgrades `id-a` to `trusted_local`.
        let (status, resp) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-a", "a", true, Some("trusted_local"))],
            }),
        );
        assert_eq!(status, 200);
        assert_eq!(resp["instructions"]["id-a"], body);
        assert_eq!(resp["catalog"][0]["guard"]["trust_tier"], "trusted_local");
        assert!(
            sidecar_json(temp.path()).get("removed").is_none(),
            "upgrading via metadata-only PUT must clear the skill's body digest from removed"
        );

        // A later skill reusing the same body without an explicit tier stays trusted_local.
        let (status, resp) = put_skills(
            temp.path(),
            &json!({
                "skills": [skill_entry("id-b", "b", true, None)],
                "instructions": {"id-b": body},
            }),
        );
        assert_eq!(status, 200);
        assert_eq!(resp["catalog"][0]["guard"]["trust_tier"], "trusted_local");
    }
}
