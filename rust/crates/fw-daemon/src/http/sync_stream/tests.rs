use super::*;
use crate::auth_store::device_credentials::{self, Issued};
use crate::sse::{BusConfig, EventBus, LiveEvent};
use crate::ui_theme::UiThemeStore;
use obp::*;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const UPGRADE: &str = "GET /v1/sync/stream HTTP/1.1\r\nHost: localhost\r\n\
    Connection: keep-alive, Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\n\
    Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: other, obp.v1\r\n";

fn request(token: &str) -> String {
    format!("{UPGRADE}Authorization: Bearer {token}\r\n\r\n")
}

fn masked(first: u8, payload: &[u8]) -> Vec<u8> {
    let mut data = vec![first];
    if payload.len() > 125 {
        data.push(254);
        data.extend((payload.len() as u16).to_be_bytes());
    } else {
        data.push(128 | payload.len() as u8);
    }
    let mask = [1, 2, 3, 4];
    data.extend(mask);
    data.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    data
}

fn receive(input: &mut impl Read, opcode: u8) -> Vec<u8> {
    let mut header = [0; 2];
    input.read_exact(&mut header).unwrap();
    assert_eq!(header[0], 128 | opcode);
    assert_eq!(header[1] & 128, 0);
    let len = match header[1] {
        126 => {
            input.read_exact(&mut header).unwrap();
            u16::from_be_bytes(header) as usize
        }
        127 => {
            let mut bytes = [0; 8];
            input.read_exact(&mut bytes).unwrap();
            u64::from_be_bytes(bytes) as usize
        }
        n => n as usize,
    };
    let mut result = vec![0; len];
    input.read_exact(&mut result).unwrap();
    result
}

fn frame(input: &mut impl Read, kind: u8) -> Frame {
    let frame = Frame::decode(&receive(input, 2)).unwrap();
    assert_eq!(frame.kind, kind);
    assert_eq!(frame.codec, CODEC_RAW);
    frame
}

fn body(frame: Frame) -> Value {
    serde_json::from_slice(&frame.payload).unwrap()
}

fn server(dir: &std::path::Path) -> LoopbackServer {
    LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_rw_options(dir.to_owned(), dir.join("skills"))
}

fn connect(server: &LoopbackServer, raw: &str, status: u16) -> BufReader<TcpStream> {
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    socket.write_all(raw.as_bytes()).unwrap();
    assert!(
        server
            .serve_one(&Snapshot {
                status: &json!({}).into(),
                providers: &Value::Null
            })
            .unwrap()
    );
    let mut client = BufReader::new(socket);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert!(client.read_line(&mut head).unwrap() > 0);
    }
    assert!(head.starts_with(&format!("HTTP/1.1 {status} ")), "{head}");
    assert!(!head.contains("text/event-stream"));
    if status == 101 {
        assert!(head.contains("Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        assert!(head.contains("Sec-WebSocket-Protocol: obp.v1"));
    }
    client
}

fn hello(server: &LoopbackServer, credential: &str) -> (BufReader<TcpStream>, Hello) {
    let mut client = connect(server, &request(credential), 101);
    let hello = Hello::decode(&receive(&mut client, 2)).unwrap();
    (client, hello)
}

fn write(client: &mut BufReader<TcpStream>, wire: &[u8]) {
    client.get_mut().write_all(&masked(0x82, wire)).unwrap();
}

fn command(key: &str, revision: u64) -> Vec<u8> {
    Frame::encode(
        COMMAND,
        CODEC_RAW,
        ENTITIES,
        &serde_json::to_vec(&json!({
            "client_request_id":key, "patch":{"expected_revision":revision,"reset":true}
        }))
        .unwrap(),
    )
    .unwrap()
}

#[test]
fn idle_wait_sleeps_until_deadline_or_socket_or_publication() {
    let bus = EventBus::new();
    let snap = Snapshot {
        status: &json!({}).into(),
        providers: &Value::Null,
    };
    let feed = Feed::subscribe(&bus, &snap, [0; 32]).unwrap();
    let shutdown = AtomicBool::new(false);
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut peer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let stream = HttpStream::from(listener.accept().unwrap().0);
    let start = Instant::now();
    let wait = next_wait(start, start, None, None);
    assert!(wait > Duration::from_secs(19) && wait <= WS_PING_INTERVAL);
    assert!(
        !feed
            .wait_readable(&stream, true, &shutdown, Duration::from_millis(180))
            .unwrap()
    );
    assert!(start.elapsed() >= Duration::from_millis(150));

    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(30));
            bus.publish(LiveEvent::heartbeat_now());
        });
        let start = Instant::now();
        assert!(
            !feed
                .wait_readable(&stream, true, &shutdown, Duration::from_secs(3))
                .unwrap()
        );
        assert!(start.elapsed() < Duration::from_secs(2));
    });
    peer.write_all(&[1]).unwrap();
    assert!(
        feed.wait_readable(&stream, false, &shutdown, Duration::from_secs(1))
            .unwrap()
    );
}

