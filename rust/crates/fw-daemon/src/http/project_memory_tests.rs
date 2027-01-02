mod project_memory {
    use super::*;
    use fw_core::project_memory::*;

    const A: &str = "/v1/projects/a/memory";
    const B: &str = "/v1/projects/b/memory";

    fn send(svc: &SessionService, method: &str, path: &str, data: Value) -> Response {
        let bytes = if data.is_null() {
            vec![]
        } else {
            serde_json::to_vec(&data).unwrap()
        };
        send_session(
            Some(svc),
            &json_request(method, path, &auth(&format!("Bearer {TOKEN}")), &bytes),
        )
    }

    fn entry(content: &str) -> Value {
        json!({"key":"compile","category":"build","content":content,
            "evidence_ref":"src/lib.rs:8","commit_sha":"a".repeat(SHA1_LENGTH)})
    }

    #[test]
    fn auth_methods_bounds_and_strict_body() {
        let (_dir, svc, _) = session_harness();
        for (method, path) in [
            ("GET", A),
            ("POST", A),
            ("PATCH", "/v1/projects/a/memory/x"),
            ("DELETE", "/v1/projects/a/memory/x"),
        ] {
            let req = json_request(method, path, "", b"");
            assert_eq!(send_session(Some(&svc), &req).status, 401);
            assert_eq!(
                route(
                    &req,
                    &Snapshot {
                        status: &status().into(),
                        providers: &providers()
                    }
                )
                .status,
                401
            );
        }
        assert_eq!(send(&svc, "DELETE", A, Value::Null).status, 405);
        for path in [
            "/v1/projects/Bad/memory",
            "/v1/projects/../memory",
            "/v1/projects/a/memory?limit=0",
            "/v1/projects/a/memory?q=x&limit=33",
            "/v1/projects/a/memory?q=abc&q=other",
            "/v1/projects/a/memory?other=a",
        ] {
            assert_eq!(send(&svc, "GET", path, Value::Null).status, 400, "{path}");
        }
        for (field, invalid) in [
            ("category", json!("unknown")),
            ("key", json!(" ")),
            ("pinned", json!(1)),
            ("project_id", json!("b")),
            ("commit_sha", json!("not-a-hash")),
            ("evidence_ref", json!("x".repeat(MAX_EVIDENCE_BYTES + 1))),
            ("content", json!("x".repeat(MAX_CONTENT_BYTES + 1))),
        ] {
            let mut input = entry("test");
            input[field] = invalid;
            assert_eq!(send(&svc, "POST", A, input).status, 400, "{field}");
        }
        assert_eq!(
            send(&svc, "POST", A, entry(&"x".repeat(MAX_CONTENT_BYTES))).status,
            201
        );
        assert_eq!(
            send(
                &svc,
                "POST",
                A,
                entry(&"x".repeat(workspace_routes::MEMORY_BODY_BYTES))
            )
            .status,
            413
        );
    }

    #[test]
    fn project_memory_requires_signed_in_browser_and_no_worker_identity() {
        use sha2::{Digest, Sha256};
        let mut token = BearerToken::new(TOKEN).unwrap();
        let cookie = token.legacy_browser_cookie();
        let raw = format!(
            "POST /v1/prompt HTTP/1.1\r\nHost: localhost\r\nCookie: {}={cookie}\r\nContent-Length: 0\r\n\r\n",
            token.session_cookie()
        );
        let mut head = parse_head(raw.as_bytes()).ok().unwrap();
        assert!(!prompt_routes::user_input(&head, None));
        assert!(!prompt_routes::user_input(&head, Some(&token)));
        token.browser = auth::Browser::Session(Sha256::digest(cookie.as_bytes()).into());
        assert!(prompt_routes::user_input(&head, Some(&token)));
        head.fw_run_id = Some("worker");
        assert!(!prompt_routes::user_input(&head, Some(&token)));
        head.fw_run_id = None;
        head.authorization = Some("Bearer synthetic");
        assert!(!prompt_routes::user_input(&head, Some(&token)));
    }

    #[test]
    fn project_memory_task_archive_is_searchable_and_restorable_only_in_scope() {
        let (root, svc, _) = session_harness();
        let capture = crate::project_memory::routine::Capture::parse(
            Some(&root),
            "For this task, use tables",
            Some("a"),
            Some("thread"),
        )
        .unwrap();
        capture.save(1, None).unwrap();
        capture.complete().unwrap();
        let data = body(&send(&svc, "GET", &format!("{A}?q=tables"), Value::Null));
        let row = &data["routine_memory"][0];
        assert_eq!(row["status"], "archived");
        let id = row["id"].as_str().unwrap();
        let restore = |scope: &str| {
            send(
                &svc,
                "PATCH",
                &format!("{scope}/{id}"),
                json!({"restore":true}),
            )
        };
        assert_eq!(restore(B).status, 404);
        assert_eq!(restore(A).status, 200);
        assert!(
            svc.project_memory
                .preferences(Some("a"), Some("thread"))
                .contains("tables")
        );
    }

    #[test]
    fn project_memory_strict_rules_block_before_runner_start() {
        let (root, mut svc, stub) = session_harness();
        svc.project_rules = Some(crate::project_rules::Source(
            root.clone(),
            Default::default(),
        ));
        std::fs::write(
            root.join("projects.json"),
            json!([{"id":"a","name":"demo",
            "rules":[{"enabled":true,"text":"x".repeat(513)}]}])
            .to_string(),
        )
        .unwrap();
        let parent = json!({"id":"scoped","title":"Parent","provider":"codex","model":"gpt-6.2-sol","project_id":"a"});
        assert_eq!(send(&svc, "POST", "/v1/threads", parent).status, 201);
        let req = crate::runner::StartDelegateRequest {
            parent_thread_id: "scoped".into(),
            provider: "codex".into(),
            model: "gpt-6.2-sol".into(),
            prompt: "original".into(),
            ..Default::default()
        };
        assert!(svc.create_delegate(req, at(NOW)).is_err());
        assert!(stub.recorded_runs().is_empty());
    }

    #[test]
    fn crud_isolated_even_with_foreign_id_and_persistent_evidence() {
        let (root, svc, _) = session_harness();
        let created = send(&svc, "POST", A, entry("cargo build"));
        assert_eq!(created.status, 201);
        let original = &body(&created)["memory"];
        let id = original["id"].as_str().unwrap();
        let item = format!("{A}/{id}");
        let foreign = format!("{B}/{id}");
        assert_eq!(send(&svc, "POST", B, entry("cargo private")).status, 201);
        for (method, data) in [
            ("PATCH", json!({"content":"overwrite"})),
            ("DELETE", Value::Null),
        ] {
            assert_eq!(send(&svc, method, &foreign, data).status, 404);
        }
        let edited = send(
            &svc,
            "PATCH",
            &item,
            json!({"pinned":true,"content":"cargo test"}),
        );
        assert_eq!(edited.status, 200);
        let store = crate::project_memory::Store::new(&root);
        let rows = store
            .query_project_memory("a", "cargo", DEFAULT_TOP_K)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].pinned);
        assert_eq!(rows[0].content, "cargo test");
        assert_eq!(rows[0].evidence_ref.as_deref(), Some("src/lib.rs:8"));
        assert_eq!(rows[0].commit_sha, Some("a".repeat(SHA1_LENGTH)));
        assert_eq!(
            rows[0].created_at_ms,
            original["created_at_ms"].as_i64().unwrap()
        );
        for invalid in [
            json!({}),
            json!({"pinned":null}),
            json!({"id":"swap"}),
            json!({"project_id":"b"}),
        ] {
            assert_eq!(send(&svc, "PATCH", &item, invalid).status, 400);
        }
        assert_eq!(
            body(&send(&svc, "GET", &format!("{A}?q=private"), Value::Null))["memories"],
            json!([])
        );
        let cleared = send(
            &svc,
            "PATCH",
            &item,
            json!({"commit_sha":null,"evidence_ref":null}),
        );
        assert!(body(&cleared)["memory"]["commit_sha"].is_null());
        assert_eq!(send(&svc, "DELETE", &item, Value::Null).status, 200);
        assert_eq!(
            body(&send(&svc, "GET", A, Value::Null))["memories"],
            json!([])
        );
        assert_eq!(
            body(&send(&svc, "GET", B, Value::Null))["memories"][0]["content"],
            "cargo private"
        );
    }

    #[test]
    fn project_memory_stale_evidence_patch_conflicts_even_in_the_same_millisecond() {
        let (_root, svc, _) = session_harness();
        let original = body(&send(&svc, "POST", A, entry("old")))["memory"].clone();
        let item = format!("{A}/{}", original["id"].as_str().unwrap());
        let rev = &original["updated_at_ms"];
        let patch = |data| send(&svc, "PATCH", &item, data);
        assert_eq!(patch(json!({"expected_updated_at_ms":rev})).status, 400);
        assert_eq!(
            patch(json!({"expected_updated_at_ms":null,"pinned":true})).status,
            400
        );
        let edited = patch(json!({"expected_updated_at_ms":rev,"content":"new"}));
        assert_eq!(edited.status, 200);
        let next = body(&edited)["memory"]["updated_at_ms"].as_i64().unwrap();
        assert!(next > rev.as_i64().unwrap());
        let stale = patch(json!({"expected_updated_at_ms":rev,"evidence_ref":"file:9"}));
        assert_eq!(stale.status, 409);
        assert_eq!(code(&stale), "project_memory_changed");
        let current = body(&send(&svc, "GET", A, Value::Null));
        assert_eq!(current["memories"][0]["evidence_ref"], "src/lib.rs:8");
        let saved = patch(json!({"expected_updated_at_ms":next,"evidence_ref":"file:9"}));
        assert_eq!(body(&saved)["memory"]["content"], "new");
        assert_eq!(body(&saved)["memory"]["evidence_ref"], "file:9");
    }

    #[test]
    fn deleting_project_purges_only_its_memories_before_id_reuse() {
        let (root, svc, _) = session_harness();
        let docs = DesignDocStore::new(&root);
        let send = |method, path, data: Value| {
            let bytes = if data.is_null() {
                vec![]
            } else {
                serde_json::to_vec(&data).unwrap()
            };
            route_full(
                &json_request(method, path, &auth(&format!("Bearer {TOKEN}")), &bytes),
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
        let project_a = json!({"id":"a","name":"Project A"});
        assert_eq!(send("POST", "/v1/projects", project_a.clone()).status, 201);
        assert_eq!(
            send("POST", "/v1/projects", json!({"id":"b","name":"Project B"})).status,
            201
        );
        for content in ["first private memory", "second private memory"] {
            assert_eq!(send("POST", A, entry(content)).status, 201);
        }
        assert_eq!(send("POST", B, entry("other project")).status, 201);

        // Simulate registry replacement failure after the intent was persisted.
        let registry = root.join("projects.json");
        let before = std::fs::read(&registry).unwrap();
        let failed =
            projects::commit_delete(&root, &[], "a", || Err(std::io::Error::other("full")));
        assert_eq!(failed.status, 500);
        assert_eq!(std::fs::read(&registry).unwrap(), before);
        assert_eq!(
            body(&send("GET", A, Value::Null))["memories"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        // Retrying via a different mutation must cancel the uncommitted intent.
        assert_eq!(
            send("PATCH", "/v1/projects/b", json!({"name":"B"})).status,
            200
        );
        assert_eq!(
            body(&send("GET", A, Value::Null))["memories"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Interrupt after the registry commit, then retry the same DELETE.
        std::fs::write(root.join("projects.json.deleting"), "a").unwrap();
        let mut rows: Vec<Value> =
            serde_json::from_slice(&std::fs::read(&registry).unwrap()).unwrap();
        rows.retain(|row| row["id"] != "a");
        std::fs::write(&registry, serde_json::to_vec(&rows).unwrap()).unwrap();
        assert_eq!(send("GET", A, Value::Null).status, 404);
        assert_eq!(send("DELETE", "/v1/projects/a", Value::Null).status, 200);
        assert!(
            svc.project_memory
                .query_project_memory("a", "", MAX_ENTRIES)
                .unwrap()
                .is_empty()
        );
        assert_eq!(send("POST", A, entry("late write")).status, 404);
        assert_eq!(send("POST", "/v1/projects", project_a).status, 201);
        assert_eq!(body(&send("GET", A, Value::Null))["memories"], json!([]));
        assert_eq!(send("POST", A, entry("another")).status, 201);
        assert_eq!(send("DELETE", "/v1/projects/a", Value::Null).status, 200);
        assert!(
            svc.project_memory
                .query_project_memory("a", "", MAX_ENTRIES)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            body(&send("GET", B, Value::Null))["memories"][0]["content"],
            "other project"
        );
    }

    #[test]
    fn oversized_escaped_pinned_memory_is_truncated_to_the_packet_budget() {
        let (_root, svc, _) = session_harness();
        let pattern = format!("{}\u{754c}", "\"\\\n".repeat(32));
        let original = pattern.repeat(MAX_CONTENT_BYTES / pattern.len());
        let mut data = entry(&original);
        data["pinned"] = json!(true);
        assert_eq!(send(&svc, "POST", A, data).status, 201);
        assert_eq!(send(&svc, "POST", A, entry("compile fallback")).status, 201);

        for padding in [0, crate::runner::MAX_AGY_ARGV_PROMPT_BYTES - 4_000] {
            let mut prompt = format!("compile{}", " ".repeat(padding));
            let task_len = prompt.len();
            svc.project_memory
                .append_to_prompt("a", "compile".len(), &mut prompt);
            let packet = &prompt[task_len..];
            assert!(packet.len() <= 8192);
            assert!(prompt.len() <= crate::runner::MAX_AGY_ARGV_PROMPT_BYTES);
            let line = packet.lines().find(|line| line.starts_with('{')).unwrap();
            let row: Value = serde_json::from_str(line).unwrap();
            assert_eq!(row["pinned"], true);
            let prefix = row["content"]
                .as_str()
                .unwrap()
                .strip_suffix(" [truncated]")
                .unwrap();
            assert!(!prefix.is_empty());
            assert!(original.starts_with(prefix));
        }
    }

    #[test]
    fn top_k_pin_relevance_recency_and_worker_injection() {
        let (_root, svc, stub) = session_harness();
        for (time, key, text, pin) in [
            (1, "build", "cargo pinned", true),
            (2, "cargo", "older", false),
            (3, "cargo", "newer", false),
            (4, "compile", "cargo test", false),
            (
                5,
                "compile",
                "cargo token Authorization: Bearer exampleCredential123",
                false,
            ),
            (6, "compile", "cargo run", false),
        ] {
            let mut data = entry(text);
            data["key"] = json!(key);
            data["pinned"] = json!(pin);
            svc.project_memory
                .create("a", serde_json::from_value(data).unwrap(), time)
                .unwrap();
        }
        assert_eq!(send(&svc, "POST", B, entry("cargo foreign")).status, 201);
        let list = send(&svc, "GET", &format!("{A}?q=ca%72go&limit=2"), Value::Null);
        let rows = body(&list)["memories"].as_array().unwrap().clone();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["content"], "cargo pinned");
        assert_eq!(rows[1]["content"], "newer");
        for (parent, project) in [("scoped", Some("a")), ("unscoped", None)] {
            let parent_req = json!({"id":parent,"title":"Parent","provider":"codex","model":"gpt-6.2-sol","project_id":project});
            assert_eq!(send(&svc, "POST", "/v1/threads", parent_req).status, 201);
            let request = crate::runner::StartDelegateRequest {
                parent_thread_id: parent.into(),
                provider: "codex".into(),
                model: "gpt-6.2-sol".into(),
                prompt: "cargo".into(),
                ..Default::default()
            };
            let (_, plan) = svc.create_delegate(request, at(NOW)).unwrap();
            let task = plan.stdin_prompt.unwrap();
            assert!(!task.contains("foreign"));
            if project.is_some() {
                assert_eq!(task.matches("cargo pinned").count(), 1);
                assert_eq!(task.matches("created_at_ms").count(), DEFAULT_TOP_K);
                assert!(task.contains("cargo token"));
                assert!(!task.contains("exampleCredential123"));
                assert!(!task.contains("cargo test"));
                assert!(task.contains("src/lib.rs:8") && task.contains(&"a".repeat(SHA1_LENGTH)));
            } else {
                use fw_core::family_adapter::{ModelFamily, WorkerPacket};
                let bare = WorkerPacket {
                    task: "cargo",
                    ..Default::default()
                };
                let expected = ModelFamily::OpenAi.render(&bare, None, "supervised");
                assert_eq!(task, expected.prompt);
            }
        }
        assert_eq!(stub.recorded_runs().len(), 2);
    }

    #[test]
    fn project_quota_is_local_and_existing_documents_survive() {
        let (root, svc, _) = session_harness();
        let dir = root.join("index");
        std::fs::create_dir_all(&dir).unwrap();
        let db = rusqlite::Connection::open(dir.join("docs.sqlite3")).unwrap();
        db.execute_batch(
            "CREATE TABLE chunks(id INTEGER PRIMARY KEY); INSERT INTO chunks VALUES(7);",
        )
        .unwrap();
        assert_eq!(send(&svc, "POST", A, entry("seed")).status, 201);
        db.execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i+1 < ?)
            INSERT INTO project_memories SELECT 'm'||i,'a','key','lesson','value',NULL,NULL,0,i,i FROM n", [MAX_ENTRIES as i64]).unwrap();
        assert_eq!(send(&svc, "POST", A, entry("full")).status, 409);
        db.execute_batch(
            "CREATE TRIGGER copy_to_chunks AFTER INSERT ON project_memories
            BEGIN INSERT INTO chunks VALUES(1); END;",
        )
        .unwrap();
        assert_eq!(send(&svc, "POST", B, entry("other")).status, 201);
        assert_eq!(
            db.query_row("SELECT id FROM chunks", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            7
        );
    }
}
