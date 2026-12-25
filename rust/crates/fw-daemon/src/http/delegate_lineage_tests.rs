#[test]
fn delegate_lineage_enforces_depth_one_and_worker_grants() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let create = |extra: serde_json::Value| {
        let mut req = json!({
            "parent_thread_id": "main-console", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "one task",
        });
        req.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        send_session(Some(&svc), &post("/v1/delegates", &hdr, req.to_string().as_bytes()))
    };
    let packet = json!({
        "version": 1, "task_id": "task-9", "objective": "Fix the parser",
        "scope": {"project": "fleet-watch", "write_paths": ["rust"]},
        "constraints": {"isolation": "none"},
    });
    let first = create(json!({"seat_id": "seat-a", "task_packet": packet}));
    assert_eq!(first.status, 201, "{:?}", body(&first));
    let delegate = &body(&first)["delegate"];
    assert_eq!(delegate["execution_role"], "worker");
    assert_eq!(delegate["delegation_depth"], 1);
    assert_eq!(delegate["root_task_id"], "task-9");
    assert_eq!(delegate["capability_grant"]["delegate"], false);
    let id = delegate["id"].as_str().unwrap().to_owned();
    let list = send_session(Some(&svc), &get("/v1/threads", &hdr));
    assert!(body(&list)["threads"].as_array().unwrap().iter().any(|row|
        row["id"] == format!("delegate:{id}") && row["parent_thread_id"] == "main-console"));
    let host = json!(crate::host_label::local());
    assert_eq!(delegate["host_name"], host);
    assert!(body(&list)["threads"].as_array().unwrap().iter().all(|row| row["host_name"] == host));
    for path in ["/v1/threads/main-console", "/v1/delegates", &format!("/v1/delegates/{id}")] {
        let reply = body(&send_session(Some(&svc), &get(path, &hdr)));
        let row = reply.get("thread").or(reply.get("delegate")).unwrap_or(&reply["delegates"][0]);
        assert_eq!(row["host_name"], host, "{path}");
    }
    let stored = svc.get_delegate(&id).unwrap();
    assert_eq!(stored.task_packet.as_ref().map(|p| p.task_id.as_str()), Some("task-9"));
    assert_eq!(stored.seat_id.as_deref(), Some("seat-a"));
    let runs = stub.recorded_runs().len();

    let rejected = [
        (json!({"parent_run_id": id}), 403, "delegation_depth_exceeded"),
        (json!({"parent_run_id": "del-missing"}), 400, "unknown_parent_run"),
        (json!({"execution_role": "orchestrator"}), 403, "execution_role_not_allowed"),
        (json!({"capability_grant": {"read": true, "merge": true}}), 403, "capability_not_allowed"),
        (json!({"capability_grant": {"read": true, "publish": true}}), 403, "capability_not_allowed"),
        (json!({"capability_grant": {"read": true, "delegate": true}}), 403, "capability_not_allowed"),
        (
            json!({"task_packet": {"version": 1, "task_id": "t", "objective": "x",
                "worker_role": "orchestrator"}}),
            403,
            "execution_role_not_allowed",
        ),
        (json!({"task_packet": {"version": 9, "task_id": "t", "objective": "x"}}), 400, "unsupported_contract_version"),
    ];
    for (extra, status, code) in rejected {
        let res = create(extra.clone());
        assert_eq!(res.status, status, "{extra}");
        assert_eq!(body(&res)["error"]["code"], code, "{extra}");
    }
    assert_eq!(stub.recorded_runs().len(), runs, "rejected requests never dispatch");
}

#[test]
fn delegate_lineage_reads_the_caller_run_header() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let create = |extra_hdr: &str, extra: serde_json::Value| {
        let mut req = json!({
            "parent_thread_id": "main-console", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "one task",
        });
        req.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let headers = format!("{hdr}{extra_hdr}");
        send_session(Some(&svc), &post("/v1/delegates", &headers, req.to_string().as_bytes()))
    };
    let first = create("", json!({}));
    assert_eq!(first.status, 201, "{:?}", body(&first));
    let worker = body(&first)["delegate"]["id"].as_str().unwrap().to_owned();
    let runs = stub.recorded_runs().len();
    let packet = |isolation: &str, caps: serde_json::Value| json!({
        "version": 1, "task_id": "task-h", "objective": "Fix it",
        "scope": {"write_paths": ["rust"]},
        "constraints": {"isolation": isolation, "capabilities": caps},
    });
    let edit = json!({"read": true, "edit": true, "test": true});
    let rejected = [
        // A worker that omits parent_run_id is still its own run's child.
        (format!("X-FW-Run-Id: {worker}\r\n"), json!({}), 403, "delegation_depth_exceeded"),
        (
            format!("x-fw-run-id: {worker}\r\n"),
            json!({"parent_run_id": "del-other"}),
            400,
            "parent_run_id_mismatch",
        ),
        ("X-FW-Run-Id: ../x\r\n".into(), json!({}), 400, "invalid_caller_run_id"),
        (
            format!("X-FW-Run-Id: {worker}\r\nX-FW-Run-Id: {worker}\r\n"),
            json!({}),
            400,
            "duplicate_fw_run_id",
        ),
        (
            String::new(),
            json!({"task_packet": packet("worktree", edit.clone()), "isolation": "none"}),
            400,
            "task_packet_requires_worktree_isolation",
        ),
        (
            String::new(),
            json!({"task_packet": packet("worktree", edit.clone()), "worktree": "C:/elsewhere"}),
            400,
            "task_packet_requires_worktree_isolation",
        ),
        (
            String::new(),
            json!({"task_packet": packet("none", edit), "capability_grant": {"read": true}}),
            400,
            "capability_grant_mismatch",
        ),
    ];
    for (extra_hdr, extra, status, code) in rejected {
        let res = create(&extra_hdr, extra.clone());
        assert_eq!(res.status, status, "{extra_hdr:?} {extra}");
        assert_eq!(body(&res)["error"]["code"], code, "{extra_hdr:?} {extra}");
    }
    assert_eq!(stub.recorded_runs().len(), runs, "rejected requests never dispatch");
}

