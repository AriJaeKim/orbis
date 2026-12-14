use super::*;

#[test]
fn validate_isolation_accepts_worktree_mode_and_rejects_bad_combinations() {
    assert_eq!(validate_isolation(None, None, None, false).unwrap(), None);
    assert_eq!(
        validate_isolation(Some("none"), None, None, true).unwrap(),
        None
    );
    assert_eq!(
        validate_isolation(Some("worktree"), Some("main"), Some("C:/repo"), false).unwrap(),
        Some(WorktreeIsolation {
            base_branch: Some("main".into()),
            repo_path: Some("C:/repo".into()),
        })
    );
    assert!(
        validate_isolation(Some("worktree"), None, None, false)
            .unwrap()
            .is_some()
    );
    for (isolation, base, repo, explicit) in [
        (None, Some("main"), None, false),
        (Some("none"), None, Some("C:/repo"), false),
        (Some("worktree"), None, None, true),
        (Some("worktree"), Some("--upload-pack=x"), None, false),
        (Some("worktree"), None, Some("  "), false),
        (Some("worktree"), None, Some("C:/repo\n"), false),
        (Some("container"), None, None, false),
    ] {
        assert!(
            matches!(
                validate_isolation(isolation, base, repo, explicit),
                Err(ServiceError::InvalidInput(_))
            ),
            "{isolation:?} {base:?} {repo:?} {explicit}"
        );
    }
}

#[test]
fn isolated_delegate_runs_in_a_provisioned_worktree() {
    let root = temp_root("fw-runner-isolated");
    let stub = Arc::new(StubAgentRunner::new());
    let mut svc = SessionService::new(ThreadStore::open(&root).unwrap(), stub.clone());
    parent_thread(&svc, "p-iso");
    let isolation = WorktreeIsolation {
        base_branch: Some("main".into()),
        repo_path: None,
    };

    // No worktree manager configured: 503-style Unavailable, nothing persisted.
    let err = svc
        .create_delegate_isolated(
            delegate_request("d-none", "p-iso"),
            Some(isolation.clone()),
            None,
            None,
            Utc::now(),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        ServiceError::Unavailable("worktree_isolation_unavailable")
    ));
    assert!(svc.get_delegate("d-none").is_err());

    let fake = Arc::new(FakeWorktrees::default());
    svc.set_worktree_provisioner(Some(fake.clone()));
    let (run, plan, provisioned) = svc
        .create_delegate_isolated(
            delegate_request("d-iso", "p-iso"),
            Some(isolation.clone()),
            None,
            None,
            Utc::now(),
        )
        .unwrap();
    let provisioned = provisioned.expect("provisioned worktree");
    assert_eq!(provisioned.id, "d-iso");
    assert_eq!(provisioned.branch, "fw-delegate/d-iso");
    assert_eq!(provisioned.path, "C:/wt/d-iso");
    assert_eq!(run.worktree.as_deref(), Some("C:/wt/d-iso"));
    assert_eq!(plan.cwd, Some(PathBuf::from("C:/wt/d-iso")));
    assert_eq!(
        fake.provisioned.lock().unwrap()[0],
        (
            "d-iso".to_owned(),
            "fw-delegate/d-iso".to_owned(),
            Some("main".to_owned()),
            None
        )
    );
    // Completion keeps the worktree for review and reports it to the parent.
    stub.finish_success("d-iso", "done").unwrap();
    assert!(fake.released.lock().unwrap().is_empty());
    assert_eq!(
        svc.wake_inbox().events_for("p-iso")[0].payload["worktree"],
        "C:/wt/d-iso"
    );

    // Generated ids also work.
    let mut anonymous = delegate_request("unused", "p-iso");
    anonymous.id = None;
    let (run, _, provisioned) = svc
        .create_delegate_isolated(anonymous, Some(isolation.clone()), None, None, Utc::now())
        .unwrap();
    assert_eq!(provisioned.unwrap().id, run.id);

    // Explicit worktree plus isolation is rejected before provisioning.
    let mut explicit = delegate_request("d-explicit", "p-iso");
    explicit.worktree = Some("C:/elsewhere".into());
    assert!(matches!(
        svc.create_delegate_isolated(explicit, Some(isolation.clone()), None, None, Utc::now()),
        Err(ServiceError::InvalidInput(_))
    ));
    // An existing delegate id is a conflict, not a second worktree.
    assert!(matches!(
        svc.create_delegate_isolated(
            delegate_request("d-iso", "p-iso"),
            Some(isolation.clone()),
            None,
            None,
            Utc::now()
        ),
        Err(ServiceError::Conflict(_))
    ));
    assert_eq!(fake.provisioned.lock().unwrap().len(), 2);

    // Provisioning failure persists nothing.
    *fake.fail.lock().unwrap() = Some(ServiceError::Conflict("branch exists".into()));
    assert!(matches!(
        svc.create_delegate_isolated(
            delegate_request("d-fail-prov", "p-iso"),
            Some(isolation.clone()),
            None,
            None,
            Utc::now()
        ),
        Err(ServiceError::Conflict(_))
    ));
    assert!(svc.get_delegate("d-fail-prov").is_err());

    // Start failure releases the freshly provisioned worktree.
    stub.set_behavior(StubBehavior::FailStart {
        message: "spawn failed".into(),
    });
    assert!(
        svc.create_delegate_isolated(
            delegate_request("d-start-fail", "p-iso"),
            Some(isolation),
            None,
            None,
            Utc::now()
        )
        .is_err()
    );
    assert_eq!(
        *fake.released.lock().unwrap(),
        vec!["d-start-fail".to_owned()]
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn project_rules_use_allowlisted_default_for_isolated_delegate() {
    let fixture = crate::worktrees::tests::TempGitFixture::new("fw-rules-isolation");
    let manager =
        crate::worktrees::WorktreeService::new(&fixture.worktree_root, &fixture.repo).unwrap();
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("repo", fixture.repo.clone());
    let mut svc = SessionService::new(
        ThreadStore::open(&fixture.base).unwrap(),
        Arc::new(StubAgentRunner::new()),
    );
    svc.set_worktree_provisioner(Some(Arc::new(manager)));
    svc.project_rules = Some(crate::project_rules::Source(fixture.base.clone(), roots));
    fs::write(
        fixture.base.join("projects.json"),
        r#"[{"id":"p","name":"Project","workspace":"repo",
            "rules":[{"enabled":true,"text":"Check formatting"}]}]"#,
    )
    .unwrap();
    parent_thread(&svc, "parent");
    let (_, plan, _) = svc
        .create_delegate_isolated(
            delegate_request("child", "parent"),
            Some(WorktreeIsolation::default()),
            None,
            None,
            Utc::now(),
        )
        .unwrap();
    assert_eq!(
        plan.stdin_prompt
            .unwrap()
            .matches("Check formatting")
            .count(),
        1
    );
}
