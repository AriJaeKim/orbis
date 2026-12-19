use super::*;
use crate::http::Response;
use crate::storage::tests::temp_root;

const NOW_MS: i64 = 1_765_000_000_000;

fn store(prefix: &str) -> ApprovalInboxStore {
    ApprovalInboxStore::new(temp_root(prefix))
}

fn new_approval(risk: ApprovalRisk, title: &str) -> NewApproval {
    NewApproval {
        category: ApprovalCategory::ProdDeploy,
        risk,
        title: title.to_owned(),
        summary: "Deploy build 42 to production".to_owned(),
        requested_by: "CI".to_owned(),
    }
}

fn decide_body(decision: &str, revision: &str, attempt: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "decision": decision, "revision": revision, "attemptId": attempt,
        "actor": "owner-example", "note": "looks good",
    }))
    .unwrap()
}

fn body_json(resp: &Response) -> Value {
    serde_json::from_slice(&resp.body).unwrap()
}

fn decide(s: &ApprovalInboxStore, id: &str, body: &[u8]) -> Response {
    respond_approval_decide("POST", None, id, body, Some(s), NOW_MS + 1)
}

#[test]
fn enqueue_and_list_sorts_riskiest_first_with_panel_wire_shape() {
    let s = store("fw-approval-list");
    let low = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "Low"), NOW_MS)
        .unwrap();
    let crit = s
        .enqueue_approval(new_approval(ApprovalRisk::Critical, "Crit"), NOW_MS + 5)
        .unwrap();
    assert!(low.id.starts_with(APPROVAL_ID_PREFIX));
    assert_ne!(low.id, crit.id);
    assert_ne!(low.revision, crit.revision);

    let resp = respond_approval_list("GET", None, Some(&s));
    assert_eq!(resp.status, HTTP_OK);
    let body = body_json(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["count"], 2);
    let first = &body["pending"][0];
    assert_eq!(first["id"], crit.id.as_str());
    assert_eq!(first["revision"], crit.revision.as_str());
    assert_eq!(first["category"], "prod_deploy");
    assert_eq!(first["risk"], "critical");
    assert_eq!(first["title"], "Crit");
    assert_eq!(first["summary"], "Deploy build 42 to production");
    assert_eq!(first["requested_by"], "CI");
    assert_eq!(first["requested_at"], "2025-12-06T05:46:40.005Z");
    assert_eq!(body["pending"][1]["id"], low.id.as_str());
}

#[test]
fn approve_confirms_and_removes_from_pending() {
    let s = store("fw-approval-approve");
    let rec = s
        .enqueue_approval(new_approval(ApprovalRisk::High, "Ship"), NOW_MS)
        .unwrap();
    let resp = decide(&s, &rec.id, &decide_body("approve", &rec.revision, "a:1"));
    assert_eq!(resp.status, HTTP_OK);
    let body = body_json(&resp);
    assert_eq!(body["status"], "confirmed");
    assert_eq!(body["decision"], "approve");
    assert_eq!(body["attemptId"], "a:1");
    assert_eq!(body["revision"], rec.revision.as_str());
    assert!(s.list_pending().unwrap().is_empty());
    let stored = s.get(&rec.id).unwrap().decided.unwrap();
    assert_eq!(stored.actor, "owner-example");
    assert_eq!(stored.note.as_deref(), Some("looks good"));
    assert_eq!(stored.decided_at_ms, NOW_MS + 1);
}

#[test]
fn deny_alias_and_expire_are_recorded() {
    let s = store("fw-approval-deny");
    let a = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "A"), NOW_MS)
        .unwrap();
    let b = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "B"), NOW_MS)
        .unwrap();
    let resp = decide(&s, &a.id, &decide_body("deny", &a.revision, "a:1"));
    assert_eq!(resp.status, HTTP_OK);
    assert_eq!(body_json(&resp)["decision"], "reject");
    let input = DecisionInput {
        decision: ApprovalDecision::Expire,
        revision: b.revision.clone(),
        attempt_id: "sweeper:1".into(),
        actor: "daemon".into(),
        note: None,
        action_sha256: None,
        response: None,
    };
    let expired = s.decide_approval(&b.id, &input, NOW_MS).unwrap();
    assert_eq!(expired.decided.unwrap().decision, ApprovalDecision::Expire);
    assert!(s.list_pending().unwrap().is_empty());
}

#[test]
fn unknown_id_is_404() {
    let s = store("fw-approval-404");
    let missing = format!("{APPROVAL_ID_PREFIX}missing");
    let resp = decide(&s, &missing, &decide_body("approve", "rev", "a:1"));
    assert_eq!(resp.status, HTTP_NOT_FOUND);
    assert_eq!(body_json(&resp)["error"]["code"], "approval_not_found");
}

