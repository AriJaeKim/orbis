use super::*;

#[test]
fn http_loops_catalog_and_toggle_routes_enforce_contracts() {
    let dir = temp_root("fw-modular-choices-http-loops");
    let store = ModularChoicesStore::new(&dir);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();

    // GET /v1/loops/catalog includes the opt-in auditor template.
    let catalog_resp = route_with_modular_choices(
        &req_bytes("GET", LOOPS_CATALOG_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(catalog_resp.status, 200);
    let body = parsed_body(&catalog_resp);
    assert_eq!(body["schema_version"], SCHEMA_VERSION);
    assert_eq!(body["groups"]["improvement"].as_array().unwrap().len(), 9);
    assert_eq!(body["groups"]["autopilot"].as_array().unwrap().len(), 7);
    assert_eq!(body["loops"].as_array().unwrap().len(), 16);

    let calibration = body["groups"]["autopilot"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == CALIBRATION_ID)
        .unwrap();
    assert_eq!(calibration["enabled"], false);
    assert_eq!(calibration["opted_in"], false);
    assert_eq!(calibration["provider"], "auto");
    assert_eq!(calibration["cadence"], "0 4 */3 * *");
    assert_eq!(calibration["prompt"], CALIBRATION_PROMPT);
    assert!(body["calibration"].is_null());

    // Filtered GET by category.
    let filtered = route_with_modular_choices(
        &req_bytes(
            "GET",
            "/v1/loops/catalog?category=improvement",
            &auth_hdr(),
            b"",
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(filtered.status, 200);
    let fbody = parsed_body(&filtered);
    assert_eq!(fbody["groups"]["improvement"].as_array().unwrap().len(), 9);
    assert_eq!(fbody["groups"]["autopilot"].as_array().unwrap().len(), 0);
    assert_eq!(fbody["loops"].as_array().unwrap().len(), 9);
    let auditor = fbody["loops"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == AUDITOR_ID)
        .unwrap();
    assert_eq!(auditor["prompt"], AUDITOR_PROMPT);
    assert_eq!(auditor["enabled"], false);
    let harvest = fbody["loops"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == OSS_HARVEST_ID)
        .unwrap();
    assert_eq!(harvest["category"], "improvement");
    assert_eq!(harvest["enabled"], false);
    assert_eq!(harvest["opted_in"], false);
    assert_eq!(harvest["provider"], "auto");
    assert_eq!(harvest["cadence"], OSS_HARVEST_CRON_UTC);
    assert_eq!(harvest["prompt"], OSS_HARVEST_PROMPT);
    let audit_update = br#"{"id":"design_cohesiveness_auditor","name":"My design audit","prompt":"Report only verified findings.","category":"autopilot"}"#;
    let update = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(audit_update.len()),
            audit_update,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(update.status, 200);
    let saved = store
        .resolved_catalog(Some(LoopCategory::Autopilot))
        .unwrap();
    let edited = saved
        .loops
        .iter()
        .find(|entry| entry.id == AUDITOR_ID)
        .unwrap();
    assert_eq!(edited.name, "My design audit");
    assert_eq!(edited.prompt, "Report only verified findings.");
    assert!(!edited.opted_in);

    // Invalid category query rejected.
    let bad_cat = route_with_modular_choices(
        &req_bytes("GET", "/v1/loops/catalog?category=bogus", &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_cat.status, 400);
    assert_eq!(parsed_body(&bad_cat)["error"]["code"], "invalid_category");

    // GET on /v1/loops/toggle -> 405 Method Not Allowed.
    let toggle_get = route_with_modular_choices(
        &req_bytes("GET", LOOPS_TOGGLE_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(toggle_get.status, 405);

    // Invalid loop ID rejected.
    let unknown_payload = br#"{"id":"nonexistent_loop","enabled":true}"#;
    let unknown = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(unknown_payload.len()),
            unknown_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(unknown.status, 400);
    assert_eq!(parsed_body(&unknown)["error"]["code"], "unknown_loop_id");

    // Empty update (id only) rejected.
    let empty_upd_payload = br#"{"id":"ui_design_guide"}"#;
    let empty_upd = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(empty_upd_payload.len()),
            empty_upd_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(empty_upd.status, 400);
    assert_eq!(
        parsed_body(&empty_upd)["error"]["code"],
        "empty_loop_update"
    );

    // Invalid cadence rejected.
    let bad_cadence_payload = br#"{"id":"ui_design_guide","cadence":"10s"}"#;
    let bad_cadence = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(bad_cadence_payload.len()),
            bad_cadence_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_cadence.status, 400);
    assert_eq!(
        parsed_body(&bad_cadence)["error"]["code"],
        "invalid_cadence"
    );

    // Invalid provider rejected.
    let bad_prov_payload = br#"{"id":"ui_design_guide","provider":"INVALID/PROV"}"#;
    let bad_prov = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(bad_prov_payload.len()),
            bad_prov_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(bad_prov.status, 400);
    assert_eq!(parsed_body(&bad_prov)["error"]["code"], "invalid_provider");

    // Valid toggle updates enabled + cadence + provider and persists to catalog.
    let toggle_payload =
        br#"{"id":"smart_glasses_perf","enabled":true,"cadence":"0 */1 * * *","provider":"codex"}"#;
    let toggled = route_with_modular_choices(
        &req_bytes(
            "POST",
            LOOPS_TOGGLE_PATH,
            &post_hdr(toggle_payload.len()),
            toggle_payload,
        ),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(toggled.status, 200);
    let tbody = parsed_body(&toggled);
    assert_eq!(tbody["ok"], true);
    assert_eq!(tbody["loop"]["id"], "smart_glasses_perf");
    assert_eq!(tbody["loop"]["category"], "improvement");
    assert_eq!(tbody["loop"]["enabled"], true);
    assert_eq!(tbody["loop"]["cadence"], "0 */1 * * *");
    assert_eq!(tbody["loop"]["provider"], "codex");
    assert_eq!(tbody["loop"]["has_override"], true);

    // Verify persisted state via /v1/loops/catalog.
    let persisted_cat = route_with_modular_choices(
        &req_bytes("GET", LOOPS_CATALOG_PATH, &auth_hdr(), b""),
        &snap,
        Some(&store),
        Some(&tok),
        at_now(),
    );
    assert_eq!(persisted_cat.status, 200);
    let lbody = parsed_body(&persisted_cat);
    let entry = lbody["groups"]["improvement"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == "smart_glasses_perf")
        .unwrap();
    assert_eq!(entry["enabled"], true);
    assert_eq!(entry["cadence"], "0 */1 * * *");
    assert_eq!(entry["provider"], "codex");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn loop_polymath_investigation_is_listed_opt_in_and_toggles_over_http() {
    let dir = temp_root("fw-modular-choices-polymath");
    let store = ModularChoicesStore::new(&dir);
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };
    let tok = bearer();
    let get = |path: &str| {
        parsed_body(&route_with_modular_choices(
            &req_bytes("GET", path, &auth_hdr(), b""),
            &snap,
            Some(&store),
            Some(&tok),
            at_now(),
        ))
    };
    let toggle = |path: &str, payload: &[u8]| {
        let resp = route_with_modular_choices(
            &req_bytes("POST", path, &post_hdr(payload.len()), payload),
            &snap,
            Some(&store),
            Some(&tok),
            at_now(),
        );
        assert_eq!(resp.status, 200);
        parsed_body(&resp)
    };
    let find = |body: &Value| {
        body["loops"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["id"] == POLYMATH_ID)
            .cloned()
            .expect("polymath_investigation listed")
    };

    let before = find(&get(LOOPS_CATALOG_PATH));
    assert_eq!(before["category"], "improvement");
    assert_eq!(before["name"], "Polymath Investigation");
    assert_eq!(before["enabled"], false);
    assert_eq!(before["opted_in"], false);
    assert_eq!(before["cadence"], "30 3 * * *");
    assert_eq!(before["default_cadence"], before["cadence"]);
    assert_eq!(before["provider"], "auto");
    assert_eq!(before["has_override"], false);
    assert_eq!(before["prompt"], POLYMATH_PROMPT);
    assert!(parse_loop_cadence("30 3 * * *").is_ok());
    let prompt = POLYMATH_PROMPT;
    assert!(prompt.len() <= MAX_LOOP_PROMPT_BYTES);
    for must in [
        "docs/ARCHITECTURE_MAP.md",
        "docs/FEATURE_CATALOG.md",
        "headings", "executive summary", "targeted searches", "sections and tests", "only for unresolved",
        "/v1/backlog",
        "Advisory only",
        "never edit files",
    ] {
        assert!(prompt.contains(must), "prompt missing {must}");
    }

    let on = toggle(
        LOOPS_TOGGLE_PATH,
        br#"{"id":"polymath_investigation","enabled":true}"#,
    );
    assert_eq!(on["loop"]["enabled"], true);
    assert_eq!(on["loop"]["opted_in"], true);
    assert!(dir.join(LOOPS_CONFIG_FILE_NAME).is_file());
    let persisted = find(&get(LOOPS_CATALOG_PATH));
    assert_eq!(persisted["enabled"], true);
    assert_eq!(persisted["opted_in"], true);
    // A fresh store over the same state dir sees the persisted opt-in.
    let reopened = ModularChoicesStore::new(&dir)
        .resolved_catalog(None)
        .unwrap();
    assert!(
        reopened
            .loops
            .iter()
            .any(|e| e.id == POLYMATH_ID && e.opted_in)
    );

    let off = toggle(
        LOOPS_TOGGLE_PATH,
        br#"{"id":"polymath_investigation","enabled":false}"#,
    );
    assert_eq!(off["loop"]["enabled"], false);
    assert_eq!(off["loop"]["opted_in"], false);
    let persisted = find(&get(LOOPS_CATALOG_PATH));
    assert_eq!(persisted["enabled"], false);
    assert_eq!(persisted["opted_in"], false);

    let _ = fs::remove_dir_all(&dir);
}

fn send_loopback(
    addr: std::net::SocketAddr,
    server: &LoopbackServer,
    snap: &Snapshot,
    raw: &[u8],
) -> String {
    let mut client = TcpStream::connect(addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    client.write_all(raw).unwrap();
    client.flush().unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !server.serve_one(snap).unwrap() {
        assert!(Instant::now() < deadline, "server did not accept request");
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut buf = String::new();
    client.read_to_string(&mut buf).unwrap();
    buf
}

#[test]
fn loopback_server_with_rw_options_serves_modular_choices_end_to_end() {
    let dir = temp_root("fw-modular-choices-loopback");
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone());
    let addr = server.local_addr().unwrap();
    let (st, pr) = snap_values();
    let snap = Snapshot {
        status: &st.into(),
        providers: &pr,
    };

    // POST /v1/rag/engine -> fts5_keyword_only
    let payload = br#"{"engine":"fts5_keyword_only"}"#;
    let post_raw = req_bytes("POST", RAG_ENGINE_PATH, &post_hdr(payload.len()), payload);
    let post_resp = send_loopback(addr, &server, &snap, &post_raw);
    assert!(post_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{post_resp}");
    assert!(post_resp.contains("\"engine\":\"fts5_keyword_only\""));

    // POST /v1/loops/toggle -> disable dispatch_queue_tick
    let toggle_payload = br#"{"id":"dispatch_queue_tick","enabled":false,"cadence":"15m"}"#;
    let toggle_raw = req_bytes(
        "POST",
        LOOPS_TOGGLE_PATH,
        &post_hdr(toggle_payload.len()),
        toggle_payload,
    );
    let toggle_resp = send_loopback(addr, &server, &snap, &toggle_raw);
    assert!(
        toggle_resp.starts_with("HTTP/1.1 200 OK\r\n"),
        "{toggle_resp}"
    );
    assert!(toggle_resp.contains("\"id\":\"dispatch_queue_tick\""));
    assert!(toggle_resp.contains("\"enabled\":false"));
    assert!(toggle_resp.contains("\"cadence\":\"15m\""));

    // Verify both JSON files exist on disk under state_dir.
    assert!(dir.join(RAG_ENGINE_FILE_NAME).is_file());
    assert!(dir.join(LOOPS_CONFIG_FILE_NAME).is_file());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn catalog_commands_are_disjoint_and_run_only_on_an_executing_scheduler() {
    use crate::schedules::{DueScheduleRun, ScheduleAccess, ScheduleDispatcher};
    struct Dispatch;
    impl ScheduleDispatcher for Dispatch {
        fn dispatch(&self, _run: &DueScheduleRun) -> Result<String, String> {
            Ok("ok".into())
        }
    }

    let dir = temp_root("catalog-commands");
    let access = ScheduleAccess::open_with_dispatcher(&dir, Box::new(Dispatch));
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_rw_options(dir.clone(), dir.clone())
        .with_schedules(access.clone());
    let (status, providers) = snap_values();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let post = |payload: &[u8]| {
        let raw = req_bytes("POST", LOOPS_TOGGLE_PATH, &post_hdr(payload.len()), payload);
        send_loopback(server.local_addr().unwrap(), &server, &snap, &raw)
    };
    let service = access.service().unwrap();
    for bad in [
        br#"{"id":"rag_quality","run_now":true,"enabled":true}"#.as_slice(),
        br#"{"id":"rag_quality","reset":true,"run_now":true}"#,
        br#"{"id":"rag_quality","reset":true,"prompt":"edit"}"#,
        br#"{"id":"unknown","run_now":true}"#,
        br#"{"id":"unknown","reset":true}"#,
    ] {
        let response = post(bad);
        assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
    }
    assert_eq!(service.pending_runs(), 0);
    let edit = post(br#"{"id":"rag_quality","prompt":"Check the index"}"#);
    assert!(edit.starts_with("HTTP/1.1 200 "), "{edit}");
    let run = post(br#"{"id":"rag_quality","run_now":true}"#);
    assert!(run.starts_with("HTTP/1.1 202 "), "{run}");
    let reply: Value = serde_json::from_str(run.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(reply["queued"], true);
    assert!(
        reply["occurrence_id"]
            .as_str()
            .unwrap()
            .contains("loop:rag_quality")
    );
    assert_eq!(service.tick(at_now().timestamp_millis()).succeeded, 1);
    let reset = post(br#"{"id":"rag_quality","reset":true}"#);
    assert!(reset.starts_with("HTTP/1.1 200 "), "{reset}");
    let reply: Value = serde_json::from_str(reset.split_once("\r\n\r\n").unwrap().1).unwrap();
    assert_eq!(reply["loop"]["prompt"], RAG_QUALITY_PROMPT);
    assert_eq!(reply["loop"]["has_override"], false);
    assert_eq!(reply["loop"]["opted_in"], false);
    assert!(
        ScheduleAccess::open(&dir)
            .service()
            .unwrap()
            .run_catalog_loop_now("rag_quality", 0)
            .is_err()
    );
}
