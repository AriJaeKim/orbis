const REGISTER: &str = "/v1/push/register";
const UNREGISTER: &str = "/v1/push/unregister";

#[test]
fn push_notify_routes_require_bearer_and_strict_objects() {
    let temp = crate::storage::tests::TempDir::new("push-auth");
    let app = launch(temp.path(), true);
    let owner = &app.bearer;
    let url = "https://push.example.org/topic";
    let register = json!({"device_id":"a","endpoint_url":url,"token":"private"}).to_string();
    for path in [REGISTER, UNREGISTER] {
        assert_unauthorized(&send(&post(path, "", b"{}")), path);
        assert_eq!(app.call("POST", path, "wrong", "{}").0, 401);
        assert_eq!(app.call("GET", path, owner, "").0, 405);
        for bad in [
            "null",
            "[]",
            "true",
            r#"["a"]"#,
            r#"{"device_id":"a","device_id":"a"}"#,
        ] {
            assert_eq!(app.call("POST", path, owner, bad).0, 400);
        }
    }
    let array = json!(["a", url, "private"]).to_string();
    assert_eq!(app.call("POST", REGISTER, owner, &array).0, 400);
    assert_eq!(
        app.call("POST", REGISTER, owner, &register),
        (200, json!({"ok":true}))
    );
    let id = r#"{"device_id":"a"}"#;
    assert_eq!(app.call("POST", UNREGISTER, owner, id).0, 200);
    let push = app
        .server
        .rw_options
        .as_ref()
        .unwrap()
        .push
        .as_ref()
        .unwrap();
    assert_eq!(
        push.registry().revoke("operator:a"),
        Err(crate::push_notify::PushError::Inactive)
    );
}

#[test]
fn push_notify_revoked_device_and_cross_device_scope() {
    use crate::push_notify::{Payload, PushError, Severity};
    let temp = crate::storage::tests::TempDir::new("push-mobile");
    let app = launch(temp.path(), true);
    let (status, issued) = app.exchange(&app.bearer, "phone-0001");
    assert_eq!(status, 200);
    let key = issued["token"].as_str().unwrap();
    let id = issued["device"]["device_id"].as_str().unwrap();
    let register = |id: &str| {
        json!({"device_id":id,"endpoint_url":"https://push.example.org/topic","token":"private"})
            .to_string()
    };
    assert_eq!(app.call("POST", REGISTER, key, &register("other")).0, 403);
    assert_eq!(
        app.call("POST", UNREGISTER, key, r#"{"device_id":"other"}"#)
            .0,
        403
    );
    assert_eq!(app.call("POST", REGISTER, key, &register("self")).0, 200);
    assert_eq!(app.disconnect(&app.bearer, id).0, 200);
    assert_eq!(app.call("POST", REGISTER, key, &register(id)).0, 401);
    let sender = app.server.events.push.upgrade().unwrap();
    let receipt = sender
        .try_send(
            &format!("device:{id}"),
            &Payload::generate(Severity::Critical).unwrap(),
        )
        .unwrap();
    assert_eq!(
        receipt.recv_timeout(Duration::from_secs(3)).unwrap(),
        Err(PushError::Inactive)
    );
}

#[test]
fn push_notify_real_alerts_reach_relay_once_per_transition() {
    use crate::{
        host::classify_used_percent,
        resource_telemetry::MemoryAlert,
        push_notify::{PushSender, validate_payload},
    };
    use std::io::{BufRead, BufReader};
    let temp = crate::storage::tests::TempDir::new("push-events");
    let mut app = launch(temp.path(), true);
    let server = &mut app.server;
    server.rw_options.as_mut().unwrap().push = None;
    let sender = Arc::new(PushSender::loopback(temp.path(), server.environment));
    server.bind_push(&sender);
    server.rw_options.as_mut().unwrap().push = Some(sender);
    let relay = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    relay.set_nonblocking(true).unwrap();
    let url = format!("http://{}/topic", relay.local_addr().unwrap());
    let post = |path, data: Value| app.call("POST", path, &app.bearer, &data.to_string()).0;
    for id in ["a", "b"] {
        assert_eq!(
            post(
                REGISTER,
                json!({"device_id":id,"endpoint_url":url,"token":"private"})
            ),
            200
        );
    }
    let receive = |severity: &str, priority: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        let socket = loop {
            match relay.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(5))
                }
                Err(e) => panic!("missing {severity}: {e}"),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(socket);
        let headers: Vec<_> = (&mut reader)
            .lines()
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        assert!(headers.contains(&format!("Priority: {priority}")));
        let n: usize = headers
            .iter()
            .find_map(|h| h.strip_prefix("Content-Length: "))
            .unwrap()
            .parse()
            .unwrap();
        assert!(n <= 256);
        let mut bytes = vec![0; n];
        reader.read_exact(&mut bytes).unwrap();
        validate_payload(&bytes).unwrap();
        let data: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["severity"], severity);
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .unwrap();
        data["event_id"].clone()
    };
    let approval = |risk: &str| {
        json!({"kind":"approval","category":"prod_deploy","risk":risk,
        "title":"private title","summary":"private context","requested_by":"test",
        "run_id":risk,"action_sha256":"a".repeat(64)})
    };
    for risk in ["low", "high", "high"] {
        assert_eq!(post("/v1/runtime-requests", approval(risk)), 201);
    }
    let first = receive("approval", "high");
    assert_eq!(first, receive("approval", "high"));
    assert_eq!(post(UNREGISTER, json!({"device_id":"b"})), 200);
    assert_eq!(post("/v1/estop", json!({"reason":"private reason"})), 200);
    crate::estop::poll(temp.path(), app.server.event_bus());
    assert_ne!(first, receive("estop", "urgent"));
    let mut memory = MemoryAlert::default();
    let start = Instant::now();
    let mut sample = |seconds, percent| {
        memory.observe(
            classify_used_percent(percent).unwrap(),
            start + Duration::from_secs(seconds),
            &app.server.events.push,
        );
    };
    sample(0, 90.1);
    let first_critical = receive("critical", "urgent");
    sample(5, 89.9);
    sample(10, 90.1);
    sample(15, 79.9);
    sample(899, 90.1); // Recovered, but still cooling down.
    // Use an ordered relay event to prove that neither bounce queued another push.
    app.server.events.push.upgrade().unwrap().alert(crate::push_notify::Severity::Approval);
    receive("approval", "high");
    sample(900, 90.1);
    assert_ne!(first_critical, receive("critical", "urgent"));
    sample(1800, 89.9);
    sample(1805, 90.1); // Cooldown expired without recovery.
    sample(1810, 80.0);
    sample(1815, 90.1);
    app.server
        .auto_policy_store()
        .unwrap()
        .approvals
        .request_delegate_review_digest("thread", "private", Utc::now().timestamp_millis())
        .unwrap();
    receive("approval", "high");
}