#[test]
fn sync_stream_reconnect_revocation_and_replay_100_cycles() {
    let dir = crate::storage::tests::temp_root("obp-cycles");
    let store = UiThemeStore::new(&dir);
    let mut old_epoch = 0;
    for i in 0..100 {
        let server = server(&dir);
        let now = Utc::now().timestamp() as u64;
        let env = server.environment;
        let Issued::Granted(key, device) =
            device_credentials::issue(&dir, env, "test-obp-client", "Phone", now).unwrap()
        else {
            panic!("device issue")
        };
        let (mut client, mut first) = hello(&server, &key);
        let epoch = first.epoch;
        assert_ne!(old_epoch, epoch);
        first.epoch = old_epoch;
        first.capabilities_mask = feed::THEME_PATCH;
        old_epoch = epoch;
        let bus = server.event_bus();
        // A publication between subscribe and completion of HELLO must survive.
        let live = bus.publish(LiveEvent::heartbeat_now());
        write(&mut client, &first.encode().unwrap());
        let snapshot = body(frame(&mut client, SNAPSHOT));
        assert_eq!(snapshot["epoch"], epoch);
        assert_eq!(snapshot["cursor"], 0);
        assert_eq!(snapshot["theme"]["revision"], i);
        assert_eq!(body(frame(&mut client, ENTITY_DELTA))["id"], live.id);
        let wire = command(&format!("update-{i}"), i);
        write(&mut client, &wire);
        // Drop the connection after commit, before consuming the receipt.
        let mut first_byte = [0];
        client.get_mut().read_exact(&mut first_byte).unwrap();
        assert_eq!(first_byte, [0x82]);
        drop(client);
        let (mut client, mut second) = hello(&server, &key);
        second.capabilities_mask = feed::THEME_PATCH;
        second.cursor = 0;
        write(&mut client, &second.encode().unwrap());
        assert_eq!(body(frame(&mut client, ENTITY_DELTA))["id"], live.id);
        let theme = body(frame(&mut client, ENTITY_DELTA));
        assert_eq!(theme["event"]["revision"], i + 1);
        write(&mut client, &wire);
        let receipt = body(frame(&mut client, RECEIPT));
        assert_eq!(receipt["body"]["revision"], i + 1);
        assert_eq!(receipt["body"]["client_request_id"], format!("update-{i}"));
        assert!(device_credentials::revoke(&dir, env, &device.id, now).unwrap());
        // Revocation can close the socket before the command reaches the worker.
        let _ = client
            .get_mut()
            .write_all(&masked(0x82, &command("forbidden", i + 1)));
        if client.fill_buf().unwrap().first() == Some(&0x82) {
            assert_eq!(body(frame(&mut client, ERROR))["status"], 401);
        }
        assert_eq!(receive(&mut client, 8), 1008u16.to_be_bytes());
        assert_eq!(store.load().unwrap().revision, i + 1);
        connect(&server, &request(&key), 401);
        connect(
            &server,
            &request(TOKEN).replace("Host:", "Origin: http://other\r\nHost:"),
            403,
        );
        let (mut client, mut mismatch) = hello(&server, TOKEN);
        mismatch.schema_hash[0] ^= 1;
        write(&mut client, &mismatch.encode().unwrap());
        assert_eq!(
            body(frame(&mut client, ERROR))["error"],
            "schema_or_bundle_mismatch"
        );
        assert_eq!(receive(&mut client, 8), 1008u16.to_be_bytes());
    }
    assert_eq!(store.load().unwrap().revision, 100);
}