#[test]
fn double_decide_is_409_but_same_attempt_replays() {
    let s = store("fw-approval-409");
    let rec = s
        .enqueue_approval(new_approval(ApprovalRisk::Medium, "M"), NOW_MS)
        .unwrap();
    let first = decide(&s, &rec.id, &decide_body("approve", &rec.revision, "a:1"));
    assert_eq!(first.status, HTTP_OK);
    let replay = decide(&s, &rec.id, &decide_body("approve", &rec.revision, "a:1"));
    assert_eq!(replay.status, HTTP_OK);
    assert_eq!(body_json(&replay)["decision"], "approve");
    for (decision, attempt) in [("approve", "a:2"), ("reject", "a:1"), ("reject", "a:3")] {
        let resp = decide(&s, &rec.id, &decide_body(decision, &rec.revision, attempt));
        assert_eq!(resp.status, HTTP_CONFLICT, "{decision} {attempt}");
        assert_eq!(body_json(&resp)["error"]["code"], "already_decided");
    }
    assert_eq!(
        s.get(&rec.id).unwrap().decided.unwrap().decision,
        ApprovalDecision::Approve
    );
}

#[test]
fn stale_revision_is_409_with_current_revision_and_records_nothing() {
    let s = store("fw-approval-stale");
    let rec = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "L"), NOW_MS)
        .unwrap();
    let resp = decide(&s, &rec.id, &decide_body("approve", "old-rev", "a:1"));
    assert_eq!(resp.status, HTTP_CONFLICT);
    let body = body_json(&resp);
    assert_eq!(body["status"], "stale");
    assert_eq!(body["attemptId"], "a:1");
    assert_eq!(body["currentRevision"], rec.revision.as_str());
    assert_eq!(s.list_pending().unwrap().len(), 1);
}

#[test]
fn persistence_survives_reload_from_a_new_store() {
    let dir = temp_root("fw-approval-reload");
    let first = ApprovalInboxStore::new(&dir);
    let a = first
        .enqueue_approval(new_approval(ApprovalRisk::Low, "A"), NOW_MS)
        .unwrap();
    let b = first
        .enqueue_approval(new_approval(ApprovalRisk::Low, "B"), NOW_MS)
        .unwrap();
    let input = DecisionInput {
        decision: ApprovalDecision::Reject,
        revision: a.revision.clone(),
        attempt_id: "a:1".into(),
        actor: "owner-example".into(),
        note: None,
        action_sha256: None,
        response: None,
    };
    first.decide_approval(&a.id, &input, NOW_MS).unwrap();
    assert_eq!(first.path(), dir.join(APPROVAL_INBOX_FILE_NAME));

    let reloaded = ApprovalInboxStore::new(&dir);
    assert_eq!(reloaded.list_pending().unwrap(), vec![b]);
    let decided = reloaded.get(&a.id).unwrap().decided.unwrap();
    assert_eq!(decided.decision, ApprovalDecision::Reject);
    assert_eq!(decided.attempt_id, "a:1");
}

#[test]
fn malformed_payloads_are_400() {
    let s = store("fw-approval-400");
    let rec = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "L"), NOW_MS)
        .unwrap();
    let rev = rec.revision.as_str();
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (Vec::new(), "empty_body"),
        (b"{not json".to_vec(), "invalid_json"),
        (b"[]".to_vec(), "invalid_payload"),
        (br#"{"decision":"approve"}"#.to_vec(), "invalid_payload"),
        (decide_body("maybe", rev, "a:1"), "invalid_payload"),
        (
            br#"{"decision":"approve","revision":"r","attemptId":"a","actor":"x","extra":1}"#
                .to_vec(),
            "invalid_payload",
        ),
        (
            decide_body("approve", rev, " padded "),
            "invalid_attempt_id",
        ),
        (decide_body("approve", "", "a:1"), "invalid_revision"),
        (
            serde_json::to_vec(&json!({"decision":"approve","revision":rev,
                "attemptId":"a:1","actor":"bad\nactor"}))
            .unwrap(),
            "invalid_actor",
        ),
    ];
    for (body, code) in cases {
        let resp = decide(&s, &rec.id, &body);
        assert_eq!(resp.status, HTTP_BAD_REQUEST, "{code}");
        assert_eq!(body_json(&resp)["error"]["code"], code);
    }
    let bad_id = decide(&s, "../etc", &decide_body("approve", rev, "a:1"));
    assert_eq!(body_json(&bad_id)["error"]["code"], "invalid_approval_id");
    let huge = vec![b' '; MAX_APPROVAL_DECIDE_BODY_BYTES + 1];
    assert_eq!(decide(&s, &rec.id, &huge).status, HTTP_PAYLOAD_TOO_LARGE);
    assert_eq!(s.list_pending().unwrap().len(), 1);
}

