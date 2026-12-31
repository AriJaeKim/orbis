use crate::schedules::{DispatchedOccurrenceOutcome, OccurrenceStatus};

const INCIDENTS: &str = fw_contract::schedule_incidents::INCIDENTS;

fn fail_once(service: &ScheduleService, id: &str, text: &str) {
    let (_, run) = service.store().run_now(id, 1_000).unwrap();
    let receipt = DispatchedOccurrenceOutcome {
        tool_calls_attempted: None,
        no_change: false,
        schedule_id: id.into(),
        occurrence_id: run.occurrence_id,
        status: OccurrenceStatus::Failed,
        finished_at_ms: 2_000,
        outcome: text.into(),
    };
    service.store().record_tick_outcomes(&[receipt]).unwrap();
}

fn update(access: &ScheduleAccess, id: &str, input: &str) -> Response {
    let path = format!("{INCIDENTS}/{id}");
    send_schedules(access, &json_request("PATCH", &path, &schedule_auth(), input.as_bytes()))
}

#[test]
fn incidents_are_listed_acknowledged_and_resolved() {
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let list = || body(&send_schedules(&access, &get(INCIDENTS, &hdr)));
    let empty = list();
    assert_eq!((&empty["incidents"], &empty["unresolved_count"]), (&json!([]), &json!(0)));

    let id = create_schedule(&access, &hourly_schedule("sweep"))["id"].as_str().unwrap().to_owned();
    fail_once(&service, &id, "error: provider_error: token hunter2 rejected");
    let r = send_schedules(&access, &get(INCIDENTS, &hdr));
    assert!(!String::from_utf8_lossy(&r.body).contains("hunter2"));
    let row = body(&r)["incidents"][0].clone();
    assert_eq!(row["schedule_name"], json!("sweep"));
    assert_eq!(row["reason"], json!("provider_error"));
    assert_eq!((&row["kind"], &row["status"]), (&json!("failure"), &json!("open")));

    let incident = row["id"].to_string();
    let r = update(&access, &incident, r#"{"status":"acknowledged"}"#);
    assert_eq!((r.status, &body(&r)["incident"]["status"]), (200, &json!("acknowledged")));
    assert_eq!(list()["unresolved_count"], json!(1));
    let r = update(&access, &incident, r#"{"status":"resolved"}"#);
    assert_eq!((r.status, &body(&r)["incident"]["resolution"]), (200, &json!("manual")));
    assert_eq!(list()["unresolved_count"], json!(0));
}

#[test]
fn incident_routes_need_auth_and_refuse_bad_requests() {
    let (access, service) = ready_schedules();
    let hdr = schedule_auth();
    let id = create_schedule(&access, &hourly_schedule("sweep"))["id"].as_str().unwrap().to_owned();
    fail_once(&service, &id, "boom");

    assert_eq!(send_schedules(&access, &get(INCIDENTS, "")).status, 401);
    let anonymous = json_request("PATCH", &format!("{INCIDENTS}/1"), "", br#"{"status":"resolved"}"#);
    assert_eq!(send_schedules(&access, &anonymous).status, 401);

    for input in [r#"{"status":"open"}"#, r#"{"status":"resolved","note":"x"}"#, "{}", ""] {
        assert_eq!(update(&access, "1", input).status, 400, "{input}");
    }
    assert_eq!(update(&access, "99", r#"{"status":"resolved"}"#).status, 404);
    for bad in ["0", "-1", "01", "x", "1/2"] {
        assert_eq!(update(&access, bad, r#"{"status":"resolved"}"#).status, 404, "{bad}");
    }
    let r = send_schedules(&access, &get(&format!("{INCIDENTS}?limit=1"), &hdr));
    assert_eq!(r.status, 400);
    assert_eq!(send_schedules(&access, &json_request("POST", INCIDENTS, &hdr, b"{}")).status, 405);
    assert_eq!(service.store().incidents().unwrap()[0].acknowledged_at_ms, None);
}