#[test]
fn phone_feed_gap_scalar_budget_and_sensitive_replays() {
    let dir = crate::storage::tests::temp_root("obp-gap");
    let server = server(&dir);
    let raw = request(TOKEN);
    let head = parse_head(raw.as_bytes()).unwrap();
    let caller = Caller::new(
        &server,
        &head,
        raw.as_bytes(),
        server.local_addr().unwrap(),
        false,
    );
    let status = json!({
        "weekly_left_m": 1.0, "session_left_m": 1.0,
        "updated_at": "2026-12-09T18:00:00Z", "reset": "2026-12-11T22:00:00Z"
    });
    let snap = Snapshot {
        status: &status.clone().into(),
        providers: &Value::Null,
    };
    let bus = EventBus::with_config(BusConfig {
        replay_capacity: 1,
        subscriber_queue_capacity: 1,
        ..Default::default()
    })
    .unwrap();
    for i in 1..=100 {
        for domain in [APPROVALS, SECRETS, ESTOP] {
            let raw = Frame::encode(COMMAND, CODEC_RAW, domain, &command("never", 0)).unwrap();
            let message = Frame::decode(&raw).unwrap();
            assert_eq!(message.codec, CODEC_RAW);
            assert_eq!(caller.execute(&message).status, 403);
            assert_eq!(caller.execute(&message).status, 403);
            assert_eq!(
                Frame::encode(COMMAND, CODEC_DEFLATE_DICT, domain, b""),
                Err(obp::ObpError::CompressionForbiddenForSensitiveDomain)
            );
        }
        bus.publish(LiveEvent::heartbeat_now());
        bus.publish(LiveEvent::heartbeat_now());
        let mut feed = Feed::subscribe(&bus, &snap, [0; 32]).unwrap();
        let mut client = Hello::decode(&feed.hello.encode().unwrap()).unwrap();
        client.cursor -= 2;
        client.capabilities_mask = 0;
        let mut out = Vec::new();
        assert!(feed.negotiate(&mut out, &caller, client).unwrap());
        assert_eq!(
            body(frame(&mut out.as_slice(), SNAPSHOT))["cursor"],
            bus.latest_id()
        );
        out.clear();
        // Eviction after the snapshot must replace state, never skip a revision.
        bus.publish(LiveEvent::heartbeat_now());
        bus.publish(LiveEvent::heartbeat_now());
        assert!(feed.poll(&mut out, &caller, Duration::ZERO).unwrap());
        assert_eq!(
            body(frame(&mut out.as_slice(), SNAPSHOT))["cursor"],
            bus.latest_id()
        );
        drop(feed);
        let mut feed = Feed::subscribe(&bus, &snap, [0; 32]).unwrap();
        let client = Hello::decode(&feed.hello.encode().unwrap()).unwrap();
        assert!(feed.negotiate(&mut out, &caller, client).unwrap());
        let mut snapshot = status.clone();
        snapshot["weekly_left_m"] = json!(f64::from(10 + i) / 10.0);
        snapshot["estop"] = json!({"active":false});
        let reading = LiveEvent::LocalReadingUpdated {
            snapshot,
            updated_at: None,
        };
        out.clear();
        bus.publish(reading.clone());
        feed.poll(&mut out, &caller, Duration::ZERO).unwrap();
        let wire = receive(&mut out.as_slice(), 2);
        assert!(wire.len() <= 32);
        let base = ScalarTick {
            quota_remaining: 1_000_000,
            ..Default::default()
        };
        let next = decode_delta(base, &wire).unwrap();
        assert_eq!(next.quota_remaining, 1_000_000 + i * 100_000);
        out.clear();
        bus.publish(reading);
        feed.poll(&mut out, &caller, Duration::ZERO).unwrap();
        assert!(out.is_empty());
    }
    for key in ["approvals", "secrets", "estop"] {
        let before = bus.latest_id();
        bus.publish(LiveEvent::LocalReadingUpdated {
            snapshot: json!({(key): "stale-value"}),
            updated_at: None,
        });
        let mut feed = Feed::subscribe(&bus, &snap, [0; 32]).unwrap();
        let mut client = Hello::decode(&feed.hello.encode().unwrap()).unwrap();
        client.cursor = before;
        client.capabilities_mask = 0;
        let mut out = Vec::new();
        assert!(feed.negotiate(&mut out, &caller, client).unwrap());
        let replacement = body(frame(&mut out.as_slice(), SNAPSHOT));
        assert_eq!(replacement["cursor"], before + 1);
        assert!(!replacement.to_string().contains("stale-value"));
    }
    assert_eq!(UiThemeStore::new(dir).load().unwrap().revision, 0);
}

