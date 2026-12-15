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
    now: DateTime<Utc>,
) -> Response {
    use crate::reviews::{MAX_REVIEW_BODY_BYTES, ReviewRequest};

    if token.is_none() {
        return error(503, "review_auth_required");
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
