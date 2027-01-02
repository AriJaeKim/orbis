// ---- /v1/schedules (stored schedules: CRUD + run-now) ----
use crate::schedules::{
    MAX_PENDING_MANUAL_RUNS, MAX_PROMPT_BYTES, MAX_SCHEDULES, RecordOnlyDispatcher,
    SCHEDULE_OUTCOME_RECORDED, SCHEDULES_FILE_NAME, ScheduleService, ScheduleStore,
};

const SCHEDULE_HOUR_SECS: i64 = 3600;
const SCHEDULE_HOUR_MS: i64 = SCHEDULE_HOUR_SECS * 1000;
const SCHEDULE_SOCKET_TIMEOUT: Duration = Duration::from_secs(10);

fn ready_schedules() -> (ScheduleAccess, Arc<ScheduleService>) {
    let service = Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(RecordOnlyDispatcher),
    ));
    (ScheduleAccess::Ready(Arc::clone(&service)), service)
}
fn schedule_auth() -> String {
    auth(&format!("Bearer {TOKEN}"))
}
fn schedule_item(id: &str) -> String {
    format!("{SCHEDULE_ITEM_PREFIX}{id}")
}
fn schedule_run(id: &str) -> String {
    format!("{SCHEDULE_ITEM_PREFIX}{id}{SCHEDULE_RUN_SUFFIX}")
}
fn hourly_schedule(name: &str) -> Vec<u8> {
    json!({
        "name": name,
        "prompt": "sweep the queue",
        "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
    })
    .to_string()
    .into_bytes()
}
/// A create body whose prompt is `prompt_bytes` long with every byte written as a
/// six-byte `A` escape: the worst case the write body cap must still admit.
fn escaped_prompt_schedule(prompt_bytes: usize) -> Vec<u8> {
    format!(
            r#"{{"name":"big","prompt":"{}","cadence":{{"kind":"interval","interval_secs":{SCHEDULE_HOUR_SECS}}}}}"#,
            "\\u0041".repeat(prompt_bytes)
        )
        .into_bytes()
}
fn send_schedules_at(
    access: Option<&ScheduleAccess>,
    token: Option<&BearerToken>,
    raw: &[u8],
    now: &str,
) -> Response {
    let (s, p) = (status(), providers());
    let dir = crate::storage::tests::TempDir::new("schedule-http");
    route_full(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        RouteServices {
            schedules: access,
            toggles: Some(&ToggleStore::new(dir.path())),
            ..RouteServices::default()
        },
        token,
        &T3QuotaConfig::default(),
        at(now),
    )
}
fn send_schedules(access: &ScheduleAccess, raw: &[u8]) -> Response {
    send_schedules_at(Some(access), Some(&bearer()), raw, NOW)
}
/// POST a create and return the stored record.
fn create_schedule(access: &ScheduleAccess, create_body: &[u8]) -> Value {
    let r = send_schedules(access, &post(SCHEDULES_PATH, &schedule_auth(), create_body));
    assert_eq!(r.status, 201, "{}", body(&r));
    body(&r)["schedule"].clone()
}

#[test]
fn webhooks_reject_partial_headers_before_queueing() {
    let (access, service) = ready_schedules();
    let record = create_schedule(&access, &hourly_schedule("incoming"));
    let run = schedule_run(record["id"].as_str().unwrap());
    let headers = format!("{}Webhook-Id: stray\r\n", schedule_auth());
    let response = send_schedules(&access, &post(&run, &headers, b"{}"));
    assert_eq!(response.status, 403);
    assert_eq!(service.pending_runs(), 0);
}

fn send_loops(
    access: Option<&ScheduleAccess>,
    choices: &ModularChoicesStore,
    raw: &[u8],
) -> Response {
    let (s, p) = (status(), providers());
    route_full(
        raw,
        &Snapshot {
            status: &s.into(),
            providers: &p,
        },
        RouteServices {
            schedules: access,
            modular_choices: Some(choices),
            ..RouteServices::default()
        },
        Some(&bearer()),
        &T3QuotaConfig::default(),
        at(NOW),
    )
}
fn loop_row(catalog: &Value, id: &str) -> Value {
    catalog["loops"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["id"] == id)
        .unwrap()
        .clone()
}

