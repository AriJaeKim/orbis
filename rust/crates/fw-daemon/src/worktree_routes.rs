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
            let (max_bytes, stat_only) = match diff_options(head.query) {
                Ok(options) => options,
                Err(code) => return error(400, code),
            };
            match svc.diff(id, max_bytes) {
                Ok(diff) => diff_response(id, diff, stat_only),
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

fn diff_options(query: Option<&str>) -> Result<(Option<usize>, bool), &'static str> {
    let mut stat_only = None;
    let mut cap = None;
    for pair in query
        .filter(|q| !q.is_empty())
        .into_iter()
        .flat_map(|q| q.split('&'))
    {
        if let Some(value) = pair.strip_prefix("stat_only=") {
            let enabled = match value {
                "1" => true,
                "0" => false,
                _ => return Err("invalid_stat_only"),
            };
            if stat_only.replace(enabled).is_some() {
                return Err("duplicate_query_parameter");
            }
        } else {
            if pair.is_empty() {
                return Err("invalid_query");
            }
            let (parsed, _) = query_byte_options(Some(pair), MAX_DIFF_MAX_BYTES, false)?;
            if cap.is_some() {
                return Err("duplicate_query_parameter");
            }
            cap = parsed;
        }
    }
    Ok((cap, stat_only.unwrap_or(false)))
}

fn diff_response(id: &str, diff: crate::worktrees::WorktreeDiff, stat_only: bool) -> Response {
    let mut value = json!({
        "schema_version": SCHEMA_VERSION,
        "id": id,
        "status": diff.status,
        "status_truncated": diff.status_truncated,
        "diff_stat": diff.diff_stat,
        "stat_truncated": diff.stat_truncated,
        "max_bytes": diff.max_bytes,
    });
    if !stat_only {
        value["diff"] = diff.diff.into();
        value["truncated"] = diff.truncated.into();
    }
    json_response(200, &value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_only_omits_patch_and_preserves_status_and_stat() {
        let render = |query| {
            let (cap, stat_only) = diff_options(query).unwrap();
            diff_response(
                "example",
                crate::worktrees::WorktreeDiff {
                    status: " M file".into(),
                    status_truncated: false,
                    diff_stat: "file | 1 +".into(),
                    stat_truncated: false,
                    diff: "+line".repeat(100),
                    truncated: true,
                    max_bytes: cap.unwrap_or(512),
                },
                stat_only,
            )
            .body
        };
        let full = render(None);
        assert_eq!(full, render(Some("stat_only=0")));
        let mut expected = json!({"schema_version": SCHEMA_VERSION, "id":"example",
            "status":" M file", "status_truncated":false, "diff_stat":"file | 1 +",
            "stat_truncated":false, "max_bytes":512, "diff":"+line".repeat(100), "truncated":true});
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&full).unwrap(),
            expected
        );
        let short = render(Some("stat_only=1&max_bytes=512"));
        assert!(short.len() < full.len());
        expected
            .as_object_mut()
            .unwrap()
            .retain(|k, _| k != "diff" && k != "truncated");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&short).unwrap(),
            expected
        );
        assert_eq!(
            diff_options(Some("max_bytes=10&stat_only=1")),
            Ok((Some(10), true))
        );
        for q in [
            "stat_only=yes",
            "stat_only=1&stat_only=0",
            "max_bytes=0&stat_only=1",
            "max_bytes=1&max_bytes=2",
            "stat_only=1&",
            "fields=diff",
        ] {
            assert!(diff_options(Some(q)).is_err(), "{q}");
        }
    }
}