#[test]
fn delegate_lineage_packet_sets_isolation_and_read_only_mode() {
    use crate::runner::PermissionMode;
    let (_, svc, _) = session_harness();
    let run = |packet: serde_json::Value| {
        let mut input: CreateDelegateBody = serde_json::from_value(json!({
            "parent_thread_id": "main-console", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "one task",
            "permission_mode": "full_access", "task_packet": packet,
        }))
        .unwrap();
        let pending = delegate_lineage::resolve(&svc, &input, None)
            .unwrap_or_else(|r| panic!("resolve failed: {}", r.status));
        pending.enforce_on(&mut input).unwrap_or_else(|r| panic!("enforce failed: {}", r.status));
        input
    };
    let writer = run(json!({
        "version": 1, "task_id": "t", "objective": "x", "scope": {"write_paths": ["rust"]},
    }));
    assert_eq!(writer.isolation.as_deref(), Some("worktree"), "packet worktree is provisioned");
    assert_eq!(writer.permission_mode, Some(PermissionMode::FullAccess));
    let no_paths = run(json!({
        "version": 1, "task_id": "t", "objective": "x",
        "constraints": {"isolation": "none"},
    }));
    assert_eq!(no_paths.isolation, None);
    assert_eq!(no_paths.permission_mode, Some(PermissionMode::ReadOnly), "no write_paths is read-only");
    let no_edit = run(json!({
        "version": 1, "task_id": "t", "objective": "x",
        "constraints": {"isolation": "none", "capabilities": {"read": true}},
    }));
    assert_eq!(no_edit.permission_mode, Some(PermissionMode::ReadOnly), "no edit grant is read-only");
}

#[test]
fn an_output_schema_is_checked_before_dispatch_and_reported_on_the_run() {
    let (_, svc, stub) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let create = |schema: serde_json::Value, extra: serde_json::Value| {
        let mut req = json!({
            "parent_thread_id": "main-console", "provider": "codex",
            "model": "gpt-5.3-codex", "prompt": "one task", "output_schema": schema,
        });
        req.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        send_session(Some(&svc), &post("/v1/delegates", &hdr, req.to_string().as_bytes()))
    };
    let bad = json!({"type": "object", "properties": {"name": {"type": "string", "pattern": "^a"}}});
    let refused = create(bad, json!({}));
    assert_eq!(refused.status, 400);
    assert_eq!(body(&refused)["error"]["code"], "output_schema_unsupported");
    assert_eq!(body(&refused)["error"]["path"], "$.properties.name.pattern");
    assert!(stub.recorded_runs().is_empty());

    let schema = json!({"type": "object", "required": ["count"]});
    let created = create(schema, json!({"id": "del-shaped"}));
    assert_eq!(created.status, 201, "{:?}", body(&created));
    let read = |id: &str| body(&send_session(Some(&svc), &get(&format!("/v1/delegates/{id}"), &hdr)));
    let pending = read("del-shaped");
    assert_eq!(pending["structured_output"]["status"], "pending");
    assert!(pending["structured_output"]["schema_valid"].is_null());
    stub.finish_success("del-shaped", "{\"count\": 3}").unwrap();
    assert_eq!(read("del-shaped")["structured_output"]["status"], "valid");
    assert_eq!(read("del-shaped")["structured_output"]["value"], json!({"count": 3}));

    let plain = create(json!(null), json!({"id": "del-plain"}));
    assert_eq!(plain.status, 201, "{:?}", body(&plain));
    let plain = read("del-plain");
    assert!(plain.get("structured_output").is_none() && plain.get("provider_outage").is_none());
}