#[test]
fn phone_feed_daemon_polls_track_freshness_and_preserve_unknown_and_mixed_changes() {
    use crate::pace::{Config, Reading, ResetTimes, Window, project_status};
    let now = 1_796_421_600.0 + 116.0 * 3600.0;
    let reading = Reading {
        seen: now - 600.0,
        five_hour: Window {
            pct: Some(40.0),
            reset: Some(now + 10800.0),
        },
        seven_day: Window {
            pct: Some(62.0),
            reset: Some(now + 52.0 * 3600.0),
        },
    };
    let spend = [
        (now - 86400.0, 104e6),
        (now - 7200.0 + 60.0, 20e6),
        (now - 60.0, 1e6),
    ];
    let project = |at: i64, events: &[(f64, f64)]| {
        let mut fields = project_status(
            &Config::default(),
            Some(&reading),
            ResetTimes::from_reading(Some(&reading), at as f64),
            at as f64,
            Some((0.0, events)),
            &Default::default(),
        );
        // Match the daemon poll stamp. The projection supplies all reading fields.
        fields.insert(
            "updated_at".into(),
            json!(DateTime::from_timestamp(at, 0).unwrap().to_rfc3339()),
        );
        Value::Object(fields)
    };
    let status = project(now as i64, &spend);
    assert_eq!(status["weekly_left_m"], 75.0);
    assert_eq!(status["session_left_m"], 29.0);
    let dir = crate::storage::tests::temp_root("obp-status");
    let server = server(&dir);
    let (mut client, greeting) = hello(&server, TOKEN);
    write(&mut client, &greeting.encode().unwrap());
    frame(&mut client, SNAPSHOT);
    let publish = |value: &Value| {
        crate::estop::publish_reading(&dir, server.event_bus(), value.clone());
    };
    publish(&status);
    let full = body(frame(&mut client, ENTITY_DELTA));
    assert_eq!(full["event"]["snapshot"]["weekly_left_m"], 75.0);
    let mut later = spend.to_vec();
    later.push((now + 60.0, 200_000.0));
    let mut status = {
        let projected = project(now as i64 + 720, &later);
        for key in [
            "pace_line",
            "weekly_pct",
            "session_pct",
            "weekly_elapsed_pct",
        ] {
            assert_ne!(status[key], projected[key], "{key}");
        }
        projected
    };
    publish(&status);
    let wire = receive(&mut client, 2);
    assert!(wire.len() <= 32);
    assert_eq!(Frame::decode(&wire).unwrap().payload[0], 0b111);
    let base = ScalarTick {
        tokens: 29_000_000,
        quota_remaining: 75_000_000,
        reset_seconds: 52 * 3600,
        ..Default::default()
    };
    let next = decode_delta(base, &wire).unwrap();
    assert_eq!(
        (next.tokens, next.quota_remaining, next.reset_seconds),
        (28_800_000, 74_800_000, 52 * 3600 - 720)
    );
    // daemon_loop stamps each poll with Utc::now().to_rfc3339().
    status["updated_at"] = json!("2026-12-09T18:12:05.123456+00:00");
    status["session_left_m"] = json!(28.75);
    publish(&status);
    let wire = receive(&mut client, 2);
    assert!(wire.len() <= 32);
    let poll = decode_delta(next, &wire).unwrap();
    assert_eq!(poll.tokens, 28_750_000);
    assert_eq!(poll.reset_seconds, next.reset_seconds - 5);

    status["updated_at"] = json!("2026-12-09T18:12:05.987654+00:00");
    publish(&status); // Same countdown, no frame.
    status["updated_at"] = json!("2026-12-09T18:12:10.012345+00:00");
    publish(&status);
    let wire = receive(&mut client, 2);
    assert!(wire.len() <= 32);
    assert_eq!(Frame::decode(&wire).unwrap().payload[0], 0b100);
    assert_eq!(
        decode_delta(poll, &wire).unwrap().reset_seconds,
        poll.reset_seconds - 5
    );

    for (i, value) in [
        Value::Null,
        json!(0.0),
        json!(3000.0),
        json!(74.8),
        json!(74.8000001),
        json!("bad"),
        json!(74.7),
    ]
    .into_iter()
    .enumerate()
    {
        status["updated_at"] = json!(format!("2026-12-09T18:12:{}Z", 11 + i));
        status["weekly_left_m"] = value.clone();
        publish(&status);
        let event = body(frame(&mut client, ENTITY_DELTA));
        assert_eq!(
            event["event"]["snapshot"].get("weekly_left_m"),
            Some(&value)
        );
    }
    for stamp in ["2026-12-09T18:12:16Z", "bad", "2026-12-09T18:12:18Z"] {
        status["updated_at"] = json!(stamp);
        publish(&status);
        assert_eq!(
            body(frame(&mut client, ENTITY_DELTA))["event"]["snapshot"]["updated_at"],
            stamp
        );
    }
    status["updated_at"] = json!("2026-12-09T18:12:19Z");
    status.as_object_mut().unwrap().remove("weekly_left_m");
    publish(&status);
    assert!(
        body(frame(&mut client, ENTITY_DELTA))["event"]["snapshot"]
            .get("weekly_left_m")
            .is_none()
    );
    // A still-missing counter precludes even a countdown-only tick.
    status["updated_at"] = json!("2026-12-09T18:12:20Z");
    publish(&status);
    frame(&mut client, ENTITY_DELTA);
    status["weekly_left_m"] = json!(74.7);
    publish(&status);
    frame(&mut client, ENTITY_DELTA);
    status["meters"] = json!({"codex":{"weekly_pct": 80.0}});
    publish(&status);
    assert_eq!(
        body(frame(&mut client, ENTITY_DELTA))["event"]["snapshot"]["meters"],
        status["meters"]
    );
    status["updated_at"] = json!("2026-12-09T18:12:21Z");
    status["session_left_m"] = json!(28.8);
    status["level"] = json!("HOLD");
    publish(&status);
    let mixed = body(frame(&mut client, ENTITY_DELTA));
    assert_eq!(mixed["event"]["snapshot"]["level"], "HOLD");
    assert_eq!(mixed["event"]["snapshot"]["session_left_m"], 28.8);
}