#[test]
fn loops_catalog_reports_enrolled_loops_inactive_when_nothing_executes() {
    let dir = crate::storage::tests::temp_root("fw-http-loops-honest");
    let choices = ModularChoicesStore::new(&dir);
    let hdr = schedule_auth();
    let toggle = json!({"id": "rag_quality", "enabled": true}).to_string();
    let (record_only, _) = ready_schedules();
    let capture = Arc::new(ExecutingProbe);
    let executing = ScheduleAccess::Ready(Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(capture),
    )));
    let cases: [(Option<&ScheduleAccess>, bool, &str); 4] = [
        (Some(&record_only), false, "record_only"),
        (Some(&ScheduleAccess::Disabled), false, "disabled"),
        (None, false, "disabled"),
        (Some(&executing), true, "executing"),
    ];
    for (access, runs, mode) in cases {
        let toggled = send_loops(
            access,
            &choices,
            &post("/v1/loops/toggle", &hdr, toggle.as_bytes()),
        );
        assert_eq!(toggled.status, 200, "{}", body(&toggled));
        let toggled = body(&toggled);
        assert_eq!(toggled["loop"]["enabled"], true);
        assert_eq!(toggled["loop"]["effective_active"], runs, "{mode}");
        assert_eq!(toggled["scheduler"]["mode"], mode);

        let catalog = body(&send_loops(
            access,
            &choices,
            &get("/v1/loops/catalog", &hdr),
        ));
        assert_eq!(catalog["scheduler"]["executes"], runs, "{mode}");
        let row = loop_row(&catalog, "rag_quality");
        assert_eq!(
            (row["enabled"].clone(), row["opted_in"].clone()),
            (json!(true), json!(true))
        );
        assert_eq!(row["effective_active"], runs, "{mode}");
        if !runs {
            assert!(
                row["inactive_reason"]
                    .as_str()
                    .unwrap()
                    .starts_with("scheduler_"),
                "{row}"
            );
        }
        // Template-enabled loops with no enrollment are never effective.
        let template = loop_row(&catalog, "dispatch_queue_tick");
        assert_eq!(template["enabled"], true);
        assert_eq!(template["effective_active"], false);
        assert_eq!(template["inactive_reason"], "not_opted_in");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dispatcher that launches real work (the default `executes() == true`).
struct ExecutingProbe;
impl crate::schedules::ScheduleDispatcher for ExecutingProbe {
    fn dispatch(&self, _run: &crate::schedules::DueScheduleRun) -> Result<String, String> {
        Ok("ok".to_owned())
    }
}

#[test]
fn schedules_list_reports_executes_for_a_wired_dispatcher() {
    let service = Arc::new(ScheduleService::new(
        ScheduleStore::in_memory(),
        Box::new(ExecutingProbe),
    ));
    let access = ScheduleAccess::Ready(service);
    let listed = send_schedules(&access, &get(SCHEDULES_PATH, &schedule_auth()));
    let listed = body(&listed);
    assert_eq!(listed["scheduler"]["mode"], "executing");
    assert_eq!(listed["scheduler"]["executes"], true);
    assert_eq!(listed["scheduler"]["reason"], Value::Null);
}

#[test]
fn schedules_crud_matches_the_wire_contract() {
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let now_ms = at(NOW).timestamp_millis();

    let empty = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
    assert_eq!(empty.status, 200);
    assert_eq!(
        body(&empty),
        json!({
            "schema_version": 1,
            "schedules": [],
            "counts": {"total": 0, "active": 0, "paused": 0, "completed": 0},
            "scheduler": {
                "mode": "record_only",
                "executes": false,
                "degraded": false,
                "reason": "no prompt executor is wired; due runs are recorded but launch nothing",
                "last_tick": null,
            },
        })
    );

    // Create: 201 with exactly `schema_version` and the stored record.
    let created = send_schedules(
        &access,
        &post(SCHEDULES_PATH, &hdr, &hourly_schedule("Hourly sweep")),
    );
    assert_eq!(created.status, 201);
    assert!(created.to_bytes().starts_with(b"HTTP/1.1 201 Created\r\n"));
    let created = body(&created);
    assert_eq!(created.as_object().unwrap().len(), 2, "{created}");
    assert_eq!(created["schema_version"], 1);
    let first = created["schedule"].clone();
    let id = first["id"].as_str().unwrap().to_owned();
    assert!(!id.is_empty());
    assert_eq!(
        first,
        json!({
            "id": id,
            "execution_mode": "console", "target_thread_id": "main-console",
            "name": "Hourly sweep",
            "prompt": "sweep the queue",
            "cadence": {"kind": "interval", "interval_secs": SCHEDULE_HOUR_SECS},
            "status": "active",
            "category": "custom",
            "run_count": 0,
            "created_at_ms": now_ms,
            "next_run_at_ms": now_ms + SCHEDULE_HOUR_MS,
        })
    );

    // Optional `status` and `time_zone`: the zone is a display label, cron stays UTC.
    let nightly = create_schedule(
        &access,
        json!({
            "name": "Nightly",
            "prompt": "nightly report",
            "cadence": {"kind": "cron", "expression": "0 9 * * *"},
            "status": "paused",
            "time_zone": "America/Los_Angeles",
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(nightly["status"], "paused");
    assert_eq!(nightly["timezone"], "America/Los_Angeles");
    assert_eq!(
        nightly["next_run_at_ms"],
        at("2026-12-06T09:00:00+00:00").timestamp_millis()
    );

    let listed = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
    assert_eq!(listed.status, 200);
    let listed = body(&listed);
    assert_eq!(listed.as_object().unwrap().len(), 4, "{listed}");
    assert_eq!(listed["schema_version"], 1);
    assert_eq!(
        listed["counts"],
        json!({"total": 2, "active": 1, "paused": 1, "completed": 0})
    );
    let rows = listed["schedules"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&first) && rows.contains(&nightly));

    let head = send_schedules(
        &access,
        format!("HEAD {SCHEDULES_PATH} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{hdr}\r\n").as_bytes(),
    );
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    // Patch: a subset of name, prompt and cadence. A new cadence recomputes the slot.
    let item = schedule_item(&id);
    let patched = send_schedules(
        &access,
        &json_request(
            "PATCH",
            &item,
            &hdr,
            json!({
                "name": "Top of the hour",
                "prompt": "sweep again",
                "cadence": {"kind": "cron", "expression": "0 * * * *"},
            })
            .to_string()
            .as_bytes(),
        ),
    );
    assert_eq!(patched.status, 200);
    let patched = body(&patched);
    assert_eq!(patched.as_object().unwrap().len(), 2, "{patched}");
    assert_eq!(patched["schema_version"], 1);
    let next_slot_ms = at("2026-12-05T22:00:00+00:00").timestamp_millis();
    assert_eq!(
        patched["schedule"],
        json!({
            "id": id,
            "execution_mode": "console", "target_thread_id": "main-console",
            "name": "Top of the hour",
            "prompt": "sweep again",
            "cadence": {"kind": "cron", "expression": "0 * * * *"},
            "status": "active",
            "category": "custom",
            "run_count": 0,
            "created_at_ms": now_ms,
            "next_run_at_ms": next_slot_ms,
        })
    );

    // Run-now: 202 for an empty body and for `{}`; the cadence slot does not move.
    let run = schedule_run(&id);
    for (run_number, run_body) in [(1, &b""[..]), (2, &b"{}"[..])] {
        let ran = send_schedules(&access, &post(&run, &hdr, run_body));
        assert_eq!(ran.status, 202);
        assert!(ran.to_bytes().starts_with(b"HTTP/1.1 202 Accepted\r\n"));
        let ran = body(&ran);
        assert_eq!(ran.as_object().unwrap().len(), 5, "{ran}");
        assert_eq!(ran["run_status"], "queued");
        assert_eq!(
            ran["occurrence_id"],
            ran["schedule"]["run_history"][run_number as usize - 1]["occurrence_id"]
        );
        assert_eq!(ran["schema_version"], 1);
        assert_eq!(ran["queued"], true);
        assert_eq!(ran["schedule"]["id"], id);
        assert_eq!(ran["schedule"]["run_count"], run_number);
        assert_eq!(ran["schedule"]["last_run_at_ms"], now_ms);
        assert_eq!(ran["schedule"]["next_run_at_ms"], next_slot_ms);
    }
    // The HTTP thread only queues the runs; the scheduler tick dispatches them.
    assert_eq!(service.pending_runs(), 2);
    let stored = || service.store().get(&id).unwrap().unwrap();
    assert_eq!(stored().last_outcome, None);
    let report = service.tick(now_ms);
    assert_eq!((report.succeeded, report.failed), (2, 0));
    assert_eq!(report.store_error, None);
    assert_eq!(service.pending_runs(), 0);
    assert_eq!(
        stored().last_outcome.as_deref(),
        Some(SCHEDULE_OUTCOME_RECORDED)
    );

    // Delete: 200 with the id, then the id is gone.
    let deleted = send_schedules(&access, &delete_req(&item, &hdr));
    assert_eq!(deleted.status, 200);
    assert_eq!(
        body(&deleted),
        json!({"schema_version": 1, "deleted": true, "id": id})
    );
    let again = send_schedules(&access, &delete_req(&item, &hdr));
    assert_eq!(again.status, 404);
    assert_eq!(code(&again), "not_found");
    let listed = body(&send_schedules(&access, &get(SCHEDULES_PATH, &hdr)));
    assert_eq!(
        listed["counts"],
        json!({"total": 1, "active": 0, "paused": 1, "completed": 0})
    );
    assert_eq!(listed["schedules"], json!([nightly]));
}

#[test]
fn schedules_category_create_patch_filter_and_validation() {
    let (access, _service) = ready_schedules();
    let hdr = schedule_auth();

    let autopilot = create_schedule(
        &access,
        json!({
            "name": "Autopilot loop",
            "prompt": "monitor fleet",
            "cadence": {"kind": "interval", "interval_secs": 300},
            "category": "autopilot",
        })
        .to_string()
        .as_bytes(),
    );
    assert_eq!(autopilot["category"], "autopilot");

    let custom = create_schedule(&access, &hourly_schedule("User prompt"));
    assert_eq!(custom["category"], "custom");

    // Filter by ?category=autopilot
    let auto_list = send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?category=autopilot"), &hdr),
    );
    assert_eq!(auto_list.status, 200);
    let auto_body = body(&auto_list);
    assert_eq!(auto_body["counts"]["total"], 1);
    assert_eq!(auto_body["schedules"].as_array().unwrap().len(), 1);
    assert_eq!(auto_body["schedules"][0]["id"], autopilot["id"]);

    // Filter by ?category=custom
    let custom_list = send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?category=custom"), &hdr),
    );
    assert_eq!(custom_list.status, 200);
    let custom_body = body(&custom_list);
    assert_eq!(custom_body["counts"]["total"], 1);
    assert_eq!(custom_body["schedules"][0]["id"], custom["id"]);

    // Invalid category query parameter returns 400 invalid_category.
    let bad_query = send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?category=bogus"), &hdr),
    );
    assert_eq!(bad_query.status, 400);
    assert_eq!(code(&bad_query), "invalid_category");

    // Invalid category in POST returns 400.
    let bad_post = send_schedules(
        &access,
        &post(
            SCHEDULES_PATH,
            &hdr,
            json!({
                "name": "Bad",
                "prompt": "bad",
                "cadence": {"kind": "interval", "interval_secs": 300},
                "category": "bogus",
            })
            .to_string()
            .as_bytes(),
        ),
    );
    assert_eq!(bad_post.status, 400);

    // PATCH updates category from custom to autopilot.
    let custom_id = custom["id"].as_str().unwrap();
    let patched = send_schedules(
        &access,
        &json_request(
            "PATCH",
            &schedule_item(custom_id),
            &hdr,
            json!({"category": "autopilot"}).to_string().as_bytes(),
        ),
    );
    assert_eq!(patched.status, 200);
    assert_eq!(body(&patched)["schedule"]["category"], "autopilot");

    let auto_after = body(&send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?category=autopilot"), &hdr),
    ));
    assert_eq!(auto_after["counts"]["total"], 2);
}

