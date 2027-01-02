#[test]
fn schedule_pause_and_resume_recompute_next_run() {
    const RESUME_AT: &str = "2026-12-06T00:00:00+00:00";
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let now_ms = at(NOW).timestamp_millis();
    let resume_ms = at(RESUME_AT).timestamp_millis();
    let id = create_schedule(&access, &hourly_schedule("pausable"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let item = schedule_item(&id);
    let set_status = |status: &str, now: &str| {
        let r = send_schedules_at(
            Some(&access),
            Some(&bearer()),
            &json_request(
                "PATCH",
                &item,
                &hdr,
                json!({ "status": status }).to_string().as_bytes(),
            ),
            now,
        );
        assert_eq!(r.status, 200, "{status}");
        body(&r)["schedule"].clone()
    };
    let stored = || service.store().get(&id).unwrap().unwrap();

    // Pausing keeps the slot it had.
    let paused = set_status("paused", NOW);
    assert_eq!(paused["status"], "paused");
    assert_eq!(paused["next_run_at_ms"], now_ms + SCHEDULE_HOUR_MS);
    let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
    assert_eq!(
        listed["counts"],
        json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
    );

    // A paused schedule is skipped, however far past its slot the tick is.
    let report = service.tick(resume_ms);
    assert_eq!((report.succeeded, report.failed), (0, 0));
    assert_eq!(stored().run_count, 0);

    // Resuming counts the cadence from now: the missed slots are not replayed.
    let resumed = set_status("active", RESUME_AT);
    assert_eq!(resumed["status"], "active");
    assert_eq!(resumed["next_run_at_ms"], resume_ms + SCHEDULE_HOUR_MS);
    assert_eq!(resumed["run_count"], 0);
    assert_eq!(service.tick(resume_ms).succeeded, 0);

    // The background tick collects the due run once and records its outcome.
    let report = service.tick(resume_ms + SCHEDULE_HOUR_MS);
    assert_eq!((report.succeeded, report.failed), (1, 0));
    assert_eq!(service.tick(resume_ms + SCHEDULE_HOUR_MS).succeeded, 0);
    let record = stored();
    assert_eq!(record.run_count, 1);
    assert_eq!(record.last_run_at_ms, Some(resume_ms + SCHEDULE_HOUR_MS));
    assert_eq!(
        record.last_outcome.as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );
    assert_eq!(
        record.next_run_at_ms,
        Some(resume_ms + 2 * SCHEDULE_HOUR_MS)
    );

    // Setting `active` on an active schedule leaves the slot alone.
    let unchanged = set_status("active", NOW);
    assert_eq!(
        unchanged["next_run_at_ms"],
        resume_ms + 2 * SCHEDULE_HOUR_MS
    );
}

#[test]
fn schedule_routes_reject_bad_requests() {
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let original = create_schedule(&access, &hourly_schedule("victim"));
    let id = original["id"].as_str().unwrap().to_owned();
    let (item, run) = (schedule_item(&id), schedule_run(&id));
    let oversized = vec![b' '; MAX_SCHEDULE_WRITE_BODY_BYTES + 1];
    let pause: &[u8] = br#"{"status":"paused"}"#;

    // 401 on every route, before the method and the body are looked at.
    let wrong = auth("Bearer ffffffffffffffffffffffffffffffff");
    for extra in ["", wrong.as_str()] {
        for raw in [
            get(SCHEDULES_PATH, extra),
            post(SCHEDULES_PATH, extra, &hourly_schedule("nope")),
            json_request("PATCH", &item, extra, pause),
            delete_req(&item, extra),
            post(&run, extra, b"{}"),
            json_request("PUT", SCHEDULES_PATH, extra, b"{}"),
            post(SCHEDULES_PATH, extra, &oversized),
        ] {
            let r = send_schedules(&access, &raw);
            assert_unauthorized(&r, &String::from_utf8_lossy(&raw[..raw.len().min(40)]));
        }
    }
    // With no token configured the schedule routes stay closed.
    let no_token = send_schedules_at(Some(&access), None, &get(SCHEDULES_PATH, &hdr), NOW);
    assert_unauthorized(&no_token, "no token configured");

    // 404: unknown ids and paths that are not one id segment.
    for raw in [
        json_request("PATCH", &schedule_item("missing"), &hdr, pause),
        delete_req(&schedule_item("missing"), &hdr),
        post(&schedule_run("missing"), &hdr, b""),
        get(SCHEDULE_ITEM_PREFIX, &hdr),
        delete_req(&format!("{item}/extra"), &hdr),
        post(&schedule_run(""), &hdr, b""),
        post(&format!("{run}/extra"), &hdr, b""),
    ] {
        let r = send_schedules(&access, &raw);
        let ctx = String::from_utf8_lossy(&raw[..raw.len().min(60)]).into_owned();
        assert_eq!(r.status, 404, "{ctx}");
        assert_eq!(code(&r), "not_found", "{ctx}");
    }

    // 405 with the route's own Allow list.
    for (raw, allow) in [
        (
            json_request("PUT", SCHEDULES_PATH, &hdr, b"{}"),
            "GET, HEAD, POST",
        ),
        (delete_req(SCHEDULES_PATH, &hdr), "GET, HEAD, POST"),
        (post(&item, &hdr, b"{}"), "GET, HEAD, PATCH, DELETE"),
        (get(&run, &hdr), "POST"),
        (delete_req(&run, &hdr), "POST"),
        (json_request("PATCH", &run, &hdr, b"{}"), "POST"),
    ] {
        let r = send_schedules(&access, &raw);
        assert_eq!(r.status, 405, "{allow}");
        assert_eq!(r.header("allow"), Some(allow));
        assert_eq!(code(&r), "method_not_allowed");
    }

    // 400: empty, malformed, unknown-field and invalid bodies.
    let bad = |raw: Vec<u8>, want: &str| {
        let r = send_schedules(&access, &raw);
        assert_eq!(r.status, 400, "{want}");
        assert_eq!(code(&r), want);
    };
    let create = |fields: Value| post(SCHEDULES_PATH, &hdr, fields.to_string().as_bytes());
    let patch = |fields: &[u8]| json_request("PATCH", &item, &hdr, fields);
    let hourly = json!({"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS});
    bad(post(SCHEDULES_PATH, &hdr, b""), "empty_body");
    bad(patch(b""), "empty_body");
    bad(post(SCHEDULES_PATH, &hdr, b"{not json"), "invalid_json");
    bad(patch(b"{"), "invalid_json");
    bad(post(&run, &hdr, b"{"), "invalid_json");
    bad(
        create(json!({"name": "n", "cadence": hourly})),
        "invalid_request",
    );
    bad(
        create(json!({"name": "n", "prompt": "p", "cadence": hourly, "run_count": 5})),
        "invalid_request",
    );
    bad(
        create(json!({"name": "n", "prompt": "p", "cadence": {"kind": "daily"}})),
        "invalid_request",
    );
    bad(patch(br#"{"run_count":5}"#), "invalid_request");
    bad(patch(br#"{"status":"bogus"}"#), "invalid_request");
    bad(patch(b"7"), "invalid_request");
    bad(post(&run, &hdr, br#"{"force":true}"#), "invalid_request");
    bad(post(&run, &hdr, b"[]"), "invalid_request");
    bad(
        create(json!({"name": "n", "prompt": "p",
                "cadence": {"kind": "interval", "interval_secs": 1}})),
        "invalid_schedule",
    );
    bad(
        create(json!({"name": "n", "prompt": "p",
                "cadence": {"kind": "cron", "expression": "61 * * * *"}})),
        "invalid_schedule",
    );
    bad(
        create(json!({"name": "n", "prompt": "p", "cadence": hourly, "status": "completed"})),
        "invalid_schedule",
    );
    bad(
        create(json!({"name": "n", "prompt": "p", "cadence": hourly, "timezone": "Not/AZone"})),
        "invalid_schedule",
    );
    bad(patch(b"{}"), "invalid_schedule");
    bad(patch(br#"{"status":"completed"}"#), "invalid_schedule");
    bad(patch(br#"{"prompt":"   "}"#), "invalid_schedule");
    bad(
        post(
            SCHEDULES_PATH,
            &hdr,
            &escaped_prompt_schedule(MAX_PROMPT_BYTES + 1),
        ),
        "invalid_schedule",
    );
    let head_of = |method: &str, path: &str, length: &str| {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}{length}\r\n")
    };
    let mut unframed = head_of("PATCH", &item, "").into_bytes();
    unframed.extend_from_slice(pause);
    bad(unframed, "missing_content_length");
    let mut overlong = head_of("PATCH", &item, "Content-Length: 2\r\n").into_bytes();
    overlong.extend_from_slice(pause);
    bad(overlong, "malformed_request");
    let mut truncated = head_of("POST", SCHEDULES_PATH, "Content-Length: 64\r\n").into_bytes();
    truncated.extend_from_slice(b"{}");
    bad(truncated, "malformed_request");

    // 413: over the per-route body cap, or a body on a bodyless method.
    let too_large = |raw: Vec<u8>, want: &str| {
        let r = send_schedules(&access, &raw);
        assert_eq!(r.status, 413, "{want}");
        assert_eq!(code(&r), want);
    };
    too_large(post(SCHEDULES_PATH, &hdr, &oversized), "payload_too_large");
    too_large(patch(&oversized), "payload_too_large");
    too_large(
        post(&run, &hdr, &oversized[..=MAX_SCHEDULE_RUN_BODY_BYTES]),
        "payload_too_large",
    );
    too_large(
        json_request("DELETE", &item, &hdr, b"{}"),
        "request_body_not_allowed",
    );
    too_large(
        json_request("GET", SCHEDULES_PATH, &hdr, b"{}"),
        "request_body_not_allowed",
    );

    // None of the refused requests changed, ran or added anything.
    assert_eq!(service.pending_runs(), 0);
    let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
    assert_eq!(listed["schedules"], json!([original]));

    // The cap still admits the largest prompt at its worst-case escaping.
    let big = create_schedule(&access, &escaped_prompt_schedule(MAX_PROMPT_BYTES));
    assert_eq!(big["prompt"].as_str().unwrap().len(), MAX_PROMPT_BYTES);
}

#[test]
fn schedule_routes_fail_closed_when_disabled_or_store_unavailable() {
    let hdr = schedule_auth();
    let requests = || {
        [
            get(SCHEDULES_PATH, &hdr),
            post(SCHEDULES_PATH, &hdr, &hourly_schedule("off")),
            json_request(
                "PATCH",
                &schedule_item("abc"),
                &hdr,
                br#"{"status":"paused"}"#,
            ),
            delete_req(&schedule_item("abc"), &hdr),
            post(&schedule_run("abc"), &hdr, b""),
        ]
    };
    for (access, want) in [
        (None, "endpoint_unavailable"),
        (Some(ScheduleAccess::Disabled), "endpoint_unavailable"),
        (
            Some(ScheduleAccess::StoreUnavailable),
            "schedules_store_unavailable",
        ),
    ] {
        let send = |raw: &[u8]| send_schedules_at(access.as_ref(), Some(&bearer()), raw, NOW);
        for raw in requests() {
            let r = send(&raw);
            assert_eq!(r.status, 503, "{want}");
            assert_eq!(code(&r), want);
            assert_eq!(r.header("cache-control"), Some("no-store"));
        }
        // Authentication and the method allow-list still come first.
        assert_unauthorized(&send(&get(SCHEDULES_PATH, "")), want);
        let r = send(&delete_req(SCHEDULES_PATH, &hdr));
        assert_eq!(r.status, 405, "{want}");
        assert_eq!(r.header("allow"), Some("GET, HEAD, POST"));
    }
    // A router with no schedules attached answers like the disabled one.
    let unattached = send_auth(&get(SCHEDULES_PATH, &hdr));
    assert_eq!(unattached.status, 503);
    assert_eq!(code(&unattached), "endpoint_unavailable");
    // The preview route is matched exactly and is never read as a schedule id.
    let preview = send_auth(&get("/v1/schedules/preview", &hdr));
    assert_eq!(preview.status, 405);
    assert_eq!(preview.header("allow"), Some("POST"));
}

#[test]
fn schedule_limits_map_to_conflict_and_backlog_statuses() {
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let now_ms = at(NOW).timestamp_millis();
    for n in 0..MAX_SCHEDULES {
        let request = serde_json::from_slice(&hourly_schedule(&format!("s{n}"))).unwrap();
        service.store().create(request, now_ms).unwrap();
    }
    let full = send_schedules(
        &access,
        &post(SCHEDULES_PATH, &hdr, &hourly_schedule("one too many")),
    );
    assert_eq!(full.status, 409);
    assert_eq!(code(&full), "schedule_limit_reached");
    assert_eq!(service.store().list().unwrap().len(), MAX_SCHEDULES);

    // The manual-run backlog is bounded: the refused run is not counted.
    let ids: Vec<String> = service
        .store()
        .list()
        .unwrap()
        .into_iter()
        .map(|s| s.id)
        .collect();
    let run = schedule_run(&ids[0]);
    for id in ids.iter().take(MAX_PENDING_MANUAL_RUNS) {
        let run = schedule_run(id);
        assert_eq!(send_schedules(&access, &post(&run, &hdr, b"")).status, 202);
    }
    let refused = send_schedules(&access, &post(&run, &hdr, b""));
    assert_eq!(refused.status, 429);
    assert_eq!(code(&refused), "schedule_run_backlog_full");
    let run_count = service.store().get(&ids[0]).unwrap().unwrap().run_count;
    assert_eq!(run_count, 1);
    // One tick drains the backlog and run-now works again.
    let report = service.tick(now_ms);
    assert_eq!(
        (report.succeeded, report.failed),
        (MAX_PENDING_MANUAL_RUNS, 0)
    );
    assert_eq!(send_schedules(&access, &post(&run, &hdr, b"")).status, 202);

    // A schedule that used up `max_iterations` is completed and cannot be restarted.
    let freed = send_schedules(&access, &delete_req(&schedule_item(&ids[1]), &hdr));
    assert_eq!(freed.status, 200);
    let once = create_schedule(
        &access,
        json!({
            "name": "once",
            "prompt": "one shot",
            "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
            "max_iterations": 1,
        })
        .to_string()
        .as_bytes(),
    );
    let once_id = once["id"].as_str().unwrap();
    let (once_item, once_run) = (schedule_item(once_id), schedule_run(once_id));
    let ran = send_schedules(&access, &post(&once_run, &hdr, b"{}"));
    assert_eq!(ran.status, 202);
    assert_eq!(body(&ran)["schedule"]["status"], "completed");
    assert_eq!(body(&ran)["schedule"]["next_run_at_ms"], Value::Null);
    for raw in [
        post(&once_run, &hdr, b""),
        json_request("PATCH", &once_item, &hdr, br#"{"status":"active"}"#),
    ] {
        let r = send_schedules(&access, &raw);
        assert_eq!(r.status, 400);
        assert_eq!(code(&r), "invalid_schedule");
    }
    let renamed = send_schedules(
        &access,
        &json_request("PATCH", &once_item, &hdr, br#"{"name":"done"}"#),
    );
    assert_eq!(renamed.status, 200);
    assert_eq!(body(&renamed)["schedule"]["status"], "completed");
    // Completed schedules are counted in `total` and `completed`.
    let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
    assert_eq!(
        listed["counts"],
        json!({"total": MAX_SCHEDULES, "active": MAX_SCHEDULES - 1, "paused": 0, "completed": 1})
    );
}

/// One request over the real listener, with the head and the body written
/// separately. Returns (status, JSON body).
fn schedule_socket_exchange(server: &LoopbackServer, request: &[u8]) -> (u16, Value) {
    let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    client
        .set_read_timeout(Some(SCHEDULE_SOCKET_TIMEOUT))
        .unwrap();
    let end = request
        .windows(HEAD_END.len())
        .position(|w| w == HEAD_END)
        .unwrap()
        + HEAD_END.len();
    client.write_all(&request[..end]).unwrap();
    let mut response = String::new();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            let (s, p) = (status(), providers());
            assert!(
                server
                    .serve_one(&Snapshot {
                        status: &s.into(),
                        providers: &p
                    })
                    .unwrap()
            );
        });
        client.write_all(&request[end..]).unwrap();
        client.read_to_string(&mut response).unwrap();
        worker.join().unwrap();
    });
    let status = response
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap();
    let json = response
        .split_once("\r\n\r\n")
        .and_then(|(_, b)| serde_json::from_str(b).ok())
        .unwrap_or(Value::Null);
    (status, json)
}
