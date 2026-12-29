use super::*;
use crate::threads::{ThreadKey, ThreadStore};

#[test]
fn duplicate_start_receipt_is_unconfirmed() {
    let opts = Delivery { port: 123, mode: DeliveryMode::Queue, request_id: None,
        recheck: None, retry_only: false, via_cli: None };
    assert!(matches!(deliver_with("start", "p", vec![], opts, |_| unreachable!(),
        || Ok(()), |(), _| Ok(br#"{"threadId":"a","threadId":"b"}"#.to_vec())),
        Err(DeliveryError::Unconfirmed)));
}

#[test]
fn ambiguous_start_receipts_are_unconfirmed() {
    for data in [json!({}), json!({"threadId":"../bad"}), json!({"threadId":"p"}),
        json!({"threadId":"one","projectId":"other"}), json!({"threadId":"one","accepted":false})] {
        assert!(matches!(started_thread(&data, "p"), Err(DeliveryError::Unconfirmed)));
    }
    assert_eq!(started_thread(&json!({"threadId":"new","projectId":"p"}), "p").ok(), Some("new"));
}

#[test]
fn refused_runtime_and_missing_cli_release_the_same_mailbox_id_for_retry() {
    let dir = crate::storage::tests::TempDir::new("cli-spawn-retry");
    let opts = Delivery {
        port: 123, mode: DeliveryMode::Queue, request_id: Some("mailbox-1"),
        recheck: None, via_cli: None, retry_only: false,
    };
    let attempt = |available: bool| journal::once(
        Some(dir.path()), "target", b"text".to_vec(), opts, |input| {
            deliver_with("send", "target", input, opts, |_| Err(DeliveryError::Runtime), || Ok(()), |(), bytes| {
                if !available {
                    return run(&mut std::process::Command::new(dir.path().join("missing-cli")), bytes, opts.recheck);
                }
                Ok(json!({"threadId":"target","runId":"run","messageId":"message",
                    "delivery":"queued","status":"queued"}).to_string().into_bytes())
            })
        },
    );
    let first = attempt(false);
    assert_eq!(first.status, 503);
    assert!(String::from_utf8_lossy(&first.body).contains("t3_send_unavailable"));
    assert_eq!(attempt(true).status, 200);
    assert!(String::from_utf8_lossy(&attempt(false).body).contains("replayed"));
}

#[test]
fn only_explicit_runtime_refusal_can_switch_to_queue() {
    for mode in [DeliveryMode::Auto, DeliveryMode::Queue, DeliveryMode::Steer] {
        let dir = crate::storage::tests::TempDir::new("cli-fallback");
        let opts = Delivery {
            port: 123,
            mode,
            request_id: Some("request"),
            recheck: None,
            via_cli: None,
            retry_only: false,
        };
        let response = journal::once(
            Some(dir.path()),
            "target",
            b"text".to_vec(),
            opts,
            |input| {
                deliver_with(
                    "send",
                    "target",
                    input,
                    opts,
                    |_| Err(DeliveryError::Runtime),
                    || Ok(()),
                    |(), bytes| {
                        assert_ne!(mode, DeliveryMode::Steer);
                        assert_eq!(bytes, b"text");
                        Ok(
                            json!({"threadId":"target","runId":"run","messageId":"message",
                    "delivery":"queued","status":"queued"})
                            .to_string()
                            .into_bytes(),
                        )
                    },
                )
            },
        );
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        if mode == DeliveryMode::Steer {
            assert_eq!(response.status, 403);
            assert_eq!(body["error"]["code"], "t3_runtime_restricted");
        } else {
            assert_eq!(response.status, 200);
            assert_eq!(
                body,
                json!({"accepted":true,"source":"t3","thread_id":"target",
                "message_id":"message","run_id":"run","delivery":"queued","delivered_mode":"queued",
                "status":"queued"})
            );
        }
        for err in [
            DeliveryError::Unconfirmed,
            DeliveryError::Interaction,
            DeliveryError::RuntimeChanged,
        ] {
            assert!(
                deliver_with("send", "target", vec![], opts, |_| Err(err), || Ok(()), |(), _| panic!()).is_err()
            );
        }
    }
}

#[test]
fn a_steer_or_an_unclear_send_never_reaches_the_t3_command_line() {
    use DeliveryMode::{Auto, Queue, Steer};
    for (mode, request_id, failure, code) in [
        (Steer, None, DeliveryError::Runtime, "t3_runtime_restricted"),
        (Steer, None, DeliveryError::Unavailable, "t3_send_unavailable"),
        (Queue, None, DeliveryError::Unavailable, "t3_send_unavailable"),
        (Auto, Some("request"), DeliveryError::Unavailable, "t3_send_unavailable"),
        (Auto, None, DeliveryError::Interaction, "t3_runtime_restricted"),
        (Queue, None, DeliveryError::RuntimeChanged, "t3_local_runtime_unavailable"),
        (Auto, None, DeliveryError::Unconfirmed, "t3_delivery_unconfirmed"),
    ] {
        let dir = crate::storage::tests::TempDir::new("no-cli-fallback");
        let opts = Delivery { port: 123, mode, request_id, recheck: None, retry_only: false, via_cli: None };
        let response = journal::once(Some(dir.path()), "target", b"text".to_vec(), opts, |input| {
            deliver_with("send", "target", input, opts, |message| {
                assert_eq!(message, "text");
                Err(failure)
            }, || -> Result<(), _> { panic!("a send must not prepare the command line") }, |(), _| panic!())
        });
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body["error"]["code"], code, "{mode:?}");
    }
}

#[test]
fn cli_rejects_malformed_wrong_target_and_unexpected_answer() {
    for data in [
        json!({}),
        json!({"threadId":"other","runId":"r","messageId":"m","status":"running","delivery":"started"}),
        json!({"threadId":"target","requestId":"r","delivery":"answered"}),
    ] {
        assert!(mcp::cli_receipt(data.to_string().as_bytes(), "target").is_none());
    }
}

#[test]
fn active_question_is_not_masked_by_queued_or_resolved_work() {
    let db = rusqlite::Connection::open_in_memory().unwrap();
    assert!(super::active_question(&db, "one").is_err());
    db.execute_batch("
        CREATE TABLE orchestration_v2_projection_runs(thread_id,ordinal,status,completed_at);
        INSERT INTO orchestration_v2_projection_runs VALUES
            ('one',1,'waiting',NULL), ('one',2,'queued',NULL),
            ('two',1,'waiting',123), ('three',1,'running',NULL);
    ").unwrap();
    assert!(super::active_question(&db, "one").unwrap());
    assert!(!super::active_question(&db, "two").unwrap());
    assert!(!super::active_question(&db, "three").unwrap());
}

fn read_mcp_request(stream: &std::net::TcpStream) -> (String, Option<Value>) {
    use std::io::{BufRead, BufReader, Read};
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    reader.read_line(&mut first).unwrap();
    let method = first.split_whitespace().next().unwrap().to_owned();
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" { break; }
        if let Some(v) = line.strip_prefix("Content-Length: ") { len = v.trim().parse().unwrap(); }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    (method, (!body.is_empty()).then(|| serde_json::from_slice(&body).unwrap()))
}

fn spawn_mcp_loopback(
    mode: &'static str, db_path: std::path::PathBuf, on_notify_sql: Option<&'static str>,
) -> (u16, std::thread::JoinHandle<()>) {
    use std::io::Write;
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut s = listener.accept().unwrap().0;
        let (m, req) = read_mcp_request(&s);
        assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("initialize")));
        if mode == "init_fail" {
            write!(s, "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n").unwrap();
            return;
        }
        let init = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}).to_string();
        write!(s, "HTTP/1.1 200 OK\r\nMcp-Session-Id: s1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init}", init.len()).unwrap();
        let mut s = listener.accept().unwrap().0;
        let (m, req) = read_mcp_request(&s);
        assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("notifications/initialized")));
        if let Some(sql) = on_notify_sql {
            let db = Connection::open(&db_path).unwrap();
            db.busy_timeout(Duration::from_secs(2)).unwrap();
            db.execute_batch(sql).unwrap();
        }
        if mode == "refused" {
            drop(listener);
            write!(s, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
            return;
        }
        write!(s, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
        if mode == "succeed" {
            let mut s = listener.accept().unwrap().0;
            let (m, req) = read_mcp_request(&s);
            assert_eq!((m.as_str(), req.unwrap()["method"].as_str()), ("POST", Some("tools/call")));
            let reply = json!({"jsonrpc":"2.0","id":2,"result":{"structuredContent":{
                "threadId":"one","messageId":"m1","runId":"r1","delivery":"queued","status":"queued"
            }}}).to_string();
            write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
        let mut s = listener.accept().unwrap().0;
        assert_eq!(read_mcp_request(&s).0, "DELETE", "expected MCP session cleanup without extra tools/call");
        write!(s, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    (port, handle)
}

#[test]
fn wire_boundary_persistence_only_commits_immediately_before_mcp_or_cli_send() {
    struct PortProbe(u16);
    impl crate::live_routes::ServiceProbeBackend for PortProbe {
        fn probe_services(&self) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
            [("t3_code".into(), crate::live_routes::LocalServiceStatus { up: true, port: self.0, latency_ms: None })].into()
        }
    }
    let make_env = |port: u16| {
        let dir = crate::storage::tests::TempDir::new("wire-boundary");
        let mut live = LiveServices::new().with_service_prober(std::sync::Arc::new(PortProbe(port)));
        live.bridge_userdata = Some(dir.path().into());
        live.daemon_dir = Some(dir.path().into());
        let profiles = std::sync::Mutex::new(ThreadStore::open(dir.path()).unwrap());
        std::fs::write(dir.path().join("server-runtime.json"), json!({"port":port,"origin":format!("http://127.0.0.1:{port}")}).to_string()).unwrap();
        let db = Connection::open(dir.path().join("statev2.sqlite")).unwrap();
        db.execute_batch(r#"
            CREATE TABLE projection_projects(project_id,archived_at,deleted_at);
            INSERT INTO projection_projects VALUES('p',NULL,NULL);
            CREATE TABLE orchestration_v2_projection_threads(
                thread_id,title,project_id,updated_at,payload_json,archived_at,deleted_at);
            CREATE TABLE orchestration_v2_projection_runs(
                run_id,thread_id,status,ordinal,completed_at,provider,provider_instance_id,payload_json);
            INSERT INTO orchestration_v2_projection_threads VALUES('one','Test','p',0,
                '{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}',NULL,NULL);
            INSERT INTO orchestration_v2_projection_runs VALUES('active','one','running',1,NULL,
                'codex','codex','{"modelSelection":{"instanceId":"codex","model":"gpt-6.3-astra"}}');
        "#).unwrap();
        (dir, live, profiles)
    };
    let excluded = |profiles: &std::sync::Mutex<ThreadStore>| {
        let key = ThreadKey::parse("t3:one").unwrap();
        profiles.lock().unwrap().thread_profile(&key).unwrap().bindings.ml_claude_excluded
    };
    let post = |body: Value| {
        let s = body.to_string();
        format!("POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{s}", s.len())
            .into_bytes()
    };
    let rebind_sql = concat!(
        "UPDATE orchestration_v2_projection_threads SET payload_json=",
        r#"'{"modelSelection":{"instanceId":"claudeAgent","model":"claude-opus-5-5"}}'"#,
    );
    // (a) MCP init failure, (b) mid-handshake rebind/waiting, and (d1) successful MCP wire send.
    for (mode, sql, status, code, persisted) in [
        ("refused", None, 503, "t3_send_unavailable", false),
        ("steer", Some("UPDATE orchestration_v2_projection_runs SET status='waiting'"), 409, "t3_interaction_required", false),
        ("init_fail", None, 503, "t3_send_unavailable", false),
        ("abort", Some(rebind_sql), 409, "t3_thread_not_sendable", false),
        ("auto", Some("UPDATE orchestration_v2_projection_runs SET status='waiting'"), 409, "t3_interaction_required", false),
        ("abort", Some("DROP TABLE orchestration_v2_projection_runs"), 503, "t3_state_unavailable", false),
        ("succeed", None, 200, "queued", true),
    ] {
        let (dir, mut live, profiles) = make_env(0);
        let (port, handle) = spawn_mcp_loopback(mode, dir.path().join("statev2.sqlite"), sql);
        live = live.with_service_prober(std::sync::Arc::new(PortProbe(port)));
        std::fs::write(dir.path().join("server-runtime.json"), json!({"port":port,"origin":format!("http://127.0.0.1:{port}")}).to_string()).unwrap();
        let intent = if matches!(mode, "steer" | "auto") { mode } else { "queue" };
        let raw = post(json!({"message":"review embeddings","mode":intent,"client_request_id":"mcp-1"}));
        let res = respond(|_, verb, id, input, options| {
            deliver_with(verb, id, input, options, |msg| {
                if options.recheck.is_some_and(|c| !c(false)) { return Err(DeliveryError::NotSendable); }
                mcp::send_fixture(dir.path(), id, msg, options)
            }, || panic!("no CLI fallback"), |(), _| panic!())
        }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
        handle.join().unwrap();
        assert_eq!(res.status, status);
        assert!(String::from_utf8_lossy(&res.body).contains(code));
        assert_eq!(excluded(&profiles) == Some(true), persisted, "MCP mode={mode}");
    }
    for (mode, sql, delivered) in [
        ("init_fail", None, false),
        ("abort", Some(rebind_sql), false),
        ("abort", Some("UPDATE orchestration_v2_projection_runs SET status='waiting'"), false),
        ("succeed", None, true),
    ] {
        use crate::wake_inbox::{MessageKind, MessageState, MessageUrgency, NewMessage, WakeInbox, delivery_adapter};
        let (dir, mut live, profiles) = make_env(0);
        let inbox = WakeInbox::open(dir.path()).unwrap();
        let msg = inbox.send_message(NewMessage {
            from: "orbis:sender".into(), to: "t3:one".into(), kind: MessageKind::Note,
            urgency: MessageUrgency::Queue, subject: "review".into(), body: "continue".into(),
            ml_tainted: true, operator_originated: false, refs: vec![], dedupe_key: None, reply_to: None,
        }, chrono::Utc::now()).unwrap().message;
        let key = ThreadKey::parse(&msg.to).unwrap();
        let profile = || profiles.lock().unwrap().thread_profile(&key).unwrap();
        let before = profile();
        let (port, handle) = spawn_mcp_loopback(mode, dir.path().join("statev2.sqlite"), sql);
        live = live.with_service_prober(std::sync::Arc::new(PortProbe(port)));
        std::fs::write(dir.path().join("server-runtime.json"), json!({"port":port,"origin":format!("http://127.0.0.1:{port}")}).to_string()).unwrap();
        delivery_adapter::attempt(&inbox, &profiles, &live, &msg, |live, id, key, input, mode, auth| {
            mailbox_send_with(live, id, key, input, mode, auth, |_, _, id, input, opts| {
                assert!(opts.recheck.unwrap()(false));
                mcp::send_fixture(dir.path(), id, std::str::from_utf8(&input).unwrap(), opts)
            })
        });
        handle.join().unwrap();
        let state = inbox.message_by_id(&msg.id).unwrap().state;
        if delivered {
            assert_eq!(state, MessageState::Delivered);
            assert_eq!(excluded(&profiles), Some(true));
        } else {
            assert_eq!(state, MessageState::Queued);
            assert_eq!(profile().revision, before.revision);
            assert_eq!(excluded(&profiles), before.bindings.ml_claude_excluded);
            assert_ne!(excluded(&profiles), Some(true));
        }
    }
    // (c) CLI pre-spawn local_runtime and client(dir) failures do not persist; (d2) CLI send does persist.
    let (dir, live, profiles) = make_env(3773);
    for (failure, expected_code) in [
        ("runtime", "t3_local_runtime_unavailable"),
        ("client", "t3_send_unavailable"),
        ("spawn", "t3_send_unavailable"),
    ] {
        std::fs::write(dir.path().join("server-runtime.json"), r#"{"port":3773,"origin":"http://127.0.0.1:3773"}"#).unwrap();
        let raw = post(json!({"message":"review embeddings"}));
        let res = respond(|d, verb, id, input, options| {
            deliver_with(verb, id, input, options, |_| Err(DeliveryError::Unavailable), || {
                if failure == "runtime" {
                    std::fs::write(d.join("server-runtime.json"), r#"{"port":9999,"origin":"http://127.0.0.1:9999"}"#).unwrap();
                }
                if !local_runtime(d, options.port) { return Err(DeliveryError::RuntimeChanged); }
                if failure == "spawn" {
                    return Ok(std::process::Command::new(d.join("missing-cli")));
                }
                client(Path::new("")).map_err(|_| DeliveryError::Unavailable)
            }, |mut cmd, input| run(&mut cmd, input, options.recheck))
        }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
        assert_eq!(res.status, 503);
        assert!(String::from_utf8_lossy(&res.body).contains(expected_code));
        assert_ne!(excluded(&profiles), Some(true));
    }
    std::fs::write(dir.path().join("server-runtime.json"), r#"{"port":3773,"origin":"http://127.0.0.1:3773"}"#).unwrap();
    let raw = post(json!({"message":"review embeddings"}));
    let res = respond(|d, verb, id, input, options| {
        deliver_with(verb, id, input, options, |_| Err(DeliveryError::Unavailable), || {
            if !local_runtime(d, options.port) { return Err(DeliveryError::RuntimeChanged); }
            Ok(())
        }, |(), bytes| {
            let mut cmd = std::process::Command::new("git");
            let echoed = run(cmd.arg("stripspace"), bytes, options.recheck)?;
            assert_eq!(String::from_utf8(echoed).unwrap().trim(), "review embeddings");
            Ok(json!({"threadId":"one","runId":"r1","messageId":"m1","delivery":"queued","status":"queued"}).to_string().into_bytes())
        })
    }, &crate::http::parse_head(&raw).unwrap(), Target::Thread("one"), Some(&live), Some(dir.path()), Some(&profiles), |_| panic!());
    assert_eq!(res.status, 200);
    assert_eq!(excluded(&profiles), Some(true));
}
