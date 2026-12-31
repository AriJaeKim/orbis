use super::*;
use serde_json::json;

fn packet() -> TaskPacket {
    serde_json::from_value(json!({
        "version": DELEGATION_CONTRACT_VERSION,
        "task_id": "task-1",
        "objective": "Add the parser tests",
        "task_kind": "test",
        "scope": {"project": "fleet-watch", "base_sha": "0102a26bde25", "write_paths": ["rust/crates/fw-contract"]},
        "acceptance": ["cargo test passes"],
        "budget": {"timeout_seconds": 600, "max_attempts": 2}
    }))
    .unwrap()
}

fn receipt() -> ResultReceipt {
    ResultReceipt {
        version: DELEGATION_CONTRACT_VERSION,
        task_id: "task-1".into(),
        attempt: 1,
        status: ReceiptStatus::Completed,
        head_sha: Some("abcdef1".into()),
        changed_paths: vec!["rust/crates/fw-contract/src/lib.rs".into()],
        checks: vec![ReceiptCheck {
            name: "cargo test".into(),
            status: CheckStatus::Passed,
            detail: None,
        }],
        evidence_refs: vec![],
        unverified: vec![],
        blockers: vec![],
        summary: "done".into(),
        provider: Some("claude".into()),
        model: Some("claude-opus-5-5".into()),
        effort: None,
        duration_ms: Some(1200),
    }
}

#[test]
fn packet_defaults_to_a_worker_with_the_worker_grant() {
    let packet = packet();
    assert_eq!(packet.worker_role, ExecutionRole::Worker);
    assert_eq!(packet.constraints.capabilities, CapabilityGrant::WORKER_DEFAULT);
    assert_eq!(packet.constraints.isolation, TaskIsolation::Worktree);
    validate_task_packet(&packet).unwrap();
}

#[test]
fn packet_and_receipt_round_trip() {
    let packet = packet();
    let text = serde_json::to_string(&packet).unwrap();
    assert_eq!(serde_json::from_str::<TaskPacket>(&text).unwrap(), packet);
    let receipt = receipt();
    let text = serde_json::to_string(&receipt).unwrap();
    assert_eq!(serde_json::from_str::<ResultReceipt>(&text).unwrap(), receipt);
    validate_result_receipt(&receipt, Some(&packet)).unwrap();
}

#[test]
fn depth_one_is_the_limit() {
    assert_eq!(enforce_delegation_depth(ORCHESTRATOR_DEPTH), Ok(1));
    for depth in [1, 2, u8::MAX] {
        let err = enforce_delegation_depth(depth).unwrap_err();
        assert_eq!(err.code(), "delegation_depth_exceeded");
        assert!(err.is_forbidden());
    }
}

#[test]
fn workers_may_not_claim_orchestrator_or_outward_capabilities() {
    let grant = CapabilityGrant::WORKER_DEFAULT;
    assert_eq!(
        enforce_worker_capabilities(ExecutionRole::Orchestrator, &grant),
        Err(DelegationError::RoleNotAllowed(ExecutionRole::Orchestrator))
    );
    for (name, grant) in [
        ("merge", CapabilityGrant { merge: true, ..grant }),
        ("publish", CapabilityGrant { publish: true, ..grant }),
        ("delegate", CapabilityGrant { delegate: true, ..grant }),
    ] {
        assert_eq!(
            enforce_worker_capabilities(ExecutionRole::Worker, &grant),
            Err(DelegationError::CapabilityNotAllowed(name))
        );
    }
    enforce_worker_capabilities(ExecutionRole::Worker, &grant).unwrap();
}

