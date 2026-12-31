//! HTTP verify routes (extracted from `http.rs`).

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct VerifyBody {
    pub(super) worktree_id: String,
    pub(super) head_sha: String,
    pub(super) max_bytes: Option<usize>,
    pub(super) timeout_ms: Option<u64>,
}

pub(super) struct VerifyJob {
    pub(super) worktree_id: String,
    pub(super) head_sha: String,
    pub(super) max_bytes: usize,
    pub(super) timeout: Duration,
}

pub(super) fn verify_job(
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
) -> Result<VerifyJob, Response> {
    use crate::worktrees::{VERIFY_MAX_BYTES, VERIFY_TIMEOUT_MS};
    if !sessions.is_some_and(|svc| svc.verify_endpoint_enabled) {
        return Err(error(501, "verify_disabled"));
    }
    if head.method != "POST" {
        return Err(error_with_allow(
            405,
            "method_not_allowed",
            Some(allowed_methods(Resource::Verify)),
        ));
    }
    if worktrees.is_none() {
        return Err(error(503, "worktrees_unavailable"));
    }
    if head.query.is_some_and(|query| !query.is_empty()) {
        return Err(error(400, "unknown_query_parameter"));
    }
    let input: VerifyBody = parse_json_body_with_limit(head.body, MAX_WORKTREE_BODY_BYTES)?;
    let max_bytes = input.max_bytes.unwrap_or(VERIFY_MAX_BYTES);
    let timeout_ms = input.timeout_ms.unwrap_or(VERIFY_TIMEOUT_MS);
    if !(1..=VERIFY_MAX_BYTES).contains(&max_bytes)
        || !(1..=VERIFY_TIMEOUT_MS).contains(&timeout_ms)
    {
        return Err(error(400, "invalid_verify_limits"));
    }
    Ok(VerifyJob {
        worktree_id: input.worktree_id,
        head_sha: input.head_sha,
        max_bytes,
        timeout: Duration::from_millis(timeout_ms),
    })
}

pub(super) fn verify_response(job: VerifyJob, verifier: &dyn VerifyBackend) -> Response {
    match verifier.verify(&job.worktree_id, &job.head_sha, job.max_bytes, job.timeout) {
        Ok(receipt) => verify_receipt_response(receipt),
        Err(err) => map_worktree_error(err),
    }
}

pub(super) fn verify_receipt_response(receipt: VerifyReceipt) -> Response {
    json_response(
        200,
        &json!({"schema_version": SCHEMA_VERSION, "receipt": receipt}),
    )
}

pub(super) fn respond_verification(
    res: Resource<'_>,
    head: &Head<'_>,
    sessions: Option<&SessionService>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
) -> Response {
    if token.is_none() {
        return error(503, "endpoint_auth_required");
    }
    match res {
        Resource::DelegateLogs(id) => {
            use crate::runner::DelegateLogTail;
            let Some(svc) = sessions.filter(|svc| svc.delegate_logs_enabled) else {
                return error(501, "delegate_logs_disabled");
            };
            if !matches!(head.method, "GET" | "HEAD") {
                return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res)));
            }
            let (max_bytes, cursor) =
                match query_byte_options(head.query, DelegateLogTail::MAX_BYTES, true) {
                    Ok((cap, cursor)) => (cap.unwrap_or(DelegateLogTail::MAX_BYTES), cursor),
                    Err(code) => return error(400, code),
                };
            match svc.delegate_log_page(id, cursor, max_bytes) {
                Ok(page) => json_response(
                    200,
                    &json!({
                        "schema_version": SCHEMA_VERSION, "delegate_id": id, "logs": page.logs,
                        "next_cursor": page.next_cursor, "gap": page.gap, "gap_reason": page.gap_reason,
                    }),
                ),
                Err(err) => map_service_error(err),
            }
        }
        Resource::Verify => match verify_job(head, sessions, worktrees) {
            Ok(job) => match worktrees.expect("verified worktree service").verify(
                &job.worktree_id,
                &job.head_sha,
                job.max_bytes,
                job.timeout,
            ) {
                Ok(receipt) => verify_receipt_response(receipt),
                Err(err) => map_worktree_error(err),
            },
            Err(response) => response,
        },
        _ => unreachable!("verification responder received an unrelated route"),
    }
}