#[test]
fn sync_stream_two_clients_converge_on_live_and_replayed_theme_changes() {
    let dir = crate::storage::tests::temp_root("obp-theme");
    let server = server(&dir);
    let (mut observer, mut resume) = hello(&server, TOKEN);
    let mut initial = Hello::decode(&resume.encode().unwrap()).unwrap();
    initial.epoch = 0;
    initial.capabilities_mask = 0;
    write(&mut observer, &initial.encode().unwrap());
    let snapshot = body(frame(&mut observer, SNAPSHOT));
    assert_eq!(snapshot["theme"]["revision"], 0);
    resume.cursor = snapshot["cursor"].as_u64().unwrap();
    resume.capabilities_mask = 0;
    drop(observer);

    let (mut writer, greeting) = hello(&server, TOKEN);
    write(&mut writer, &greeting.encode().unwrap());
    frame(&mut writer, SNAPSHOT);
    let payload = br#"{"client_request_id":"style","patch":{"expected_revision":0,"interface_style":"gallery"}}"#;
    let wire = Frame::encode(COMMAND, CODEC_RAW, ENTITIES, payload).unwrap();
    write(&mut writer, &wire);
    assert_eq!(body(frame(&mut writer, RECEIPT))["body"]["revision"], 1);
    let live = body(frame(&mut writer, ENTITY_DELTA));
    assert_eq!(live["id"], resume.cursor + 1);
    assert_eq!(
        live["event"],
        json!({"type":"ui_theme_changed","revision":1})
    );
    let (mut observer, _) = hello(&server, TOKEN);
    write(&mut observer, &resume.encode().unwrap());
    assert_eq!(body(frame(&mut observer, ENTITY_DELTA)), live);
    let get = format!(
        "GET /v1/ui/theme HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    let theme: Value = serde_json::from_reader(connect(&server, &get, 200)).unwrap();
    assert_eq!(theme["revision"], live["event"]["revision"]);
    assert_eq!(theme["interface_style"], "gallery");
    write(&mut writer, &wire);
    assert_eq!(body(frame(&mut writer, RECEIPT))["body"]["revision"], 1);
    assert_eq!(server.event_bus().latest_id(), resume.cursor + 1);
    let patch = r#"{"expected_revision":1,"reset":true}"#;
    let request = format!(
        "PATCH /v1/ui/theme HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{patch}",
        patch.len()
    );
    connect(&server, &request, 200);
    assert_eq!(
        body(frame(&mut observer, ENTITY_DELTA))["event"]["revision"],
        2
    );
}

#[test]
fn sync_stream_in_flight_is_a_nonterminal_receipt() {
    let dir = crate::storage::tests::temp_root("obp-pending");
    let server = server(&dir);
    let scope = format!("obp/theme/{}", hex::encode(Sha256::digest(TOKEN)));
    let hash = hex::encode(Sha256::digest(br#"{"expected_revision":0,"reset":true}"#));
    let claim = crate::idempotency_receipts::Claim::begin(&dir, &scope, "pending", &hash).unwrap();
    let (mut client, greeting) = hello(&server, TOKEN);
    write(&mut client, &greeting.encode().unwrap());
    frame(&mut client, SNAPSHOT);
    let wire = command("pending", 0);
    write(&mut client, &wire);
    let pending = body(frame(&mut client, RECEIPT));
    assert_eq!(pending["status"], 202);
    assert_eq!(pending["body"]["state"], "in_flight");
    assert_eq!(pending["body"]["client_request_id"], "pending");
    assert_eq!(server.event_bus().latest_id(), 0);
    claim.release().unwrap();
    write(&mut client, &wire);
    assert_eq!(body(frame(&mut client, RECEIPT))["status"], 200);
}

#[test]
fn sync_stream_upgrade_and_frame_boundaries() {
    let server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap())).unwrap();
    for bad in [
        request(TOKEN).replace("obp.v1", "json"),
        request(TOKEN).replace("HTTP/1.1", "HTTP/1.0"),
        request(TOKEN).replace("dGhlIHNhbXBsZSBub25jZQ==", "QQ=="),
        request(TOKEN).replace("Version: 13", "Version: 13\r\nSec-WebSocket-Version: 13"),
    ] {
        connect(&server, &bad, 400);
    }
    connect(
        &LoopbackServer::bind(0, None).unwrap(),
        &request(TOKEN),
        401,
    );
    let (mut client, hello) = hello(&server, TOKEN);
    let wire = hello.encode().unwrap();
    let stream = client.get_mut();
    stream.write_all(&masked(2, &wire[..5])).unwrap();
    stream.write_all(&masked(137, b"check")).unwrap();
    stream.write_all(&masked(128, &wire[5..])).unwrap();
    assert_eq!(receive(&mut client, 10), b"check");
    frame(&mut client, SNAPSHOT);
    write(&mut client, &command("", 0));
    assert_eq!(body(frame(&mut client, ERROR))["status"], 400);
    client.get_mut().write_all(&[130, 0]).unwrap();
    assert_eq!(receive(&mut client, 8), 1002u16.to_be_bytes());
    for mut bad in [
        &[130, 254, 0, 1][..],
        &[130, 255, 0, 0, 0, 0, 1, 0, 0, 0],
        &[129, 128],
        &[137, 254],
    ] {
        assert!(websocket::Reader::default().read(&mut bad).is_err());
    }
}

#[test]
fn tls_websocket_reconnect_keeps_authorization_separate_from_tickets() {
    use crate::tls::{Listener, Mode};
    use rustls::{ClientConnection, HandshakeKind, RootCertStore, StreamOwned};
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let mut roots = RootCertStore::empty();
    roots.add(cert.cert.der().clone()).unwrap();
    let dir = crate::storage::tests::temp_root("obp-tls");
    let mut server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_toggle_store(ToggleStore::new(dir));
    let tls = Listener::bind(0, vec![cert.cert.der().clone()], key.into()).unwrap();
    let addr = tls.socket.local_addr().unwrap();
    server.tls = Some(tls);
    let config = Arc::new(Mode::HybridPreferred.client(roots).unwrap());
    for (credential, status, kind) in [
        (TOKEN, "101", HandshakeKind::Full),
        ("invalid", "401", HandshakeKind::Resumed),
    ] {
        let socket = TcpStream::connect(addr).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let connection =
            ClientConnection::new(config.clone(), "localhost".try_into().unwrap()).unwrap();
        let worker = std::thread::spawn(move || {
            let mut stream = StreamOwned::new(connection, socket);
            stream.write_all(request(credential).as_bytes()).unwrap();
            stream.flush().unwrap();
            let mut reader = BufReader::new(stream);
            let mut headers = String::new();
            while !headers.ends_with("\r\n\r\n") {
                assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
            }
            assert_eq!(reader.get_ref().conn.handshake_kind(), Some(kind));
            assert!(
                headers.starts_with(&format!("HTTP/1.1 {status} ")),
                "{headers}"
            );
            assert!(!headers.contains("text/event-stream"));
            if status == "101" {
                let hello = receive(&mut reader, 2);
                Hello::decode(&hello).unwrap();
                reader.get_mut().write_all(&masked(130, &hello)).unwrap();
                reader.get_mut().flush().unwrap();
                frame(&mut reader, SNAPSHOT);
                reader.get_mut().write_all(&masked(136, &[])).unwrap();
                reader.get_mut().flush().unwrap();
                assert!(receive(&mut reader, 8).is_empty());
            }
        });
        assert!(
            server
                .serve_one(&Snapshot {
                    status: &json!({}).into(),
                    providers: &Value::Null
                })
                .unwrap()
        );
        worker.join().unwrap();
    }
}

#[test]
fn sync_stream_sensitive_and_conflicting_commands_fail_closed() {
    let dir = crate::storage::tests::temp_root("obp-rejections");
    let server = server(&dir);
    let (mut reader, mut greeting) = hello(&server, TOKEN);
    greeting.capabilities_mask = feed::SCALARS;
    write(&mut reader, &greeting.encode().unwrap());
    frame(&mut reader, SNAPSHOT);
    write(&mut reader, &command("not-negotiated", 0));
    assert_eq!(body(frame(&mut reader, ERROR))["status"], 403);
    assert_eq!(receive(&mut reader, 8), 1008u16.to_be_bytes());
    for domain in [ESTOP, SECRETS, APPROVALS] {
        let (mut client, greeting) = hello(&server, TOKEN);
        write(&mut client, &greeting.encode().unwrap());
        frame(&mut client, SNAPSHOT);
        write(
            &mut client,
            &Frame::encode(COMMAND, CODEC_RAW, domain, b"{}").unwrap(),
        );
        let reply = frame(&mut client, ERROR);
        assert_eq!(reply.domain, domain);
        assert_eq!(body(reply)["status"], 403);
        assert_eq!(receive(&mut client, 8), 1008u16.to_be_bytes());
    }
    let (mut client, greeting) = hello(&server, TOKEN);
    write(&mut client, &greeting.encode().unwrap());
    frame(&mut client, SNAPSHOT);
    write(&mut client, &command("same", 0));
    assert_eq!(body(frame(&mut client, RECEIPT))["body"]["revision"], 1);
    assert_eq!(
        body(frame(&mut client, ENTITY_DELTA))["event"]["revision"],
        1
    );
    for invalid in [command("same", 1), command("other", 0)] {
        write(&mut client, &invalid);
        assert_eq!(body(frame(&mut client, ERROR))["status"], 409);
    }
    assert_eq!(UiThemeStore::new(dir).load().unwrap().revision, 1);
}
