use super::*;
use crate::storage::tests::temp_root;

const NOW_MS: i64 = 1_765_000_000_000;
const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TTL_MS: i64 = 60_000;

fn new_request(title: &str) -> NewApproval {
    NewApproval {
        category: ApprovalCategory::ProdDeploy,
        risk: ApprovalRisk::High,
        title: title.to_owned(),
        summary: "Run wants to deploy".to_owned(),
        requested_by: "run-worker".to_owned(),
    }
}

fn binding(sha: &str, expires_at_ms: Option<i64>) -> RequestBinding {
    RequestBinding {
        kind: RuntimeRequestKind::Approval,
        thread_id: Some("thread-1".to_owned()),
        prompt_id: Some("prompt-1".to_owned()),
        run_id: Some("run-1".to_owned()),
        action_sha256: Some(sha.to_owned()),
        expires_at_ms,
    }
}

fn decision(record: &ApprovalRecord, attempt: &str, sha: Option<&str>) -> DecisionInput {
    DecisionInput {
        decision: ApprovalDecision::Approve,
        revision: record.revision.clone(),
        attempt_id: attempt.to_owned(),
        actor: "owner-example".to_owned(),
        note: None,
        action_sha256: sha.map(str::to_owned),
        response: None,
    }
}

fn consume_input(sha: &str) -> ConsumeInput {
    ConsumeInput {
        prompt_id: Some("prompt-1".to_owned()),
        run_id: Some("run-1".to_owned()),
        action_sha256: Some(sha.to_owned()),
    }
}

fn body_json(resp: &crate::http::Response) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
}

#[test]
fn bound_approval_decides_once_and_consumes_once() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-once"));
    let r = s
        .create_runtime_request(new_request("Deploy"), binding(SHA_A, None), NOW_MS)
        .unwrap();
    assert_eq!(r.state(NOW_MS), runtime::STATE_WAITING);
    // Consuming before a decision is refused.
    assert!(matches!(
        s.consume_approval(&r.id, &consume_input(SHA_A), NOW_MS + 1),
        Err(ApprovalError::NotGranted)
    ));
    let decided = s
        .decide_approval(&r.id, &decision(&r, "a1", Some(SHA_A)), NOW_MS + 2)
        .unwrap();
    assert_eq!(decided.state(NOW_MS + 2), runtime::STATE_DECIDED);
    let used = s
        .consume_approval(&r.id, &consume_input(SHA_A), NOW_MS + 3)
        .unwrap();
    assert_eq!(used.state(NOW_MS + 3), runtime::STATE_CONSUMED);
    // Replayed execution is refused.
    assert!(matches!(
        s.consume_approval(&r.id, &consume_input(SHA_A), NOW_MS + 4),
        Err(ApprovalError::AlreadyConsumed)
    ));
    // A new decide attempt on the decided request is refused too.
    assert!(matches!(
        s.decide_approval(&r.id, &decision(&r, "a2", None), NOW_MS + 5),
        Err(ApprovalError::AlreadyDecided)
    ));
}

#[test]
fn changed_fingerprint_rejects_decide_and_consume() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-sha"));
    let r = s
        .create_runtime_request(new_request("Deploy"), binding(SHA_A, None), NOW_MS)
        .unwrap();
    assert!(matches!(
        s.decide_approval(&r.id, &decision(&r, "a1", Some(SHA_B)), NOW_MS + 1),
        Err(ApprovalError::FingerprintMismatch("action_sha256"))
    ));
    s.decide_approval(&r.id, &decision(&r, "a1", None), NOW_MS + 2)
        .unwrap();
    assert!(matches!(
        s.consume_approval(&r.id, &consume_input(SHA_B), NOW_MS + 3),
        Err(ApprovalError::FingerprintMismatch("action_sha256"))
    ));
    let mut wrong_run = consume_input(SHA_A);
    wrong_run.run_id = Some("run-2".to_owned());
    assert!(matches!(
        s.consume_approval(&r.id, &wrong_run, NOW_MS + 4),
        Err(ApprovalError::FingerprintMismatch("run_id"))
    ));
    let mut wrong_prompt = consume_input(SHA_A);
    wrong_prompt.prompt_id = None;
    assert!(matches!(
        s.consume_approval(&r.id, &wrong_prompt, NOW_MS + 5),
        Err(ApprovalError::FingerprintMismatch("prompt_id"))
    ));
    // The mismatches did not use the grant.
    s.consume_approval(&r.id, &consume_input(SHA_A), NOW_MS + 6)
        .unwrap();
}