#[test]
fn enqueue_validation_and_queue_cap() {
    let s = store("fw-approval-cap");
    let mut bad = new_approval(ApprovalRisk::Low, "");
    assert_eq!(
        s.enqueue_approval(bad.clone(), NOW_MS),
        Err(ApprovalError::InvalidInput("invalid_title"))
    );
    bad.title = "ok".into();
    bad.summary = "x".repeat(MAX_APPROVAL_SUMMARY_LEN + 1);
    assert_eq!(
        s.enqueue_approval(bad, NOW_MS),
        Err(ApprovalError::InvalidInput("invalid_summary"))
    );
    let wire: Result<NewApproval, _> = serde_json::from_value(json!({
        "category": "unknown", "risk": "low", "title": "t", "summary": "", "requested_by": "x",
    }));
    assert!(wire.is_err());
    for _ in 0..MAX_PENDING_APPROVALS {
        s.enqueue_approval(new_approval(ApprovalRisk::Low, "fill"), NOW_MS)
            .unwrap();
    }
    assert_eq!(
        s.enqueue_approval(new_approval(ApprovalRisk::Low, "over"), NOW_MS),
        Err(ApprovalError::QueueFull)
    );
}

#[test]
fn http_method_query_and_missing_store_guards() {
    let s = store("fw-approval-guards");
    let list_post = respond_approval_list("POST", None, Some(&s));
    assert_eq!(list_post.status, HTTP_METHOD_NOT_ALLOWED);
    assert_eq!(list_post.header("Allow"), Some(LIST_METHODS));
    assert_eq!(
        respond_approval_list("GET", Some("x=1"), Some(&s)).status,
        HTTP_BAD_REQUEST
    );
    assert_eq!(
        respond_approval_list("GET", None, None).status,
        HTTP_UNAVAILABLE
    );
    let id = format!("{APPROVAL_ID_PREFIX}x");
    let get = respond_approval_decide("GET", None, &id, b"", Some(&s), NOW_MS);
    assert_eq!(get.status, HTTP_METHOD_NOT_ALLOWED);
    let body = decide_body("approve", "r", "a:1");
    let none = respond_approval_decide("POST", None, &id, &body, None, NOW_MS);
    assert_eq!(none.status, HTTP_UNAVAILABLE);
}

fn capacity_rows(s: &ApprovalInboxStore, count: usize, pending: usize) -> Vec<ApprovalRecord> {
    let mut template = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "Change"), NOW_MS)
        .unwrap();
    template.summary.clear();
    (0..count)
        .map(|i| {
            let mut row = template.clone();
            row.id = format!("apr-{i}");
            if i >= pending {
                // The first request was decided last. Other decisions tie.
                row.decided = Some(DecisionRecord {
                    decision: ApprovalDecision::Approve,
                    attempt_id: format!("attempt-{i}"),
                    actor: "owner-example".into(),
                    note: Some("looks good".into()),
                    response: None,
                    decided_at_ms: if i == pending { NOW_MS + 3 } else { NOW_MS + 2 },
                });
            }
            row
        })
        .collect()
}

fn seed_exact_byte_limit(s: &ApprovalInboxStore, mut rows: Vec<ApprovalRecord>) {
    let initial = serde_json::to_vec_pretty(&InboxFile {
        schema_version: APPROVAL_INBOX_SCHEMA_VERSION,
        items: &rows,
    })
    .unwrap();
    let mut remaining = MAX_APPROVAL_INBOX_FILE_BYTES - initial.len();
    for row in &mut rows {
        let wide = (remaining / 4).min(MAX_APPROVAL_SUMMARY_LEN);
        let narrow = (remaining - wide * 4).min(MAX_APPROVAL_SUMMARY_LEN - wide);
        row.summary = "\u{1f680}".repeat(wide) + &"x".repeat(narrow);
        remaining -= row.summary.len();
    }
    assert_eq!(remaining, 0);
    s.save(rows.clone()).unwrap();
    assert_eq!(
        std::fs::read(s.path()).unwrap().len(),
        MAX_APPROVAL_INBOX_FILE_BYTES
    );
    assert_eq!(s.load().unwrap(), rows);
}

