#[test]
fn schedule_preview_endpoint_validates_auth_method_and_formats_dst_preview() {
    let st = json!({"snapshot_at": NOW});
    let prov = json!({});
    let hdr = auth(&format!("Bearer {TOKEN}"));

    // Auth required when token is configured.
    let unauth = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/schedules/preview",
            "",
            br#"{"expression":"0 17 * * *","time_zone":"America/Los_Angeles"}"#,
        ),
    );
    assert_eq!(unauth.status, 401);

    // Only POST is allowed.
    let wrong_method = send_dispatch(&st, &prov, &get("/v1/schedules/preview", &hdr));
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.header("allow"), Some("POST"));

    // Spring 2027 Pacific DST transition across 3 runs of 0 17 * * * (UTC).
    let after_ms = at("2027-03-13T00:00:00Z").timestamp_millis();
    let payload = json!({
        "expression": "0 17 * * *",
        "time_zone": "America/Los_Angeles",
        "after_ms": after_ms,
    });
    let ok = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/schedules/preview",
            &hdr,
            payload.to_string().as_bytes(),
        ),
    );
    assert_eq!(ok.status, 200);
    let parsed = body(&ok);
    assert_eq!(parsed["schema_version"], SCHEMA_VERSION);
    assert_eq!(parsed["schedule_timezone"], "UTC");
    assert_eq!(parsed["schedule_label"], "UTC cron: 0 17 * * *");
    assert_eq!(parsed["local_timezone"], "America/Los_Angeles");
    assert_eq!(parsed["clock_change_detected"], true);
    let occs = parsed["occurrences"].as_array().unwrap();
    assert_eq!(occs.len(), 3);
    assert_eq!(occs[0]["local_hm"], "09:00");
    assert_eq!(occs[0]["local_offset"], "-08:00");
    assert_eq!(occs[1]["local_hm"], "10:00");
    assert_eq!(occs[1]["local_offset"], "-07:00");

    // Omitting after_ms uses route `now`, and invalid schedule/zone inputs return 400.
    let default_now = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/schedules/preview",
            &hdr,
            br#"{"expression":"0 17 * * *","time_zone":"UTC"}"#,
        ),
    );
    assert_eq!(default_now.status, 200);
    assert_eq!(body(&default_now)["clock_change_detected"], false);

    let bad_zone = send_dispatch(
        &st,
        &prov,
        &post(
            "/v1/schedules/preview",
            &hdr,
            br#"{"expression":"0 17 * * *","time_zone":"Not/AZone"}"#,
        ),
    );
    assert_eq!(bad_zone.status, 400);
    assert_eq!(code(&bad_zone), "invalid_schedule");

    let both_fields = send_dispatch(
            &st,
            &prov,
            &post(
                "/v1/schedules/preview",
                &hdr,
                br#"{"expression":"0 17 * * *","cadence":{"kind":"cron","expression":"0 17 * * *"},"time_zone":"UTC"}"#,
            ),
        );
    assert_eq!(both_fields.status, 400);
    assert_eq!(code(&both_fields), "invalid_request");
}

