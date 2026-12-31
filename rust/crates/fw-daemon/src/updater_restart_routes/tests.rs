use super::*;
use crate::runtime::RelaunchPlan;

fn head<'a>(method: &'a str, body: &'a [u8]) -> Head<'a> {
    Head {
        tls_group: "unknown",
        secure_cookie: false,
        host: None,
        origin: None,
        method,
        path: "/v1/updater/restart-when-idle",
        query: None,
        range: None, if_range: None, if_match: None,
        if_none_match: None,
        if_modified_since: None,
        authorization: None,
        cookie: None,
        accept: None,
        accept_encoding: None,
        last_event_id: None,
        fw_run_id: None,
        content_type: None,
        content_length: None,
        body_start: 0,
        body,
    }
}

fn armed() -> RestartControl {
    let control = RestartControl::default();
    control.arm(Ok(RelaunchPlan {
        runner: "fw-daemon".into(),
        staging: false,
    }));
    control
}

fn call(control: &RestartControl, route: RestartRoute, body: &str) -> (u16, Value) {
    let dir = Path::new("no-such-state-dir");
    let response = respond(route, &head("POST", body.as_bytes()), Some((control, dir)));
    (response.status, serde_json::from_slice(&response.body).unwrap())
}

#[test]
fn a_restart_can_be_requested_once_and_cancelled_by_its_id() {
    let control = armed();
    let (status, begun) = call(&control, RestartRoute::WhenIdle, "");
    assert_eq!(status, 202);
    assert_eq!(begun["restart"]["state"], "draining");
    assert_eq!(begun["restart"]["on_deadline"], "reopen");
    assert!(!control.gate().is_open());

    let (status, second) = call(&control, RestartRoute::WhenIdle, "{}");
    assert_eq!((status, &second["error"]["code"]), (409, &json!("restart_in_progress")));
    assert_eq!(second["restart"]["request_id"], begun["request_id"]);

    let (status, wrong) = call(&control, RestartRoute::Cancel, r#"{"request_id":"other"}"#);
    assert_eq!((status, &wrong["error"]["code"]), (409, &json!("restart_request_mismatch")));

    let id = json!({"request_id": begun["request_id"]}).to_string();
    let (status, cancelled) = call(&control, RestartRoute::Cancel, &id);
    assert_eq!((status, &cancelled["restart"]["state"]), (200, &json!("serving")));
    assert!(control.gate().is_open());

    let (status, idle) = call(&control, RestartRoute::Cancel, &id);
    assert_eq!((status, &idle["error"]["code"]), (409, &json!("restart_not_draining")));
}

#[test]
fn force_needs_an_explicit_acknowledgement_and_cannot_be_undone() {
    let control = armed();
    let (_, begun) = call(&control, RestartRoute::WhenIdle, r#"{"deadline_s":60}"#);
    let id = begun["request_id"].clone();
    for body in [json!({"request_id": id}), json!({"request_id": id, "interrupt_running_work": false})] {
        let (status, refused) = call(&control, RestartRoute::Force, &body.to_string());
        assert_eq!(status, 400);
        assert_eq!(refused["error"]["code"], "interrupt_running_work_required");
    }
    let body = json!({"request_id": id, "interrupt_running_work": true}).to_string();
    assert_eq!(call(&control, RestartRoute::Force, &body).0, 202);
    let cancel = json!({"request_id": id}).to_string();
    let (status, late) = call(&control, RestartRoute::Cancel, &cancel);
    assert_eq!((status, &late["error"]["code"]), (409, &json!("restart_committed")));
}

#[test]
fn malformed_requests_change_nothing() {
    let control = armed();
    for (body, code) in [
        ("{", "invalid_json"),
        (r#"{"deadline":60}"#, "invalid_request"),
        (r#"{"on_deadline":"later"}"#, "invalid_request"),
        (r#"{"deadline_s":9}"#, "invalid_deadline"),
        (r#"{"deadline_s":1801}"#, "invalid_deadline"),
    ] {
        let (status, refused) = call(&control, RestartRoute::WhenIdle, body);
        assert_eq!((status, &refused["error"]["code"]), (400, &json!(code)), "{body}");
    }
    let dir = Path::new("no-such-state-dir");
    let get = respond(RestartRoute::WhenIdle, &head("GET", b""), Some((&control, dir)));
    assert_eq!(get.status, 405);
    let mut query = head("POST", b"");
    query.query = Some("now=1");
    assert_eq!(respond(RestartRoute::WhenIdle, &query, Some((&control, dir))).status, 400);
    assert!(control.gate().is_open());
}

#[test]
fn a_daemon_that_cannot_replace_itself_says_why() {
    let control = RestartControl::default();
    control.arm(Err("run_overrides"));
    let (status, refused) = call(&control, RestartRoute::WhenIdle, "");
    assert_eq!((status, &refused["error"]["code"]), (409, &json!("restart_unsupported")));
    assert_eq!(refused["restart"]["unsupported_reason"], "run_overrides");
}

#[test]
fn status_reports_the_restart_beside_an_updater_error() {
    let control = armed();
    let dir = Path::new("no-such-state-dir");
    for (status, code) in [
        (403, "managed_updates_disabled"),
        (410, "updater_removed"),
        (503, "endpoint_unavailable"),
    ] {
        let response = with_restart(error(status, code), Some((&control, dir)));
        assert_eq!(response.status, status);
        let length = response.header("Content-Length").map(str::to_owned);
        assert!(length.is_none_or(|n| n == response.body.len().to_string()));
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"]["code"], code);
        assert_eq!(body["restart"]["state"], "serving");
    }
    let bad = with_restart(error(400, "unknown_query_parameter"), Some((&control, dir)));
    let body: Value = serde_json::from_slice(&bad.body).unwrap();
    assert!(body.get("restart").is_none());
}