#[test]
fn new_fingerprint_supersedes_an_approved_request() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-supersede"));
    let old = s
        .create_runtime_request(new_request("Deploy"), binding(SHA_A, None), NOW_MS)
        .unwrap();
    // Same fingerprint is idempotent.
    let again = s
        .create_runtime_request(new_request("Deploy"), binding(SHA_A, None), NOW_MS + 1)
        .unwrap();
    assert_eq!(again.id, old.id);
    s.decide_approval(&old.id, &decision(&old, "a1", None), NOW_MS + 2)
        .unwrap();
    let new = s
        .create_runtime_request(new_request("Deploy v2"), binding(SHA_B, None), NOW_MS + 3)
        .unwrap();
    assert_ne!(new.id, old.id);
    assert!(matches!(
        s.consume_approval(&old.id, &consume_input(SHA_A), NOW_MS + 4),
        Err(ApprovalError::Cancelled { reason }) if reason == runtime::REASON_SUPERSEDED
    ));
}

#[test]
fn expired_and_cancelled_requests_cannot_be_decided_or_consumed() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-expiry"));
    let expiring = s
        .create_runtime_request(
            new_request("Deploy"),
            binding(SHA_A, Some(NOW_MS + TTL_MS)),
            NOW_MS,
        )
        .unwrap();
    s.decide_approval(&expiring.id, &decision(&expiring, "a1", None), NOW_MS + 1)
        .unwrap();
    let late = NOW_MS + TTL_MS + 1;
    assert!(matches!(
        s.consume_approval(&expiring.id, &consume_input(SHA_A), late),
        Err(ApprovalError::Expired)
    ));
    assert_eq!(s.get(&expiring.id).unwrap().state(late), runtime::STATE_EXPIRED);

    let mut other = binding(SHA_A, None);
    other.run_id = Some("run-9".to_owned());
    let cancelled = s
        .create_runtime_request(new_request("Other"), other, NOW_MS)
        .unwrap();
    s.cancel_request(&cancelled.id, "run_cancelled", NOW_MS + 2)
        .unwrap();
    // Repeating the cancel is idempotent; expiry is not a caller reason.
    s.cancel_request(&cancelled.id, "run_cancelled", NOW_MS + 3)
        .unwrap();
    assert!(matches!(
        s.cancel_request(&cancelled.id, runtime::REASON_EXPIRED, NOW_MS + 3),
        Err(ApprovalError::InvalidInput(_))
    ));
    assert!(matches!(
        s.decide_approval(&cancelled.id, &decision(&cancelled, "a1", None), NOW_MS + 4),
        Err(ApprovalError::Cancelled { .. })
    ));
}

#[test]
fn waiting_for_input_survives_restart_and_carries_the_response() {
    let root = temp_root("fw-rt-restart");
    let mut clarify = binding(SHA_A, None);
    clarify.kind = RuntimeRequestKind::Clarification;
    clarify.action_sha256 = None;
    let id = ApprovalInboxStore::new(root.clone())
        .create_runtime_request(new_request("Which branch?"), clarify, NOW_MS)
        .unwrap()
        .id;

    let reopened = ApprovalInboxStore::new(root.clone());
    let filter = runtime::RuntimeFilter {
        thread_id: Some("thread-1".to_owned()),
        ..runtime::RuntimeFilter::default()
    };
    let waiting = reopened.list_runtime_requests(&filter, NOW_MS + 1).unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, id);
    let wire = waiting[0].to_wire_at(NOW_MS + 1);
    assert_eq!(wire["state"], runtime::STATE_WAITING);
    assert_eq!(wire["kind"], "clarification");
    assert_eq!(wire["run_id"], "run-1");

    let mut answer = decision(&waiting[0], "a1", None);
    answer.response = Some("Use dev".to_owned());
    reopened.decide_approval(&id, &answer, NOW_MS + 2).unwrap();

    let after = ApprovalInboxStore::new(root).get(&id).unwrap();
    assert_eq!(after.state(NOW_MS + 3), runtime::STATE_DECIDED);
    assert_eq!(after.decided.unwrap().response.as_deref(), Some("Use dev"));
    // Decided requests leave the waiting list.
    assert!(reopened
        .list_runtime_requests(&filter, NOW_MS + 3)
        .unwrap()
        .is_empty());
}

