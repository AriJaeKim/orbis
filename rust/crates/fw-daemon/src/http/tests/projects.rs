#[test]
fn project_ownership_survives_bridge_changes_and_both_deletion_directions() {
    use crate::live_routes::{LiveServices, LocalServiceStatus, ServiceProbeBackend};
    struct Online;
    impl ServiceProbeBackend for Online {
        fn probe_services(&self) -> std::collections::BTreeMap<String, LocalServiceStatus> {
            [(
                "t3_code".into(),
                LocalServiceStatus {
                    up: true,
                    port: 3773,
                    latency_ms: None,
                },
            )]
            .into()
        }
    }
    let (root, svc, _) = session_harness();
    let mut live = LiveServices::new().with_service_prober(Arc::new(Online));
    live.bridge_userdata = Some(root.clone());
    let db = rusqlite::Connection::open(root.join("statev2.sqlite")).unwrap();
    db.execute_batch(r#"
            CREATE TABLE projection_projects(project_id,title,workspace_root,deleted_at,archived_at);
            INSERT INTO projection_projects VALUES('p','Demo','root',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
            INSERT INTO orchestration_v2_projection_threads VALUES('mcp:1','Remote','p',1,'{}',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_runs(run_id,thread_id,status,ordinal,completed_at);
            CREATE TABLE orchestration_v2_projection_messages(message_id,thread_id,role,created_at,payload_json);
            INSERT INTO orchestration_v2_projection_messages VALUES('msg','mcp:1','user',1,'{"text":"hello"}');
            CREATE TABLE orchestration_v2_projection_subagents(subagent_id,thread_id,status,updated_at,payload_json,child_thread_id,completed_at);
        "#).unwrap();
    let docs = DesignDocStore::new(&root);
    let send = |method, path, data: Value| {
        let bytes = if data.is_null() {
            vec![]
        } else {
            serde_json::to_vec(&data).unwrap()
        };
        let response = route_full(
            &json_request(method, path, &auth(&format!("Bearer {TOKEN}")), &bytes),
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                sessions: Some(&svc),
                design_docs: Some(&docs),
                live_services: Some(&live),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        );
        assert!(
            response.status < 300,
            "{method} {path} {:?}",
            body(&response)
        );
        body(&response)
    };
    let project = "/v1/projects/demo";
    let threads = "/v1/integrations/t3/threads";
    let external = "/v1/threads/t3%3Amcp%3A1";
    let created = send("POST", "/v1/projects", json!({"id":"demo","name":"Demo"}));
    let native = created["project"]["mainThreadId"].clone();
    let appoint = |id: Value| {
        send("PATCH", project, json!({"orchestrator_thread_id":id}));
        let saved = send("GET", project, Value::Null);
        assert_eq!(saved["project"]["orchestrator_thread_id"], id);
        assert_eq!(saved["project"]["mainThreadId"], id);
    };
    appoint(Value::Null);
    appoint(native);
    appoint(json!("t3:mcp:1"));
    send(
        "PATCH",
        external,
        json!({"title":"Local","pinned":true,"archived":true}),
    );
    let list = || send("GET", threads, Value::Null)["threads"].clone();
    let row = &list()[0];
    assert_eq!(row["title"], "Local");
    assert_eq!(row["project_id"], "demo");
    assert_eq!(row["pinned"], true);
    assert_eq!(row["archived"], true);
    send("PATCH", external, json!({"archived":false}));
    db.execute(r#"INSERT INTO orchestration_v2_projection_messages VALUES('new','mcp:1','assistant',2,'{"text":"later"}')"#,[]).unwrap();
    let detail = "/v1/integrations/t3/threads/mcp%3A1";
    assert_eq!(
        send("GET", detail, Value::Null)["messages"][1]["content"],
        "later"
    );
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET deleted_at=1",
        [],
    )
    .unwrap();
    assert_eq!(list()[0]["detached"], true);
    let saved = send("GET", "/v1/integrations/t3/threads/mcp%3A1", Value::Null);
    assert_eq!(saved["messages"][0]["content"], "hello");
    assert_eq!(saved["messages"][1]["content"], "later");
    assert_eq!(
        send("GET", project, Value::Null)["project"]["mainThreadId"],
        "t3:mcp:1"
    );
    send("DELETE", external, Value::Null);
    db.execute(
        "UPDATE orchestration_v2_projection_threads SET deleted_at=NULL",
        [],
    )
    .unwrap();
    assert_eq!(list(), json!([]));
    assert!(send("GET", project, Value::Null)["project"]["orchestrator_thread_id"].is_null());
}

#[test]
fn project_rules_and_project_crud_auth_and_persistence() {
    let (root, svc, _) = session_harness();
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |method, path, authorization, data: Value| {
        let docs = DesignDocStore::new(&root);
        let bytes = if data.is_null() {
            vec![]
        } else {
            serde_json::to_vec(&data).unwrap()
        };
        route_full(
            &json_request(method, path, authorization, &bytes),
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                sessions: Some(&svc),
                design_docs: Some(&docs),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let list = "/v1/projects";
    let item = "/v1/projects/demo";
    let rules = "/v1/projects/demo/rules";
    assert_eq!(send("GET", rules, "", Value::Null).status, 401);
    let row = json!({"rules":[{"enabled":true,"text":"Run tests"}],
                "id":"demo","name":"Demo","priority":2,"queue":[{"title":"Check"}],
                "docs":[{"title":"Notes","body":"x".repeat(300_000)}],"target":{"provider":"custom","model":"example","effort":"high"},
                "designDoc":[{"q":"Where?","a":"desktop"}],"milestones":[{"title":"Plan"}]});
    for (method, path) in [
        ("GET", list),
        ("POST", list),
        ("PATCH", item),
        ("DELETE", item),
    ] {
        assert_eq!(send(method, path, "", Value::Null).status, 401);
    }
    for bad in [
        json!({"id":"../bad","name":"Demo"}),
        json!({"id":"demo","name":"Demo","queue":[null]}),
        json!({"id":"demo","name":"Demo","target":{}}),
    ] {
        assert_eq!(send("POST", list, &hdr, bad).status, 400);
    }
    assert_eq!(
        send(
            "POST",
            list,
            &hdr,
            json!({"id":"demo","name":"Demo","workspace":"unknown"})
        )
        .status,
        403
    );
    assert_eq!(
        send(
            "POST",
            list,
            &hdr,
            json!({"id":"demo","name":"Demo","goal":"x".repeat(projects::LIMIT)})
        )
        .status,
        413
    );
    let created = send("POST", list, &hdr, row.clone());
    assert_eq!(created.status, 201, "{:?}", body(&created));
    assert_eq!(send("POST", list, &hdr, row.clone()).status, 409);
    let response = send("GET", rules, &hdr, Value::Null);
    assert_eq!(response.status, 200);
    assert_eq!(
        body(&response),
        json!({"active_rules":crate::project_rules::section(&row)})
    );
    assert!(body(&response).to_string().len() < 256 * 1024);
    let thread = svc
        .get_thread(body(&created)["project"]["mainThreadId"].as_str().unwrap())
        .unwrap();
    assert_eq!(thread.project_id.as_deref(), Some("demo"));
    assert_eq!(
        thread.role.as_deref(),
        Some(crate::threads::PROJECT_FEED_ROLE)
    );
    assert_eq!(
        body(&created)["project"]["orchestrator_thread_id"],
        thread.id
    );
    assert_eq!(
        send(
            "PATCH",
            item,
            &hdr,
            json!({"orchestrator_thread_id":"other"})
        )
        .status,
        400
    );
    let mut legacy = body(&created)["project"].clone();
    legacy
        .as_object_mut()
        .unwrap()
        .remove("orchestrator_thread_id");
    std::fs::write(root.join("projects.json"), json!([legacy]).to_string()).unwrap();
    for _ in 0..2 {
        assert_eq!(
            body(&send("GET", list, &hdr, Value::Null))["projects"][0]["orchestrator_thread_id"],
            thread.id
        );
    }
    assert_eq!(
        projects::read_projects(&root.join("projects.json")).unwrap()[0]["orchestrator_thread_id"],
        thread.id
    );
    assert!(
        DesignDocStore::new(&root)
            .get("demo")
            .unwrap()
            .content
            .contains("Answer: desktop")
    );
    assert_eq!(
        send(
            "PATCH",
            item,
            &hdr,
            json!({"priority":1,"expectedRevision":1})
        )
        .status,
        200
    );
    assert_eq!(
        send(
            "PATCH",
            item,
            &hdr,
            json!({"priority":3,"expectedRevision":1})
        )
        .status,
        409
    );
    let saved = body(&send("GET", "/v1/projects", &hdr, Value::Null));
    let p = &saved["projects"][0];
    assert_eq!(p["priority"], 1);
    assert_eq!(p["docs"][0], row["docs"][0]);
    assert_eq!(p["timeline"], row["milestones"]);
    assert!(p.get("designDoc").is_none());
    for key in ["queue", "target"] {
        assert_eq!(p[key], row[key]);
    }
    assert_eq!(
        send(
            "PATCH",
            item,
            &hdr,
            json!({"assigned_providers":["Claude","agy"]})
        )
        .status,
        200
    );
    let saved = body(&send("GET", "/v1/projects", &hdr, Value::Null));
    assert_eq!(
        saved["projects"][0]["providers"],
        json!(["claude", "gemini"])
    );
    assert_eq!(
        send("PATCH", item, &hdr, json!({"providers":["codex",null]})).status,
        400
    );
    let saved = body(&send("GET", "/v1/projects", &hdr, Value::Null));
    assert_eq!(
        saved["projects"][0]["providers"],
        json!(["claude", "gemini"])
    );
    assert_eq!(
        send("PATCH", item, &hdr, json!({"target":null})).status,
        200
    );
    let saved = body(&send("GET", "/v1/projects", &hdr, Value::Null));
    assert!(saved["projects"][0].get("providers").is_none());
    assert_eq!(send("DELETE", item, &hdr, Value::Null).status, 200);
    assert_eq!(send("GET", item, &hdr, Value::Null).status, 404);
}

#[test]
fn rag_policy_post_saves_atomically_and_rejects_invalid_sources_without_changes() {
    use crate::storage::tests::RedirectFixture;
    use std::path::Path;
    let fixture = RedirectFixture::new("rag-policy-source-update");
    let store = RagPolicyStore::new(&fixture.root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                rag_policy: Some(&store),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let url = "/v1/rag/policy";
    let (base, drive_root) = if cfg!(windows) {
        (r"C:\workspace", r"C:\")
    } else {
        ("/workspace", "/")
    };
    let root = Path::new(base).join("demo");
    let excluded = Path::new(base).join("demo-private");
    let update = |roots, exclusions| json!({"pc_roots": roots, "excluded_paths": exclusions});
    let valid = update(
        vec![root.to_str().unwrap()],
        vec![excluded.to_str().unwrap()],
    );
    let request = |payload: &Value| send(&post(url, &hdr, &serde_json::to_vec(payload).unwrap()));
    assert_eq!(send(&post(url, "", b"{}")).status, 401);
    assert_eq!(send(&get(url, "")).status, 401);
    // Preserve existing non-source fields while changing paths.
    let mut put = post(url, &hdr, br#"{"rag_auto_inject":false}"#);
    put.splice(..5, b"PUT ".iter().copied());
    assert_eq!(send(&put).status, 200);
    let first = request(&valid);
    assert_eq!(first.status, 200, "{:?}", body(&first));
    assert_eq!(body(&first)["policy"]["pc_roots"], valid["pc_roots"]);
    assert_eq!(body(&first)["policy"]["rag_auto_inject"], false);
    let second = request(&update(vec![], vec![excluded.to_str().unwrap()]));
    assert_eq!(second.status, 200);
    assert_eq!(request(&valid).status, 200);
    let saved = std::fs::read(store.policy_path()).unwrap();
    let before = std::fs::read_dir(&fixture.root).unwrap().count();
    let private = Path::new(base).join(".ssh").join("files");
    let nested = excluded.join("nested");
    let traversal = root.join("..").join("nested");
    let redirect = fixture.link.join("nested");
    let too_long = root.join("x".repeat(512));
    for (bad_path, code) in [
        (drive_root, "invalid_pc_path"),
        ("relative/path", "invalid_pc_path"),
        ("bad\0path", "invalid_pc_path"),
        (traversal.to_str().unwrap(), "invalid_pc_path"),
        (redirect.to_str().unwrap(), "invalid_pc_path"),
        (private.to_str().unwrap(), "blocked_pc_root"),
        (nested.to_str().unwrap(), "blocked_pc_root"),
        (too_long.to_str().unwrap(), "pc_path_too_long"),
    ] {
        let response = request(&update(vec![bad_path], vec![excluded.to_str().unwrap()]));
        assert_eq!(response.status, 400);
        assert_eq!(body(&response)["error"]["code"], code);
        assert_eq!(std::fs::read(store.policy_path()).unwrap(), saved);
    }
    let root = root.to_str().unwrap();
    for (payload, code) in [
        (update(vec![root; 33], vec![]), "too_many_pc_roots"),
        (
            update(vec![], vec![excluded.to_str().unwrap(); 65]),
            "too_many_excluded_paths",
        ),
        (
            update(vec![], vec![fixture.link.to_str().unwrap()]),
            "invalid_pc_path",
        ),
        (
            json!({"pc_roots": [], "excluded_paths": [], "extra": true}),
            "invalid_request",
        ),
    ] {
        let response = request(&payload);
        assert_eq!(response.status, 400);
        assert_eq!(body(&response)["error"]["code"], code);
    }
    assert_eq!(std::fs::read(store.policy_path()).unwrap(), saved);
    assert_eq!(std::fs::read_dir(&fixture.root).unwrap().count(), before);
    assert_eq!(
        body(&send(&get(url, &hdr)))["policy"]["excluded_paths"],
        valid["excluded_paths"]
    );
}

#[test]
fn projects_respect_file_visibility() {
    let (root, svc, _) = session_harness();
    let mut roots = crate::workspace_routes::WorkspaceRoots::new();
    roots.insert("demo", root.clone());
    let docs = DesignDocStore::new(&root);
    let policy = RagPolicyStore::new(&root);
    let hdr = auth(&format!("Bearer {TOKEN}"));
    let send = |raw: &[u8]| {
        route_full(
            raw,
            &Snapshot {
                status: &status().into(),
                providers: &providers(),
            },
            RouteServices {
                sessions: Some(&svc),
                design_docs: Some(&docs),
                workspace_roots: Some(&roots),
                rag_policy: Some(&policy),
                ..Default::default()
            },
            Some(&bearer()),
            &T3QuotaConfig::default(),
            at(NOW),
        )
    };
    let list = get("/v1/projects", &hdr);
    assert_eq!(body(&send(&list))["roots"], json!(["demo"]));
    let rules = json!({"allowed_roots":[],"blocked_paths":[root],"blocked_globs":[]});
    std::fs::write(root.join("file-policy.json"), rules.to_string()).unwrap();
    assert_eq!(body(&send(&list))["roots"], json!([]));
    let data = br#"{"name":"Demo","id":"demo","workspace":"demo"}"#;
    assert_eq!(send(&post("/v1/projects", &hdr, data)).status, 403);
    for (mode, expected) in [
        ("specific", json!([])),
        ("exclusions", json!([])),
        ("full_access", json!(["demo"])),
    ] {
        let mut saved = rules.clone();
        saved["mode"] = json!(mode);
        std::fs::write(root.join("file-policy.json"), saved.to_string()).unwrap();
        assert_eq!(body(&send(&list))["roots"], expected);
    }
}

#[test]
fn projects_reject_redirected_parent() {
    let fixture = crate::storage::tests::RedirectFixture::new("project-redirect");
    let docs = DesignDocStore::new(&fixture.link);
    let response = route_with_design_docs(
        &get("/v1/projects", &auth(&format!("Bearer {TOKEN}"))),
        &Snapshot {
            status: &status().into(),
            providers: &providers(),
        },
        Some(&docs),
        Some(&bearer()),
        at(NOW),
    );
    assert_eq!(response.status, 500);
    assert!(!fixture.target.join("projects.json").exists());
}
