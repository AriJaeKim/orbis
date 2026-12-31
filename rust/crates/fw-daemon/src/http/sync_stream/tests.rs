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
                status: &json!({}),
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
        write(&mut client, &wire);
        let receipt = body(frame(&mut client, RECEIPT));
        assert_eq!(receipt["body"]["revision"], i + 1);
        assert_eq!(receipt["body"]["client_request_id"], format!("update-{i}"));
        assert!(device_credentials::revoke(&dir, env, &device.id, now).unwrap());
        write(&mut client, &command("forbidden", i + 1));
        assert_eq!(body(frame(&mut client, ERROR))["status"], 401);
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
    let snap = Snapshot {
        status: &json!({}),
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
        let reading = LiveEvent::LocalReadingUpdated {
            snapshot: json!({"tokens": i}),
            updated_at: None,
        };
        out.clear();
        bus.publish(reading.clone());
        feed.poll(&mut out, &caller, Duration::ZERO).unwrap();
        let wire = receive(&mut out.as_slice(), 2);
        assert!(wire.len() <= 32);
        let next = decode_delta(ScalarTick::default(), &wire).unwrap();
        assert_eq!(next.tokens, i);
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
                    status: &json!({}),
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
    for invalid in [command("same", 1), command("other", 0)] {
        write(&mut client, &invalid);
        assert_eq!(body(frame(&mut client, ERROR))["status"], 409);
    }
    assert_eq!(UiThemeStore::new(dir).load().unwrap().revision, 1);
}