#[test]
fn legacy_unbound_records_keep_their_stored_shape() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-legacy"));
    let r = s.enqueue_approval(new_request("Legacy"), NOW_MS).unwrap();
    let stored = serde_json::to_value(&r).unwrap();
    assert!(stored.get("binding").is_none());
    assert!(stored.get("cancelled").is_none() || stored["cancelled"].is_null());
    // Unscoped listings keep unbound approvals visible; scoped ones exclude them.
    let all = runtime::RuntimeFilter {
        all_states: true,
        ..runtime::RuntimeFilter::default()
    };
    assert_eq!(s.list_runtime_requests(&all, NOW_MS).unwrap().len(), 1);
    let scoped = runtime::RuntimeFilter {
        run_id: Some("run-1".to_owned()),
        ..runtime::RuntimeFilter::default()
    };
    assert!(s.list_runtime_requests(&scoped, NOW_MS).unwrap().is_empty());
    assert_eq!(s.list_pending_at(NOW_MS).unwrap().len(), 1);
}

#[test]
fn unbound_approval_is_listed_by_the_route_and_never_consumed() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-unbound"));
    let r = s.enqueue_approval(new_request("Policy review"), NOW_MS).unwrap();
    let listed = respond_runtime_requests("GET", None, b"", Some(&s), NOW_MS);
    assert_eq!(listed.status, 200);
    let body = body_json(&listed);
    assert_eq!(body["count"], 1);
    assert_eq!(body["requests"][0]["id"], r.id.as_str());
    assert_eq!(body["requests"][0]["state"], runtime::STATE_WAITING);
    let scoped = respond_runtime_requests("GET", Some("run_id=run-1"), b"", Some(&s), NOW_MS);
    assert_eq!(body_json(&scoped)["count"], 0);

    s.decide_approval(&r.id, &decision(&r, "att-unbound", None), NOW_MS + 1)
        .unwrap();
    let consume = serde_json::to_vec(&json!({
        "prompt_id": "prompt-1", "run_id": "run-1", "action_sha256": SHA_A,
    }))
    .unwrap();
    let refused = respond_runtime_request_action(
        "POST", None, &r.id, RuntimeRequestAction::Consume, &consume, Some(&s), NOW_MS + 2,
    );
    assert_eq!(refused.status, 400);
    assert_eq!(body_json(&refused)["error"]["code"], "missing_binding");
    assert!(s.get(&r.id).unwrap().consumed_at_ms.is_none());
}

#[test]
fn approval_requests_must_bind_an_action_and_a_prompt_or_run() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-bind"));
    let no_sha = RequestBinding {
        action_sha256: None,
        ..binding(SHA_A, None)
    };
    let err = s.create_runtime_request(new_request("Deploy"), no_sha, NOW_MS);
    assert!(matches!(err, Err(ApprovalError::InvalidInput("missing_binding"))));
    let thread_only = RequestBinding {
        prompt_id: None,
        run_id: None,
        ..binding(SHA_A, None)
    };
    let err = s.create_runtime_request(new_request("Deploy"), thread_only, NOW_MS);
    assert!(matches!(err, Err(ApprovalError::InvalidInput("missing_binding"))));
    let run_only = RequestBinding {
        prompt_id: None,
        ..binding(SHA_A, None)
    };
    assert!(s.create_runtime_request(new_request("Deploy"), run_only, NOW_MS).is_ok());
    // Clarifications carry no action fingerprint.
    let clarify = RequestBinding {
        kind: RuntimeRequestKind::Clarification,
        action_sha256: None,
        ..binding(SHA_A, None)
    };
    assert!(s.create_runtime_request(new_request("Which env?"), clarify, NOW_MS).is_ok());
}

