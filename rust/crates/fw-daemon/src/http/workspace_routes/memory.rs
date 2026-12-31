use super::*;
use crate::project_memory::Error;
use fw_core::project_memory::{DEFAULT_TOP_K, MAX_ENTRIES};

pub(in crate::http) const MEMORY_BODY_BYTES: usize = 32 * 1024;

fn failure(err: Error) -> Response {
    match err {
        Error::Invalid => error(400, "invalid_project_memory"),
        Error::Missing => error(404, "project_memory_not_found"),
        Error::Conflict => error(409, "project_memory_changed"),
        Error::Full => error(409, "project_memory_full"),
        Error::Unavailable => error(503, "project_memory_unavailable"),
    }
}

fn search(query: Option<&str>) -> Result<(String, usize), Response> {
    let invalid = || error(400, "invalid_query");
    let mut text = None;
    let mut limit = None;
    if let Some(query) = query.filter(|s| !s.is_empty()) {
        for part in query.split('&') {
            let (key, raw) = part.split_once('=').ok_or_else(invalid)?;
            let value = decode_query_component(&raw.replace('+', " ")).map_err(|_| invalid())?;
            match key {
                "q" if text.is_none() => text = Some(value),
                "limit" if limit.is_none() && value.bytes().all(|b| b.is_ascii_digit()) => {
                    limit = Some(value.parse().map_err(|_| invalid())?);
                }
                _ => return Err(invalid()),
            }
        }
    }
    let text = text.unwrap_or_default();
    let default = if text.is_empty() {
        MAX_ENTRIES
    } else {
        DEFAULT_TOP_K
    };
    Ok((text, limit.unwrap_or(default)))
}

pub(super) fn respond(
    head: &Head<'_>,
    project: &str,
    id: Option<&str>,
    sessions: Option<&SessionService>,
    state_dir: Option<&std::path::Path>,
    now: i64,
) -> Result<Response, Response> {
    let store = &sessions
        .ok_or_else(|| failure(Error::Unavailable))?
        .project_memory;
    if head.query.is_some() && !matches!(head.method, "GET" | "HEAD") {
        return Err(error(400, "invalid_query"));
    }
    if id.is_some_and(|id| crate::threads::validate_id(id).is_err()) {
        return Err(failure(Error::Invalid));
    }
    // A deleted project may have a pending purge. Never read or edit those rows.
    let _writer = if let Some(dir) = state_dir {
        let guard = projects::lock_writer(dir)?;
        if !projects::read_projects(&dir.join("projects.json"))?
            .iter()
            .any(|row| row["id"] == project)
        {
            return Err(error(404, "project_not_found"));
        }
        Some(guard)
    } else {
        None
    };
    Ok(match (head.method, id) {
        ("GET" | "HEAD", None) => {
            let (q, limit) = search(head.query)?;
            let memories = store
                .query_project_memory(project, &q, limit)
                .map_err(failure)?;
            let routines = store
                .routines(Some(project), None, true, &q)
                .map_err(failure)?;
            json_response(
                200,
                &json!({"memories":memories,"routine_memory":routines.into_iter().take(limit).collect::<Vec<_>>() }),
            )
        }
        ("POST", None) => {
            let input = parse_json_body_with_limit(head.body, MEMORY_BODY_BYTES)?;
            let memory = store.create(project, input, now).map_err(failure)?;
            json_response(201, &json!({"memory":memory}))
        }
        ("PATCH", Some(id)) => {
            if id.starts_with("pref") {
                let change: Value = parse_json_body_with_limit(head.body, MEMORY_BODY_BYTES)?;
                if change != json!({"restore":true}) {
                    return Err(failure(Error::Invalid));
                }
                store.restore(project, id, now).map_err(failure)?;
                return Ok(json_response(200, &json!({"status":"active"})));
            }
            let patch = parse_json_body_with_limit(head.body, MEMORY_BODY_BYTES)?;
            let memory = store.patch(project, id, patch, now).map_err(failure)?;
            json_response(200, &json!({"memory":memory}))
        }
        ("DELETE", Some(id)) if head.body.is_empty() => {
            store.delete(project, id).map_err(failure)?;
            json_response(200, &json!({"ok":true}))
        }
        _ => return Err(error(400, "invalid_request")),
    })
}