#[test]
fn feature_requests_auth_first_bounds_and_errors() {
    let dir = crate::storage::tests::temp_root("fw-fr-http-auth");
    let store = FeatureRequestStore::new(&dir);
    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let tok = bearer();
    let auth_hdr = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";
    let now = DateTime::parse_from_rfc3339("2026-12-08T10:00:00Z")
        .unwrap()
        .with_timezone(&Utc);

    let send =
        |raw: &[u8], tok_opt: Option<&BearerToken>, store_opt: Option<&FeatureRequestStore>| {
            route_with_feature_requests(raw, &snap, store_opt, tok_opt, now)
        };
    let req_with_body = |method: &str, path: &str, extra: &str, body_bytes: &[u8]| {
        let mut raw = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}Content-Length: {}\r\n\r\n",
            body_bytes.len()
        )
        .into_bytes();
        raw.extend_from_slice(body_bytes);
        raw
    };

    // 1. Auth checked BEFORE method, body size, or store availability.
    for raw in [
            get("/v1/feature-requests", ""),
            get("/v1/feature-requests", "Authorization: Bearer wrongtoken0123456789abcdef0123456\r\n"),
            format!(
                "PUT /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1:7777\r\nContent-Length: {}\r\n\r\n",
                MAX_FEATURE_REQUEST_BODY_BYTES + 1024
            )
            .into_bytes(),
            req_with_body("PATCH", "/v1/feature-requests/fr_1", "", b"{}"),
            b"DELETE /v1/feature-requests/fr_1 HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n\r\n".to_vec(),
        ] {
            let r_with_tok = send(&raw, Some(&tok), Some(&store));
            assert_eq!(r_with_tok.status, 401);
            assert_eq!(code(&r_with_tok), "unauthorized");
            // Even when token is None, protected routes fail closed with 401.
            let r_no_tok = send(&raw, None, Some(&store));
            assert_eq!(r_no_tok.status, 401);
            assert_eq!(code(&r_no_tok), "unauthorized");
        }

    // 2. Unconfigured store returns 503 after auth passes.
    let unconf = send(&get("/v1/feature-requests", auth_hdr), Some(&tok), None);
    assert_eq!(unconf.status, 503);
    assert_eq!(code(&unconf), "feature_requests_unavailable");

    // 3. Method not allowed returns 405 with exact Allow header.
    let put_list = send(
        &req_with_body("PUT", "/v1/feature-requests", auth_hdr, b"{}"),
        Some(&tok),
        Some(&store),
    );
    assert_eq!(put_list.status, 405);
    assert_eq!(put_list.header("Allow"), Some("GET, HEAD, POST"));

    let get_item = send(
        &get("/v1/feature-requests/fr_1", auth_hdr),
        Some(&tok),
        Some(&store),
    );
    assert_eq!(get_item.status, 405);
    assert_eq!(get_item.header("Allow"), Some("PATCH, DELETE"));

    // 4. Oversized body returns 413 before JSON parsing; DELETE with body returns 413.
    let oversized = format!(
            "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{auth_hdr}Content-Length: {}\r\n\r\n",
            MAX_FEATURE_REQUEST_BODY_BYTES + 1
        )
        .into_bytes();
    let r_413 = send(&oversized, Some(&tok), Some(&store));
    assert_eq!(r_413.status, 413);
    assert_eq!(code(&r_413), "payload_too_large");

    let del_body = req_with_body("DELETE", "/v1/feature-requests/fr_1", auth_hdr, b"{}");
    let r_del_413 = send(&del_body, Some(&tok), Some(&store));
    assert_eq!(r_del_413.status, 413);
    assert_eq!(code(&r_del_413), "request_body_not_allowed");

    // 5. Validation errors return 400.
    for bad_post in [
        br#"{}"#.as_slice(),
        br#"{"project_id":"p1","prompt":"ok","extra":1}"#,
        br#"{"project_id":"","prompt":"ok"}"#,
        br#"{"project_id":"p1","prompt":"   "}"#,
        br#"{"project_id":"p\u00001","prompt":"ok"}"#,
        br#"{"project_id":"p1","prompt":"bad\u001bprompt"}"#,
        br#"{"project_id":"p1","prompt":"ok","priority":"urgent"}"#,
    ] {
        let r = send(
            &req_with_body("POST", "/v1/feature-requests", auth_hdr, bad_post),
            Some(&tok),
            Some(&store),
        );
        assert_eq!(
            r.status,
            400,
            "expected 400 for {}",
            String::from_utf8_lossy(bad_post)
        );
    }

    for bad_query in [
        "/v1/feature-requests?unknown=1",
        "/v1/feature-requests?status=bogus",
        "/v1/feature-requests?project_id=a&project_id=b",
        "/v1/feature-requests?project_id=bad%ZZ",
        "/v1/feature-requests?project_id=",
    ] {
        let r = send(&get(bad_query, auth_hdr), Some(&tok), Some(&store));
        assert_eq!(r.status, 400, "expected 400 for {bad_query}");
    }

    // Invalid path ID and empty/null PATCH -> 400; missing ID -> 404.
    let r_bad_id = send(
        &req_with_body(
            "PATCH",
            "/v1/feature-requests/CON",
            auth_hdr,
            br#"{"status":"done"}"#,
        ),
        Some(&tok),
        Some(&store),
    );
    assert_eq!(r_bad_id.status, 400);
    assert_eq!(code(&r_bad_id), "invalid_id");

    let r_null_patch = send(
        &req_with_body(
            "PATCH",
            "/v1/feature-requests/fr_missing",
            auth_hdr,
            br#"{"status":null,"priority":"high"}"#,
        ),
        Some(&tok),
        Some(&store),
    );
    assert_eq!(r_null_patch.status, 400);

    let r_404 = send(
        &req_with_body(
            "PATCH",
            "/v1/feature-requests/fr_missing",
            auth_hdr,
            br#"{"status":"done"}"#,
        ),
        Some(&tok),
        Some(&store),
    );
    assert_eq!(r_404.status, 404);
    assert_eq!(code(&r_404), "not_found");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn feature_requests_loopback_crud_corrupt_503_and_conflict() {
    let root = crate::storage::tests::temp_root("fw-fr-http-loopback");
    let daemon = root.join("daemon");
    let skill = root.join("skill");
    std::fs::create_dir_all(&daemon).unwrap();
    std::fs::create_dir_all(&skill).unwrap();
    let st = status();
    let prov = providers();
    let snap = Snapshot {
        status: &st.into(),
        providers: &prov,
    };
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(daemon.clone(), skill);

    let exchange = |request: Vec<u8>| {
        let addr = server.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            stream.write_all(&request).unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !client.is_finished() && Instant::now() < until {
            server.serve_one(&snap).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        String::from_utf8(client.join().unwrap()).unwrap()
    };

    let auth = "Authorization: Bearer 0123456789abcdef0123456789abcdef\r\n";

    // Unauthenticated oversized POST over TCP returns 401 before 413 without reading body.
    let unauth_oversized = format!(
        "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n",
        MAX_FEATURE_REQUEST_BODY_BYTES + 2048
    )
    .into_bytes();
    let unauth_resp = exchange(unauth_oversized);
    assert!(unauth_resp.starts_with("HTTP/1.1 401"));

    // POST create -> 201 Created.
    let create_a = br#"{"id":"fr_alpha_1","project_id":"fleet/watch","prompt":"Add bucket UI","priority":"high","source":"adhoc"}"#;
    let create_a_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_a.len()
                )
                .into_bytes(),
                create_a.to_vec(),
            ]
            .concat(),
        );
    assert!(create_a_resp.starts_with("HTTP/1.1 201"));
    let (_, create_a_body) = create_a_resp.split_once("\r\n\r\n").unwrap();
    let created_a: Value = serde_json::from_str(create_a_body).unwrap();
    assert_eq!(created_a["schema_version"], SCHEMA_VERSION);
    assert_eq!(created_a["item"]["id"], "fr_alpha_1");
    assert_eq!(created_a["item"]["status"], "queued");
    assert_eq!(created_a["item"]["priority"], "high");

    // Duplicate ID -> 409 Conflict.
    let dup_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_a.len()
                )
                .into_bytes(),
                create_a.to_vec(),
            ]
            .concat(),
        );
    assert!(dup_resp.starts_with("HTTP/1.1 409"));

    // Second item for another project.
    let create_b = br#"{"project_id":"cuw","prompt":"Add alert rule"}"#;
    let create_b_resp = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_b.len()
                )
                .into_bytes(),
                create_b.to_vec(),
            ]
            .concat(),
        );
    assert!(create_b_resp.starts_with("HTTP/1.1 201"));

    // PATCH /v1/feature-requests/fr_alpha_1 -> 200 OK.
    let patch_a = br#"{"status":"dispatched","priority":"normal","target_thread_id":"thr_99"}"#;
    let patch_resp = exchange(
            [
                format!(
                    "PATCH /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    patch_a.len()
                )
                .into_bytes(),
                patch_a.to_vec(),
            ]
            .concat(),
        );
    assert!(patch_resp.starts_with("HTTP/1.1 200"));
    let (_, patch_body) = patch_resp.split_once("\r\n\r\n").unwrap();
    let patched: Value = serde_json::from_str(patch_body).unwrap();
    assert_eq!(patched["item"]["status"], "dispatched");
    assert_eq!(patched["item"]["priority"], "normal");
    assert_eq!(patched["item"]["target_thread_id"], "thr_99");

    // GET filtered by percent-encoded project_id + status.
    let get_filtered = exchange(
            format!(
                "GET /v1/feature-requests?project_id=fleet%2Fwatch&status=dispatched HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
    assert!(get_filtered.starts_with("HTTP/1.1 200"));
    let (_, get_body) = get_filtered.split_once("\r\n\r\n").unwrap();
    let listed: Value = serde_json::from_str(get_body).unwrap();
    assert_eq!(listed["schema_version"], SCHEMA_VERSION);
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], "fr_alpha_1");
    assert_eq!(listed["counts"]["total"], 1);
    assert_eq!(listed["counts"]["dispatched"], 1);
    assert_eq!(listed["dispatcher"]["enabled"], false);
    assert_eq!(listed["dispatcher"]["in_flight"], false);
    assert_eq!(listed["dispatcher"]["dispatched_count"], 0);
    assert!(listed["dispatcher"]["last_tick_at"].is_null());
    assert!(listed["dispatcher"]["last_error"].is_null());

    // HEAD matches GET Content-Length with empty body.
    let head_filtered = exchange(
            format!(
                "HEAD /v1/feature-requests?project_id=fleet%2Fwatch&status=dispatched HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n"
            )
            .into_bytes(),
        );
    assert!(head_filtered.starts_with("HTTP/1.1 200"));
    let (head_headers, head_body) = head_filtered.split_once("\r\n\r\n").unwrap();
    assert!(head_body.is_empty());
    assert!(head_headers.contains(&format!("Content-Length: {}", get_body.len())));

    // DELETE /v1/feature-requests/fr_alpha_1 -> 200 OK, then 404.
    let del_resp = exchange(
        format!("DELETE /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n")
            .into_bytes(),
    );
    assert!(del_resp.starts_with("HTTP/1.1 200"));
    let del_again = exchange(
        format!("DELETE /v1/feature-requests/fr_alpha_1 HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n")
            .into_bytes(),
    );
    assert!(del_again.starts_with("HTTP/1.1 404"));

    // Corrupt feature-requests.json -> fail-closed 503 and never overwritten.
    let store_path = daemon.join(crate::feature_requests::FEATURE_REQUESTS_FILE);
    let corrupt = b"{corrupt-json";
    std::fs::write(&store_path, corrupt).unwrap();
    let corrupt_get = exchange(
        format!("GET /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").into_bytes(),
    );
    assert!(corrupt_get.starts_with("HTTP/1.1 503"));
    assert!(corrupt_get.contains("\"code\":\"feature_requests_unavailable\""));
    let corrupt_post = exchange(
            [
                format!(
                    "POST /v1/feature-requests HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Content-Length: {}\r\n\r\n",
                    create_b.len()
                )
                .into_bytes(),
                create_b.to_vec(),
            ]
            .concat(),
        );
    assert!(corrupt_post.starts_with("HTTP/1.1 503"));
    assert_eq!(std::fs::read(&store_path).unwrap(), corrupt);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn canonical_web_routes_resolve_and_retired_aliases_are_absent() {
    assert!(resource("/v1/status") == Some(Resource::Status));
    assert!(resource("/v1/live") == Some(Resource::Live));
    assert!(resource("/v1/toggles") == Some(Resource::Toggles));
    assert!(resource("/v1/colab/pacing") == Some(Resource::ColabPacing));
    assert!(resource("/v1/models") == Some(Resource::ModelCatalog));
    assert!(resource("/v1/models/refresh") == Some(Resource::ModelRefresh));
    assert!(resource("/v1/threads") == Some(Resource::Threads));
    assert!(resource("/v1/threads/thr_1") == Some(Resource::Thread("thr_1")));
    assert!(resource("/v1/threads/thr_1/messages") == Some(Resource::ThreadMessages("thr_1")));
    assert!(resource("/v1/threads/thr_1/clear") == Some(Resource::ThreadClear("thr_1")));
    assert!(resource("/v1/feature-requests") == Some(Resource::FeatureRequests));
    assert!(resource("/v1/feature-requests/fr_1") == Some(Resource::FeatureRequest("fr_1")));
    // Nested slash or empty id stays rejected (None -> 404).
    assert!(resource("/v1/threads/").is_none());
    assert!(resource("/v1/threads/a/b").is_none());
    assert!(resource("/v1/feature-requests/").is_none());
    assert!(resource("/v1/feature-requests/a/b").is_none());
    assert!(resource("/v1/providers/script") == Some(Resource::ProvidersScript));
    assert!(resource("/v1/export/configs-md") == Some(Resource::ExportConfigsMd));
    assert!(resource("/v1/export/info") == Some(Resource::ExportInfo));
    assert!(resource("/v1/import/service") == Some(Resource::ImportService));
    assert!(resource("/v1/prompt") == Some(Resource::WebPrompt));
    assert!(resource("/v1/hook-modules/toggle") == Some(Resource::HooksToggle));
    assert!(resource("/v1/thread-output") == Some(Resource::ThreadOutput));
    assert!(resource("/v1/schedules") == Some(Resource::Schedules));
    assert!(resource("/v1/schedules/preview") == Some(Resource::SchedulePreview));
    assert!(resource("/v1/schedules/sched_1") == Some(Resource::Schedule("sched_1")));
    assert!(resource("/v1/schedules/sched_1/run") == Some(Resource::ScheduleRun("sched_1")));
    assert!(
        resource("/v1/schedules/sched_1/notepad") == Some(Resource::ScheduleNotepad("sched_1"))
    );
    assert!(resource("/v1/schedules/incidents") == Some(Resource::ScheduleIncidents));
    assert!(resource("/v1/schedules/incidents/7") == Some(Resource::ScheduleIncident(7)));
    assert!(resource("/v1/schedules/incidents/x").is_none());
    assert!(resource("/v1/schedules/").is_none());
    assert!(resource("/v1/schedules/a/b").is_none());
    assert!(resource("/v1/projects/demo/design-doc") == Some(Resource::ProjectDesignDoc("demo")));
    assert!(resource("/v1/projects//design-doc").is_none());
    assert!(resource("/v1/projects/a/b/design-doc").is_none());
    for path in [
        "/api/status",
        "/api/live",
        "/api/toggles",
        "/api/colab/pacing",
        "/api/models",
        "/api/models/refresh",
        "/api/threads",
        "/api/threads/thr_1",
        "/api/threads/thr_1/messages",
        "/api/threads/thr_1/clear",
        "/api/feature-requests",
        "/api/feature-requests/fr_1",
        "/api/threads/",
        "/api/threads/a/b",
        "/api/feature-requests/",
        "/api/feature-requests/a/b",
        "/api/providers/script",
        "/api/export/configs-md",
        "/api/export/info",
        "/api/import/service",
        "/api/orchestrator/chat",
        "/api/prompt",
        "/api/prompt/trace",
        "/api/prompt/history",
        "/api/prompt/steer",
        "/api/fw-schedules",
        "/api/fw-schedules/preview",
        "/api/fw-schedules/sched_1",
        "/api/fw-schedules/sched_1/run",
        "/api/fw-schedules/",
        "/api/fw-schedules/a/b",
        "/api/schedules",
        "/api/schedules/preview",
        "/api/schedules/sched_1",
        "/api/schedules/sched_1/run",
        "/api/schedules/",
        "/api/schedules/a/b",
        "/api/projects/demo/design-doc",
        "/api/projects//design-doc",
        "/api/projects/a/b/design-doc",
        "/api/t3/outputs",
        "/api/t3/threads/abc",
        "/api/custom-scripts/demo/run",
        "/v1/scripts/demo",
        "/v1/t3/quota",
        "/api/loops/catalog",
        "/api/adhoc/item",
        "/api/standalone/cutover",
        "/api/hooks/config",
        "/api/hooks/custom",
        "/api/hooks/toggle",
        "/api/local-llm/config",
        "/api/local-llm/start",
        "/api/local-llm/status",
        "/api/local-llm/stop",
        "/api/thread",
        "/api/thread-output",
    ] {
        assert!(resource(path).is_none(), "{path}");
    }
}

#[test]
fn retired_legacy_api_routes_return_not_found() {
    let root = crate::storage::tests::temp_root("fw-retired-legacy-api");
    let store = crate::threads::ThreadStore::open(&root).unwrap();
    let stub = std::sync::Arc::new(crate::runner::StubAgentRunner::new());
    let svc = SessionService::new(store, stub);
    let auth = format!("Authorization: Bearer {}\r\n", TOKEN);

    for (method, target) in [
        ("GET", "/api/thread?id=thr_legacy_1"),
        ("GET", "/api/thread-output?id=thr_legacy_1"),
        ("POST", "/api/hooks/toggle"),
        ("GET", "/api/local-llm/status"),
        ("POST", "/api/local-llm/start"),
        ("POST", "/api/local-llm/stop"),
        ("PUT", "/api/local-llm/config"),
    ] {
        let resp = send_session(
            Some(&svc),
            format!("{method} {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n").as_bytes(),
        );
        assert_eq!(resp.status, 404, "{method} {target}");
    }

    let _ = std::fs::remove_dir_all(&root);
}