#[test]
fn runtime_request_routes_create_list_cancel_and_consume() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-routes"));
    let body = serde_json::to_vec(&json!({
        "kind": "approval", "category": "prod_deploy", "risk": "high",
        "title": "Deploy", "requested_by": "run-worker",
        "prompt_id": "prompt-1", "run_id": "run-1", "action_sha256": SHA_A,
        "ttl_seconds": 60,
    }))
    .unwrap();
    let created = respond_runtime_requests("POST", None, &body, Some(&s), NOW_MS);
    assert_eq!(created.status, 201);
    let id = body_json(&created)["request"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let listed = respond_runtime_requests("GET", Some("run_id=run-1"), b"", Some(&s), NOW_MS);
    assert_eq!(body_json(&listed)["count"], 1);

    let unscoped = serde_json::to_vec(&json!({
        "kind": "approval", "category": "prod_deploy", "risk": "high",
        "title": "Deploy", "requested_by": "run-worker",
    }))
    .unwrap();
    let refused = respond_runtime_requests("POST", None, &unscoped, Some(&s), NOW_MS);
    assert_eq!(refused.status, 400);

    let consume = serde_json::to_vec(&json!({
        "prompt_id": "prompt-1", "run_id": "run-1", "action_sha256": SHA_A,
    }))
    .unwrap();
    let early = respond_runtime_request_action(
        "POST", None, &id, RuntimeRequestAction::Consume, &consume, Some(&s), NOW_MS + 1,
    );
    assert_eq!(early.status, 409);
    assert_eq!(body_json(&early)["error"]["code"], "approval_not_granted");

    let cancel = serde_json::to_vec(&json!({"reason": "run_cancelled"})).unwrap();
    let ok = respond_runtime_request_action(
        "POST", None, &id, RuntimeRequestAction::Cancel, &cancel, Some(&s), NOW_MS + 2,
    );
    assert_eq!(ok.status, 200);
    let stale = respond_runtime_request_action(
        "POST", None, &id, RuntimeRequestAction::Consume, &consume, Some(&s), NOW_MS + 3,
    );
    assert_eq!(stale.status, 409);
    assert_eq!(body_json(&stale)["error"]["code"], "approval_cancelled");
}

#[test]
fn a_t3_request_never_becomes_a_native_one() {
    let s = ApprovalInboxStore::new(temp_root("fw-rt-t3"));
    let card = format!("t3r-{}", "a".repeat(48));
    let new = json!({
        "kind": "approval", "category": "prod_deploy", "risk": "high",
        "title": "Deploy", "requested_by": "run-worker",
        "prompt_id": "prompt-1", "run_id": "run-1", "action_sha256": SHA_A,
    });
    for field in ["requested_by", "thread_id", "prompt_id", "run_id"] {
        for id in ["runtime-request:fixture", card.as_str()] {
            let mut body = new.clone();
            body[field] = id.into();
            let refused = respond_runtime_requests("POST", None, body.to_string().as_bytes(), Some(&s), NOW_MS);
            assert_eq!(refused.status, 400, "{field}");
            assert_eq!(body_json(&refused)["error"]["code"], "t3_request_not_allowed", "{field}");
        }
    }
    let consume = json!({"prompt_id": "prompt-1", "run_id": "run-1", "action_sha256": SHA_A}).to_string();
    let cancel = json!({"reason": "run_cancelled"}).to_string();
    for (action, body) in [(RuntimeRequestAction::Consume, &consume), (RuntimeRequestAction::Cancel, &cancel)] {
        let refused = respond_runtime_request_action("POST", None, &card, action, body.as_bytes(), Some(&s), NOW_MS);
        assert!(matches!(refused.status, 400 | 404), "{action:?}: {}", refused.status);
    }
    assert!(s.list_pending().unwrap().is_empty());
    assert_eq!(respond_runtime_requests("POST", None, new.to_string().as_bytes(), Some(&s), NOW_MS).status, 201);
}
