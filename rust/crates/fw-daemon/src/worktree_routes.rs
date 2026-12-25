use super::*;

// Resolve the static POST and the valid checkout named "prune" identically
// during preflight and after the request body has been read.
pub(super) fn request_resource<'a>(head: &Head<'a>) -> Option<Resource<'a>> {
    match (resource(head.path), head.method) {
        (Some(Resource::WorktreePrune), "DELETE") => Some(Resource::Worktree("prune")),
        (res, _) => res,
    }
}

pub(super) fn respond_worktree(
    res: Resource<'_>,
    head: &Head<'_>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    cookie_auth_enabled: bool,
) -> Response {
    let Some(tok) = token else {
        return error(503, "worktree_auth_required");
    };
    let scoped = match preflight::scoped_grant(head, token, res) {
        Ok(scoped) => scoped,
        Err(denied) => return denied,
    };
    if !scoped
        && !authorized(
            head,
            tok,
            cookie_auth_enabled && res != Resource::WorktreePrune,
        )
    {
        return error(401, "unauthorized");
    }
    let Some(svc) = worktrees else {
        return error(503, "worktrees_unavailable");
    };
    match (res, head.method) {
        (Resource::Worktrees, "GET" | "HEAD") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            match svc.list() {
                Ok(worktrees) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "worktrees": worktrees, "last_prune": svc.last_prune()}),
                ),
                Err(err) => map_worktree_error(err),
            }
        }
        (Resource::WorktreePrune, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input = match parse_json_body_with_limit(head.body, MAX_WORKTREE_BODY_BYTES) {
                Ok(v) => v,
                Err(r) => return r,
            };
            match svc.prune(input) {
                Ok(summary) => json_response(200, &json!(summary)),
                Err(e) => map_worktree_error(e),
            }
        }
        (Resource::Worktrees, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: CreateWorktreeBody =
                match parse_json_body_with_limit(head.body, MAX_WORKTREE_BODY_BYTES) {
                    Ok(v) => v,
                    Err(r) => return r,
                };
            match svc.create(
                &input.id,
                &input.branch,
                input.base_ref.as_deref(),
                input.repo_path.as_deref().map(std::path::Path::new),
            ) {
                Ok(worktree) => {
                    let cargo_target_dir = svc.cargo_target_dir(&worktree.id);
                    json_response(
                        201,
                        &json!({
                            "schema_version": SCHEMA_VERSION,
                            "worktree": worktree,
                            "cargo_target_dir": cargo_target_dir,
                        }),
                    )
                }
                Err(e) => map_worktree_error(e),
            }
        }
        (Resource::WorktreeDiff(id), "GET" | "HEAD") => {
            if validate_worktree_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let max_bytes = match query_byte_options(head.query, MAX_DIFF_MAX_BYTES, false) {
                Ok((cap, _)) => cap,
                Err(code) => return error(400, code),
            };
            match svc.diff(id, max_bytes) {
                Ok(diff) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION,
                        "id": id,
                        "status": diff.status,
                        "status_truncated": diff.status_truncated,
                        "diff_stat": diff.diff_stat,
                        "stat_truncated": diff.stat_truncated,
                        "diff": diff.diff,
                        "truncated": diff.truncated,
                        "max_bytes": diff.max_bytes,
                    }),
                ),
                Err(e) => map_worktree_error(e),
            }
        }
        (Resource::Worktree(id), "DELETE") => {
            if validate_worktree_id(id).is_err() {
                return error(400, "invalid_id");
            }
            let force = match worktree_remove_force(head.query) {
                Ok(v) => v,
                Err(code) => return error(400, code),
            };
            match svc.remove(id, force) {
                Ok(removal) => json_response(
                    200,
                    &json!({"schema_version": SCHEMA_VERSION, "worktree": removal}),
                ),
                Err(e) => map_worktree_error(e),
            }
        }
        _ => error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    }
}