#[test]
fn schedules_list_compact_query_omits_prompt_and_preserves_default_contract() {
    let (access, _service) = ready_schedules();
    let hdr = schedule_auth();

    let big_prompt = format!(
        "Audit queue state across all active worktrees.\n{}",
        "detail-line ".repeat(180)
    );
    let auto_sched = create_schedule(
        &access,
        json!({
            "name": "Autopilot audit",
            "prompt": big_prompt,
            "cadence": {"kind": "interval", "interval_secs": 300},
            "category": "autopilot",
        })
        .to_string()
        .as_bytes(),
    );
    let custom_sched = create_schedule(&access, &hourly_schedule("Custom short"));

    // Default GET /v1/schedules preserves full `prompt` for existing callers/UI.
    let full_resp = send_schedules(&access, &get(SCHEDULES_PATH, &hdr));
    assert_eq!(full_resp.status, 200);
    let full_body = body(&full_resp);
    assert!(full_body.get("compact").is_none());
    let full_rows = full_body["schedules"].as_array().unwrap();
    assert_eq!(full_rows.len(), 2);
    assert!(full_rows.iter().all(|row| row["prompt"].is_string()));

    // ?compact=1 omits `prompt`, includes `prompt_len` + bounded `prompt_preview`,
    // and materially shrinks the serialized wire payload.
    let compact_resp = send_schedules(&access, &get(&format!("{SCHEDULES_PATH}?compact=1"), &hdr));
    assert_eq!(compact_resp.status, 200);
    assert!(
        compact_resp.body.len() < full_resp.body.len(),
        "compact response ({} B) should be smaller than full response ({} B)",
        compact_resp.body.len(),
        full_resp.body.len()
    );
    let compact_body = body(&compact_resp);
    assert_eq!(compact_body["schema_version"], 1);
    assert_eq!(compact_body["compact"], true);
    assert_eq!(compact_body["counts"]["total"], 2);
    let compact_rows = compact_body["schedules"].as_array().unwrap();
    assert_eq!(compact_rows.len(), 2);
    for row in compact_rows {
        assert!(
            row.get("prompt").is_none(),
            "compact row must omit prompt: {row}"
        );
        assert!(row["prompt_len"].as_u64().unwrap() > 0);
        let preview = row["prompt_preview"].as_str().unwrap();
        assert!(!preview.is_empty());
        assert!(
            preview.len() <= crate::schedules::COMPACT_SCHEDULE_PROMPT_PREVIEW_MAX_BYTES,
            "preview exceeded cap: {}",
            preview.len()
        );
    }
    let auto_compact = compact_rows
        .iter()
        .find(|r| r["id"] == auto_sched["id"])
        .unwrap();
    assert_eq!(auto_compact["prompt_len"], big_prompt.trim().len());
    assert!(
        auto_compact["prompt_preview"]
            .as_str()
            .unwrap()
            .ends_with("...")
    );

    let custom_compact = compact_rows
        .iter()
        .find(|r| r["id"] == custom_sched["id"])
        .unwrap();
    assert_eq!(custom_compact["prompt_preview"], "sweep the queue");

    // ?compact=true combined with ?category=autopilot filters and compacts together.
    let filtered_compact = send_schedules(
        &access,
        &get(
            &format!("{SCHEDULES_PATH}?category=autopilot&compact=true"),
            &hdr,
        ),
    );
    assert_eq!(filtered_compact.status, 200);
    let filtered_body = body(&filtered_compact);
    assert_eq!(filtered_body["compact"], true);
    assert_eq!(filtered_body["counts"]["total"], 1);
    assert_eq!(filtered_body["schedules"][0]["id"], auto_sched["id"]);
    assert!(filtered_body["schedules"][0].get("prompt").is_none());

    // ?compact=0 and ?compact=false return full records.
    for off in ["0", "false"] {
        let resp = send_schedules(
            &access,
            &get(&format!("{SCHEDULES_PATH}?compact={off}"), &hdr),
        );
        assert_eq!(resp.status, 200);
        let parsed = body(&resp);
        assert!(parsed.get("compact").is_none());
        assert!(parsed["schedules"][0]["prompt"].is_string());
    }

    // Invalid or duplicate compact parameters fail closed with 400.
    let invalid = send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?compact=yes"), &hdr),
    );
    assert_eq!(invalid.status, 400);
    assert_eq!(code(&invalid), "invalid_compact");

    let dup = send_schedules(
        &access,
        &get(&format!("{SCHEDULES_PATH}?compact=1&compact=0"), &hdr),
    );
    assert_eq!(dup.status, 400);
    assert_eq!(code(&dup), "duplicate_query_parameter");
}