#[test]
fn packet_validation_rejects_escalation_and_bad_bounds() {
    let mut p = packet();
    p.worker_role = ExecutionRole::Orchestrator;
    assert_eq!(validate_task_packet(&p).unwrap_err().code(), "execution_role_not_allowed");

    let mut p = packet();
    p.constraints.delegate = true;
    assert_eq!(validate_task_packet(&p), Err(DelegationError::CapabilityNotAllowed("delegate")));

    let mut p = packet();
    p.constraints.publish = true;
    assert_eq!(validate_task_packet(&p), Err(DelegationError::CapabilityNotAllowed("publish")));

    let mut p = packet();
    p.constraints.capabilities.merge = true;
    assert_eq!(validate_task_packet(&p), Err(DelegationError::CapabilityNotAllowed("merge")));

    let mut p = packet();
    p.version = DELEGATION_CONTRACT_VERSION + 1;
    assert_eq!(validate_task_packet(&p).unwrap_err().code(), "unsupported_contract_version");

    for bad in ["../escape", "/abs", "C:/abs", "a/../../b"] {
        let mut p = packet();
        p.scope.write_paths = vec![bad.into()];
        assert_eq!(validate_task_packet(&p).unwrap_err().code(), "invalid_task_packet", "{bad}");
    }

    let mut p = packet();
    p.budget.max_attempts = MAX_ATTEMPTS + 1;
    assert!(validate_task_packet(&p).is_err());
    let mut p = packet();
    p.budget.timeout_seconds = 0;
    assert!(validate_task_packet(&p).is_err());
    let mut p = packet();
    p.task_id = "has space".into();
    assert!(validate_task_packet(&p).is_err());
    let mut p = packet();
    p.scope.base_sha = Some("not-hex".into());
    assert!(validate_task_packet(&p).is_err());
    let mut p = packet();
    p.objective = " ".into();
    assert!(validate_task_packet(&p).is_err());
}

#[test]
fn unknown_packet_fields_are_rejected() {
    let mut value = serde_json::to_value(packet()).unwrap();
    value["constraints"]["capabilities"]["admin"] = json!(true);
    assert!(serde_json::from_value::<TaskPacket>(value).is_err());
}

#[test]
fn receipt_must_match_its_packet() {
    let packet = packet();
    let mut r = receipt();
    r.task_id = "task-2".into();
    assert_eq!(validate_result_receipt(&r, Some(&packet)).unwrap_err().code(), "invalid_result_receipt");

    let mut r = receipt();
    r.changed_paths = vec!["web/index.html".into()];
    assert!(validate_result_receipt(&r, Some(&packet)).is_err());
    validate_result_receipt(&r, None).unwrap();

    let mut r = receipt();
    r.attempt = 3;
    assert!(validate_result_receipt(&r, Some(&packet)).is_err());

    let mut r = receipt();
    r.status = ReceiptStatus::Blocked;
    assert!(validate_result_receipt(&r, None).is_err());
    r.blockers = vec!["needs delegation; returned to parent".into()];
    validate_result_receipt(&r, None).unwrap();
}

#[test]
fn capability_grant_fields_default_to_denied_individually() {
    let grant: CapabilityGrant = serde_json::from_value(json!({"read": true})).unwrap();
    assert_eq!(grant, CapabilityGrant { read: true, ..CapabilityGrant::NONE });
}

#[test]
fn packet_isolation_and_read_only_follow_its_constraints() {
    let mut packet = packet();
    assert!(packet.requires_worktree());
    assert!(!packet.is_read_only());
    packet.scope.write_paths.clear();
    assert!(packet.is_read_only(), "no write paths means read-only");
    let mut no_edit = packet.clone();
    no_edit.constraints.capabilities.edit = false;
    assert!(no_edit.is_read_only());
    packet.constraints.isolation = TaskIsolation::None;
    assert!(!packet.requires_worktree());
}

#[test]
fn grant_must_equal_packet_capabilities() {
    let packet = packet();
    let grant = CapabilityGrant::WORKER_DEFAULT;
    assert_eq!(check_grant_matches_packet(&grant, None), Ok(()));
    assert_eq!(check_grant_matches_packet(&grant, Some(&packet)), Ok(()));
    let narrower = CapabilityGrant { edit: false, ..grant };
    let err = check_grant_matches_packet(&narrower, Some(&packet)).unwrap_err();
    assert_eq!(err.code(), "invalid_task_packet");
}