#[test]
fn full_inbox_compacts_for_multibyte_decision_and_replays_after_restart() {
    let s = store("fw-approval-bytes");
    seed_exact_byte_limit(&s, capacity_rows(&s, 900, 2));
    let before = s.load().unwrap();
    let body = serde_json::to_vec(&json!({
        "decision": "approve", "revision": before[0].revision, "attemptId": "lost",
        "actor": "owner-example", "note": "\u{1f680}".repeat(MAX_APPROVAL_NOTE_LEN)
    }))
    .unwrap();
    assert_eq!(decide(&s, "apr-0", &body).status, HTTP_OK);

    let reopened = ApprovalInboxStore::new(s.state_dir.clone());
    let saved = std::fs::read(s.path()).unwrap();
    assert!(saved.len() <= MAX_APPROVAL_INBOX_FILE_BYTES);
    assert_eq!(reopened.list_pending().unwrap(), vec![before[1].clone()]);
    // The new receipt predates all prior receipts by clock time. Only the
    // two oldest eligible receipts are needed to accommodate its note.
    assert_eq!(reopened.load().unwrap().len(), before.len() - 2);
    for id in ["apr-3", "apr-4"] {
        assert_eq!(reopened.get(id), Err(ApprovalError::NotFound));
    }
    let recent = decide_body("approve", &before[2].revision, "attempt-2");
    assert_eq!(decide(&reopened, "apr-2", &recent).status, HTTP_OK);
    assert_eq!(decide(&reopened, "apr-0", &body).status, HTTP_OK);
    assert_eq!(decide(&reopened, "apr-0", &recent).status, HTTP_CONFLICT);
    assert_eq!(std::fs::read(s.path()).unwrap(), saved);
}

#[test]
fn exact_byte_limit_allows_short_decision_or_enqueue_with_one_eviction() {
    for enqueue in [false, true] {
        let s = store("fw-approval-single-eviction");
        let rows = capacity_rows(&s, 900, 1);
        let body = decide_body("approve", &rows[0].revision, "short");
        seed_exact_byte_limit(&s, rows);
        if enqueue {
            let added = s
                .enqueue_approval(new_approval(ApprovalRisk::Low, "Next"), NOW_MS)
                .unwrap();
            assert_eq!(s.get(&added.id).unwrap(), added);
            assert_eq!(s.list_pending().unwrap().len(), 2);
            assert_eq!(s.load().unwrap().len(), 900);
        } else {
            assert_eq!(decide(&s, "apr-0", &body).status, HTTP_OK);
            assert_eq!(s.load().unwrap().len(), 899);
        }
        assert_eq!(s.get("apr-2"), Err(ApprovalError::NotFound));
        assert!(s.get("apr-1").is_ok());
    }
}

#[test]
fn enqueue_at_record_limit_evicts_by_decision_time_then_file_order() {
    let s = store("fw-approval-count");
    s.save(capacity_rows(&s, MAX_APPROVAL_RECORDS, 1)).unwrap();
    let added = s
        .enqueue_approval(new_approval(ApprovalRisk::Low, "Next"), NOW_MS)
        .unwrap();
    assert_eq!(s.load().unwrap().len(), MAX_APPROVAL_RECORDS);
    assert_eq!(s.get("apr-2"), Err(ApprovalError::NotFound));
    assert!(s.get("apr-1").is_ok());
    assert!(s.get("apr-3").is_ok());
    assert_eq!(s.list_pending().unwrap()[1], added);
}

#[test]
fn no_eligible_receipts_returns_capacity_without_overwriting_pending() {
    let s = store("fw-approval-no-room");
    // A preexisting file can exceed the enqueue cap and still pass load.
    let rows = capacity_rows(&s, 900, 900);
    let body = decide_body("approve", &rows[0].revision, "no-room");
    seed_exact_byte_limit(&s, rows);
    let original = std::fs::read(s.path()).unwrap();
    let response = decide(&s, "apr-0", &body);
    assert_eq!(response.status, HTTP_TOO_MANY_REQUESTS);
    assert_eq!(body_json(&response)["error"]["code"], "approval_queue_full");
    assert_eq!(std::fs::read(s.path()).unwrap(), original);
}

#[test]
fn concurrent_peer_decision_and_enqueue_survive_reload() {
    let a = store("approval-peer");
    let b = a.clone();
    let rec = a.enqueue_approval(new_approval(ApprovalRisk::High, "First"), NOW_MS).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let body = decide_body("approve", &rec.revision, "a:1");
            assert_eq!(decide(&a, &rec.id, &body).status, HTTP_OK);
        });
        b.enqueue_approval(new_approval(ApprovalRisk::High, "Second"), NOW_MS).unwrap();
    });
    assert!(a.get(&rec.id).unwrap().decided.is_some());
    assert_eq!(b.list_pending().unwrap()[0].title, "Second");
}
