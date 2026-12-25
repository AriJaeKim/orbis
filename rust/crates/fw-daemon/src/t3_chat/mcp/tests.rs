use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};
const THREAD: &str = "mcp:launch:1";

fn fixture(delivery: &str) -> Value {
    json!({"threadId": THREAD, "messageId":"msg:1", "runId":"run:one%3A1", "delivery":delivery, "status":"running"})
}

#[test]
fn distinguish_delivery_outcomes_without_trusting_unrelated_results() {
    use DeliveryMode::*;
    for (delivery, auto, queue, steer) in [
        ("started", true, true, true),
        ("steered", true, false, true),
        ("queued", true, true, true),
        ("restarted", false, false, false),
        ("unknown", false, false, false),
    ] {
        let raw = fixture(delivery);
        let structured = json!({"isError":false, "structuredContent":raw});
        let text = json!({"content":[{"type":"text","text":raw.to_string()}]});
        for (mode, allowed) in [(Auto, auto), (Queue, queue), (Steer, steer)] {
            let value = receipt(&structured, THREAD, mode);
            assert_eq!(value.is_some(), allowed);
            assert_eq!(receipt(&text, THREAD, mode), value);
            if let Some(value) = value {
                assert_eq!(value["delivery"], delivery);
                assert_eq!(value["delivered_mode"], delivery);
                assert_eq!(value["run_id"], "run:one%3A1");
            }
        }
    }
    for (field, bad) in [
        ("threadId", "other"),
        ("messageId", ""),
        ("runId", "a\r\nb"),
        ("status", "unknown"),
    ] {
        let mut data = fixture("steered");
        data[field] = json!(bad);
        assert_eq!(
            receipt(&json!({"structuredContent":data}), THREAD, Auto),
            None
        );
    }
    let data = fixture("queued");
    for bad in [
        json!({"isError":true, "structuredContent":data}),
        json!({"structuredContent":null,"content":[{"type":"text","text":data.to_string()}]}),
        json!({"content":[{"type":"text","text":data.to_string()},{"type":"text","text":"{}"}]}),
    ] {
        assert_eq!(receipt(&bad, THREAD, Auto), None);
    }
}

fn accept(listener: &TcpListener) -> TcpStream {
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                stream
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                return stream;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < until => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => panic!("missing loopback request"),
        }
    }
}

fn read(stream: &TcpStream, method: &str, sid: bool) -> Option<Value> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    assert_eq!(line, format!("{method} /mcp HTTP/1.1\r\n"));
    let mut length = None;
    let mut matching = false;
    let mut authorized = false;
    loop {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if line == "\r\n" {
            break;
        }
        if let Some(len) = line.strip_prefix("Content-Length: ") {
            length = Some(len.trim().parse::<usize>().unwrap());
        }
        if line.starts_with("Mcp-Session-Id:") {
            assert!(!matching);
            matching = line == "Mcp-Session-Id: example\r\n";
        }
        if line == "Authorization: Bearer fixture-only\r\n" {
            authorized = true;
        }
    }
    assert!(authorized);
    assert_eq!(matching, sid);
    let mut bytes = vec![0; length.unwrap()];
    reader.read_exact(&mut bytes).unwrap();
    if bytes.is_empty() {
        None
    } else {
        Some(wire::parse(&bytes).unwrap())
    }
}

fn exchange(lost_reply: bool, mode: DeliveryMode, outcome: &'static str) -> Result<Value, Failure> {
    let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    server.set_nonblocking(true).unwrap();
    let port = server.local_addr().unwrap().port();
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let allowed = Arc::new(AtomicBool::new(true));
    let binding = Arc::clone(&allowed);
    let handler = thread::spawn(move || {
        {
            let mut s = accept(&server);
            let init = read(&s, "POST", false).unwrap();
            assert_eq!(init["method"], "initialize");
            let body =
                json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL}}).to_string();
            write!(
                s,
                concat!(
                    "HTTP/1.1 100 Continue\r\nMcp-Session-Id: ignored\r\n\r\n",
                    "HTTP/1.1 200 OK\r\nMCP-SESSION-ID: example\r\n",
                    "Content-Type: application/json; charset=utf-8\r\n",
                    "Content-Length: {}\r\n\r\n{}"
                ),
                body.len(),
                body
            ).unwrap();
        }
        {
            let mut s = accept(&server);
            let notify = read(&s, "POST", true).unwrap();
            assert_eq!(notify["method"], "notifications/initialized");
            assert!(notify.get("id").is_none());
            if outcome == "rebound" {
                binding.store(false, Ordering::Release);
            }
            write!(s, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
        }
        if outcome != "rebound" {
            let mut s = accept(&server);
            let call = read(&s, "POST", true).unwrap();
            assert_eq!(
                call,
                json!({
                    "jsonrpc":"2.0","id":2,"method":"tools/call",
                    "params":{"name":"t3_thread_send","arguments":{
                        "threadId":THREAD,"message":"new input \u{754c}",
                        "mode":mode,"clientRequestId":"draft-7"
                    }}
                })
            );
            if !lost_reply {
                let reply =
                    json!({"jsonrpc":"2.0","id":2,"result":{"structuredContent":fixture(outcome)}});
                let body = format!("event: message\ndata: {reply}\n\n");
                write!(s,"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",body.len()).unwrap();
            }
        }
        let mut s = accept(&server);
        // Even on lost replies the next request must be cleanup, never a resend.
        assert_eq!(read(&s, "DELETE", true), None);
        write!(s, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n").unwrap();
    });
    let dir = runtime(port);
    let pool: &'static pool::Pool = Box::leak(Box::new(pool::Pool::new()));
    let sent = send_with(
        pool,
        dir.path(),
        THREAD,
        "new input \u{754c}",
        Delivery {
            port,
            mode,
            request_id: Some("draft-7"),
            retry_only: false,
            recheck: Some(&|_| allowed.load(Ordering::Acquire)), waiting: false,
        },
        || Some(client::LocalClient::fixture("fixture-only")),
    );
    pool.close();
    handler.join().unwrap();
    sent
}

