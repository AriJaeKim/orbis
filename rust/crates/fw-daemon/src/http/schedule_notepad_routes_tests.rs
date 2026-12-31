use crate::schedules::{
    MAX_NOTEPAD_TOTAL_BYTES, MAX_NOTEPAD_VALUE_BYTES, MAX_SCHEDULE_WRITE_BODY_BYTES,
};

fn put(path: &str, extra: &str, body: &[u8]) -> Vec<u8> {
    json_request("PUT", path, extra, body)
}

fn patch(path: &str, extra: &str, body: &[u8]) -> Vec<u8> {
    json_request("PATCH", path, extra, body)
}

fn delete(path: &str, extra: &str) -> Vec<u8> {
    json_request("DELETE", path, extra, b"")
}

fn notepad_path(id: &str) -> String {
    format!("{SCHEDULE_ITEM_PREFIX}{id}{SCHEDULE_NOTEPAD_SUFFIX}")
}

fn note(access: &ScheduleAccess, path: &str, key: &str, value: &str) -> Response {
    let entry = json!({"key": key, "value": value}).to_string();
    send_schedules(access, &put(path, &schedule_auth(), entry.as_bytes()))
}

#[test]
fn notepad_routes_read_write_and_delete() {
    let (access, _service) = ready_schedules();
    let id = create_schedule(&access, &hourly_schedule("notes"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (path, hdr) = (notepad_path(&id), schedule_auth());
    let read = || body(&send_schedules(&access, &get(&path, &hdr)))["notepad"].clone();
    assert_eq!(read()["entries"], json!([]));
    assert_eq!(read()["max_total_bytes"], json!(MAX_NOTEPAD_TOTAL_BYTES));

    for (key, value) in [("last seen", "v1"), ("b", "2"), ("b", "3")] {
        assert_eq!(note(&access, &path, key, value).status, 200);
    }
    let entries = read()["entries"].clone();
    assert_eq!(entries[0]["value"], json!("3"));
    assert_eq!(entries[1]["key"], json!("last seen"));

    // A delete has to say what it removes.
    for (query, code) in [
        ("", "notepad_key_required"),
        ("?all=false", "invalid_query"),
        ("?key=a&all=true", "invalid_query"),
        ("?other=1", "invalid_query"),
        ("?key=", "invalid_notepad_entry"),
    ] {
        let r = send_schedules(&access, &delete(&format!("{path}{query}"), &hdr));
        assert_eq!((r.status, body(&r)["error"]["code"].as_str()), (400, Some(code)), "{query}");
    }
    let r = send_schedules(&access, &delete(&format!("{path}?key=last%20seen"), &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(read()["entries"].as_array().unwrap().len(), 1);
    let r = send_schedules(&access, &delete(&format!("{path}?all=true"), &hdr));
    assert_eq!(r.status, 200);
    assert_eq!(read()["entries"], json!([]));
}

#[test]
fn notepad_limits_and_bad_requests_are_clear_4xx_errors() {
    let (access, _service) = ready_schedules();
    let id = create_schedule(&access, &hourly_schedule("notes"))["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (path, hdr) = (notepad_path(&id), schedule_auth());
    let code = |r: Response| (r.status, body(&r)["error"]["code"].as_str().unwrap().to_owned());
    let full = "v".repeat(MAX_NOTEPAD_VALUE_BYTES);
    assert_eq!(
        code(note(&access, &path, "k", &format!("{full}v"))),
        (413, "notepad_value_too_large".into())
    );
    for key in ["a", "b", "c"] {
        assert_eq!(note(&access, &path, key, &full).status, 200);
    }
    assert_eq!(code(note(&access, &path, "d", &full)), (409, "notepad_full".into()));
    // A full value at its worst JSON escaping still fits the body limit.
    let escaped = format!(
        r#"{{"key":"a","value":"{}"}}"#,
        "\\u0041".repeat(MAX_NOTEPAD_VALUE_BYTES)
    );
    assert_eq!(send_schedules(&access, &put(&path, &hdr, escaped.as_bytes())).status, 200);

    assert_eq!(code(note(&access, &path, " ", "v")), (400, "invalid_notepad_entry".into()));
    let extra = br#"{"key":"a","value":"v","extra":1}"#;
    assert_eq!(send_schedules(&access, &put(&path, &hdr, extra)).status, 400);
    let r = send_schedules(&access, &get(&format!("{path}?key=a"), &hdr));
    assert_eq!(code(r), (400, "query_not_supported".into()));
    let missing = notepad_path("sched-missing");
    assert_eq!(send_schedules(&access, &get(&missing, &hdr)).status, 404);
    assert_eq!(note(&access, &missing, "a", "v").status, 404);
    assert_eq!(send_schedules(&access, &post(&path, &hdr, b"{}")).status, 405);
    assert_eq!(send_schedules(&access, &get(&path, "")).status, 401);
}

#[test]
fn a_monitor_is_created_replaced_and_removed_over_http() {
    let (access, _service) = ready_schedules();
    let hdr = schedule_auth();
    let with_monitor = |monitor: Value| {
        let mut create: Value = serde_json::from_slice(&hourly_schedule("watch")).unwrap();
        create["monitor"] = monitor;
        create.to_string().into_bytes()
    };
    for bad in [
        json!({"command": ""}),
        json!({"command": "check.sh"}),
        json!({"command": "git", "timeout_ms": 120_001}),
        json!({"command": "git", "shell": true}),
    ] {
        let r = send_schedules(&access, &post(SCHEDULES_PATH, &hdr, &with_monitor(bad.clone())));
        assert_eq!(r.status, 400, "{bad}");
    }
    let made = create_schedule(&access, &with_monitor(json!({"command":"git","args":["--version"]})));
    assert_eq!(made["monitor"]["args"], json!(["--version"]));
    let item = schedule_item(made["id"].as_str().unwrap());
    for (change, expected) in [
        (json!({"monitor":{"command":"git","timeout_ms":5000}}), json!(5000)),
        (json!({"name":"renamed"}), json!(5000)),
        (json!({"monitor":null}), Value::Null),
    ] {
        let r = send_schedules(&access, &patch(&item, &hdr, change.to_string().as_bytes()));
        assert_eq!(r.status, 200, "{}", body(&r));
        assert_eq!(body(&r)["schedule"]["monitor"]["timeout_ms"], expected);
    }
    const { assert!(MAX_SCHEDULE_WRITE_BODY_BYTES > crate::hook_timers::MAX_HOOK_TIMER_WRITE_BODY_BYTES) };
}