pub(super) fn respond_review(
    res: Resource<'_>,
    head: &Head<'_>,
    worktrees: Option<&WorktreeService>,
    token: Option<&BearerToken>,
    cookie_auth_enabled: bool,
    now: DateTime<Utc>,
) -> Response {
    use crate::reviews::{MAX_REVIEW_BODY_BYTES, ReviewRequest};

    let Some(tok) = token else {
        return error(503, "review_auth_required");
    };
    if !authorized(head, tok, cookie_auth_enabled) {
        return error(401, "unauthorized");
    }
    let Some((svc, receipts)) =
        worktrees.and_then(|svc| svc.reviews.as_deref().map(|receipts| (svc, receipts)))
    else {
        return error(501, "reviews_disabled");
    };
    let (status, result) = match (res, head.method) {
        (Resource::Reviews, "POST") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            let input: ReviewRequest =
                match parse_json_body_with_limit(head.body, MAX_REVIEW_BODY_BYTES) {
                    Ok(input) => input,
                    Err(response) => return response,
                };
            (
                201,
                receipts
                    .create(svc, input, now.timestamp_millis())
                    .map(Some),
            )
        }
        (Resource::Review(id), "GET") => {
            if head.query.is_some_and(|q| !q.is_empty()) {
                return error(400, "unknown_query_parameter");
            }
            if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                return error(400, "invalid_id");
            }
            (200, receipts.get(id))
        }
        _ => return error_with_allow(405, "method_not_allowed", Some(allowed_methods(res))),
    };
    match result {
        Ok(Some(receipt)) => json_response(
            status,
            &json!({
                "schema_version": SCHEMA_VERSION,
                "review": receipt,
            }),
        ),
        Ok(None) => error(404, "not_found"),
        Err(err) => map_worktree_error(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reviews::ReviewReceipts;
    use crate::worktrees::tests::{TempGitFixture, run_test_git};

    const TOK: &str = "0123456789abcdef0123456789abcdef";

    fn cookie_header(token: &BearerToken) -> String {
        format!("Cookie: {}={}\r\n", token.session_cookie(), token.legacy_browser_cookie())
    }

    #[test]
    fn respond_review_supports_browser_session_cookie_and_fails_closed() {
        let fix = TempGitFixture::new("fw-review-cookie");
        let mut svc = WorktreeService::new(&fix.worktree_root, &fix.repo).unwrap();
        svc.reviews = Some(ReviewReceipts::with_capacity(4).into());
        let head_sha = run_test_git(&fix.repo, &["rev-parse", "HEAD"]);
        let token = BearerToken::new(TOK).unwrap();
        let cookie = cookie_header(&token);
        let now = Utc::now();
        let payload = serde_json::to_vec(&json!({
            "repo_ref": "default",
            "base_ref": "main",
            "head_sha": head_sha.trim(),
            "reviewer_profile": "blind-neon",
        }))
        .unwrap();

        let post_raw = format!(
            "POST /v1/reviews HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nOrigin: http://127.0.0.1:7777\r\n{cookie}Content-Length: {}\r\n\r\n",
            payload.len()
        );
        let mut post_bytes = post_raw.into_bytes();
        post_bytes.extend_from_slice(&payload);
        let post_head = parse_head(&post_bytes).unwrap();

        // Fail closed when token is absent or cookie auth is disabled.
        assert_eq!(respond_review(Resource::Reviews, &post_head, Some(&svc), None, true, now).status, 503);
        assert_eq!(respond_review(Resource::Reviews, &post_head, Some(&svc), Some(&token), false, now).status, 401);

        // Preflight enforces Origin on cookie POST; missing Origin fails closed with 403.
        let no_origin_raw = format!(
            "POST /v1/reviews HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{cookie}Content-Length: {}\r\n\r\n",
            payload.len()
        );
        let mut no_origin_bytes = no_origin_raw.into_bytes();
        no_origin_bytes.extend_from_slice(&payload);
        let no_origin_head = parse_head(&no_origin_bytes).unwrap();
        assert_eq!(preflight_head(&no_origin_head, Some(&token), false, false, true, false).err().unwrap().status, 403);

        // Authenticated browser cookie session succeeds for POST (with Origin) and GET.
        assert!(preflight_head(&post_head, Some(&token), false, false, true, false).is_ok_and(|r| r == Resource::Reviews));
        let created = respond_review(Resource::Reviews, &post_head, Some(&svc), Some(&token), true, now);
        assert_eq!(created.status, 201);
        let created_json: Value = serde_json::from_slice(&created.body).unwrap();
        let id = created_json["review"]["review_id"].as_str().unwrap().to_owned();

        let get_raw = format!("GET /v1/reviews/{id} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{cookie}\r\n");
        let get_head = parse_head(get_raw.as_bytes()).unwrap();
        assert!(preflight_head(&get_head, Some(&token), false, false, true, false).is_ok_and(|r| r == Resource::Review(id.as_str())));
        let fetched = respond_review(Resource::Review(&id), &get_head, Some(&svc), Some(&token), true, now);
        assert_eq!(fetched.status, 200);
        assert_eq!(respond_review(Resource::Review(&id), &get_head, Some(&svc), Some(&token), false, now).status, 401);

        // Unauthenticated GET is rejected with 401.
        let unauth_raw = format!("GET /v1/reviews/{id} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n\r\n");
        let unauth_head = parse_head(unauth_raw.as_bytes()).unwrap();
        assert_eq!(respond_review(Resource::Review(&id), &unauth_head, Some(&svc), Some(&token), true, now).status, 401);
    }
}
