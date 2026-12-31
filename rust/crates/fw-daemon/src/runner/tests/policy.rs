use super::*;

#[test]
fn refill_denial_precedes_claim_and_parent_creation() {
    let root = temp_root("refill-denied");
    let stub = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    svc.managed_policy_path = root.join("policy.json");
    let mut ledger = crate::backlog::Ledger::open(&root).unwrap();
    let id = ledger
        .upsert(&crate::backlog::Entry {
            repo: "repo".into(),
            title: "task".into(),
            ..Default::default()
        })
        .unwrap();
    let before = svc.list_threads().unwrap();
    for (policy, expected) in [
        (
            r#"{"schema_version":1,"organization":"Org","limits":{"denied_providers":["claude"]}}"#,
            crate::managed::DENIED,
        ),
        ("{bad", crate::managed::UNAVAILABLE),
    ] {
        fs::write(&svc.managed_policy_path, policy).unwrap();
        let outcome = ledger.refill(&mut Default::default(),
            &id,
            |_| panic!("unexpected claim"),
            &svc,
            "claude",
            ("sonnet", None),
            "unclaimed",
        );
        assert_eq!(outcome.unwrap(), expected);
        assert_eq!(svc.list_threads().unwrap(), before);
        assert!(stub.recorded_runs().is_empty());
    }
}

#[test]
fn live_delegate_dispatch_checks_managed_and_parent_modes_before_starting() {
    let root = temp_root("fw-runner-managed-ceiling");
    let stub = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    svc.managed_policy_path = root.join("policy.json");
    let now = Utc::now();
    let parent = "parent-modes";
    svc.create_thread(
        NewThread {
            id: Some(parent.into()),
            title: "Parent".into(),
            provider: "claude".into(),
            model: "claude-opus-4-6".into(),
            project_id: None,
        },
        now,
    )
    .unwrap();
    let sidecar = root.join("sessions/permission-ceilings/parent-modes.json");
    let set_parent = |mode: PermissionMode| {
        fs::write(
            &sidecar,
            serde_json::json!({"schema_version": 1, "permission_ceiling": mode}).to_string(),
        )
        .unwrap();
    };
    fs::write(
        &svc.managed_policy_path,
        r#"{"schema_version":1,"organization":"Example","limits":{"max_runtime_mode":"auto-accept-edits"}}"#,
    )
    .unwrap();

    set_parent(PermissionMode::FullAccess);
    let mut request = delegate_request("child-modes", parent);
    request.permission_mode = Some(PermissionMode::Auto);
    assert!(matches!(
        svc.create_delegate(request.clone(), now),
        Err(ServiceError::RuntimeModeCeiling)
    ));
    assert!(matches!(
        svc.get_delegate("child-modes"),
        Err(ServiceError::NotFound(_))
    ));
    assert!(stub.recorded_runs().is_empty());

    request.permission_mode = Some(PermissionMode::AutoAcceptEdits);
    let (_, accepted) = svc.create_delegate(request, now).unwrap();
    assert_eq!(accepted.env["FW_PERMISSION_MODE"], "auto_accept_edits");
    assert_eq!(accepted.env["FW_MCP_TOOL_PROFILE"], "implementation");

    set_parent(PermissionMode::ReadOnly);
    let mut request = delegate_request("child-plan", parent);
    request.permission_mode = Some(PermissionMode::Supervised);
    request.parent_permission_ceiling = Some(PermissionMode::FullAccess);
    let (_, planned) = svc.create_delegate(request, now).unwrap();
    assert_eq!(planned.env["FW_PERMISSION_MODE"], "read_only");
    assert_eq!(planned.env["FW_MCP_TOOL_PROFILE"], "research");

    fs::write(
        &svc.managed_policy_path,
        r#"{"schema_version":1,"organization":"Org","limits":{"allowed_providers":["colab"]}}"#,
    )
    .unwrap();
    let request = delegate_request("denied-provider", parent);
    assert!(matches!(
        svc.create_delegate(request, now),
        Err(ServiceError::ManagedProviderDenied)
    ));
    assert!(matches!(
        svc.get_delegate("denied-provider"),
        Err(ServiceError::NotFound(_))
    ));

    fs::write(&svc.managed_policy_path, "{bad policy").unwrap();
    let request = delegate_request("child-malformed-policy", parent);
    assert!(matches!(
        svc.create_delegate(request, now),
        Err(ServiceError::Unavailable("managed_policy_unavailable"))
    ));
    assert_eq!(stub.recorded_runs().len(), 2);
    let _ = fs::remove_dir_all(&root);
}