fn runtime(port: u16) -> crate::storage::tests::TempDir {
    let dir = crate::storage::tests::TempDir::new("t3-pool");
    let data = json!({"port":port,"origin":format!("http://127.0.0.1:{port}")});
    std::fs::write(dir.path().join("server-runtime.json"), data.to_string()).unwrap();
    dir
}

#[path = "pool_tests.rs"]
mod pool_tests;

#[test]
fn rebind_during_initialization_closes_without_tool_call() {
    assert_eq!(exchange(false, DeliveryMode::Queue, "rebound"), Err(Failure::NotSendable));
}

#[test]
fn local_send_negotiates_once_and_reports_the_actual_delivery() {
    for (mode, kind) in [
        (DeliveryMode::Steer, "steered"),
        // T3 accepted the message but did not steer it. Never claim that it did.
        (DeliveryMode::Steer, "queued"),
        (DeliveryMode::Steer, "started"),
        (DeliveryMode::Auto, "queued"),
        (DeliveryMode::Queue, "started"),
    ] {
        let response = exchange(false, mode, kind).unwrap();
        assert_eq!(response["delivery"], kind);
        assert_eq!(response["delivered_mode"], kind);
        assert_eq!(response["thread_id"], THREAD);
        assert_eq!(response["accepted"], true);
    }
}

#[test]
fn only_explicit_refusals_are_safe_to_reconcile() {
    for (code, expected) in [
        ("thread_not_sendable", Failure::NotSendable),
        ("runtime_mode_escalation_denied", Failure::Runtime),
        ("interaction_mode_escalation_denied", Failure::Interaction),
        ("invalid_request", Failure::Unconfirmed),
        ("other", Failure::Unconfirmed),
    ] {
        let data = json!({"code":code,"message":"upstream detail"});
        assert_eq!(
            refusal(&json!({"isError":true, "structuredContent":data})),
            expected
        );
        assert_eq!(
            refusal(&json!({"isError":true, "content":[{"type":"text","text":data.to_string()}]})),
            expected
        );
        assert_eq!(
            refusal(&json!({"structuredContent":data})),
            Failure::Unconfirmed
        );
    }
}

#[test]
fn lost_reply_or_wrong_mode_never_retries_the_send() {
    assert_eq!(
        exchange(true, DeliveryMode::Auto, "steered"),
        Err(Failure::Unconfirmed)
    );
    assert_eq!(
        exchange(false, DeliveryMode::Queue, "steered"),
        Err(Failure::Unconfirmed)
    );
}

#[test]
fn watchdog_send_encodes_restart_fresh_context_and_steer_payloads() {
    for (mode, expected_args, delivery) in [
        (
            WatchdogMode::RestartFresh,
            json!({
                "threadId": THREAD,
                "message": "watchdog restart",
                "mode": "restart",
                "freshContext": true,
                "clientRequestId": "fw-watchdog-restart-abc123",
            }),
            "restarted",
        ),
        (
            WatchdogMode::Steer,
            json!({
                "threadId": THREAD,
                "message": "watchdog steer",
                "mode": "steer",
                "clientRequestId": "fw-watchdog-steer-abc123",
            }),
            "steered",
        ),
    ] {
        let server = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        server.set_nonblocking(true).unwrap();
        let port = server.local_addr().unwrap().port();
        let expected = expected_args.clone();
        let handler = thread::spawn(move || {
            {
                let mut s = accept(&server);
                let _ = read(&s, "POST", false).unwrap();
                let body = json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":PROTOCOL}})
                    .to_string();
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nMCP-SESSION-ID: example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    body.len(),
                    body
                )
                .unwrap();
            }
            {
                let mut s = accept(&server);
                let _ = read(&s, "POST", true).unwrap();
                write!(s, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
            }
            {
                let mut s = accept(&server);
                let call = read(&s, "POST", true).unwrap();
                assert_eq!(
                    call,
                    json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": {
                            "name": "t3_thread_send",
                            "arguments": expected,
                        }
                    })
                );
                let reply = json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "result": {"structuredContent": fixture(delivery)}
                });
                let body = format!("event: message\ndata: {reply}\n\n");
                write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
                    body.len()
                )
                .unwrap();
            }
            let mut s = accept(&server);
            assert_eq!(read(&s, "DELETE", true), None);
            write!(s, "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n").unwrap();
        });
        let dir = runtime(port);
        let pool: &'static pool::Pool = Box::leak(Box::new(pool::Pool::new()));
        let msg = expected_args["message"].as_str().unwrap();
        let req_id = expected_args["clientRequestId"].as_str().unwrap();
        let sent = send_watchdog_with(
            pool,
            dir.path(),
            port,
            THREAD,
            msg,
            mode,
            req_id,
            None,
            || Some(client::LocalClient::fixture("fixture-only")),
        )
        .unwrap();
        pool.close();
        handler.join().unwrap();
        assert_eq!(sent["delivery"], delivery);
        assert_eq!(sent["thread_id"], THREAD);
    }
}
