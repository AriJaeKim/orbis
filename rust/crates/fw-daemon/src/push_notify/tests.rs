use super::*;
use crate::storage::tests::TempDir;
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    thread,
    time::{Duration, Instant},
};

mod regressions;

const WAIT: Duration = Duration::from_secs(4);
const TOKEN: &[u8] = b"fixture-only-registration-token";

#[test]
fn wire_matches_android_and_enforces_exact_byte_boundary() {
    for (severity, name) in [
        (Severity::Estop, "estop"),
        (Severity::Approval, "approval"),
        (Severity::Critical, "critical"),
    ] {
        let bytes = payload::encode("Az09_-", severity).unwrap();
        assert_eq!(
            bytes,
            format!(r#"{{"event_id":"Az09_-","severity":"{name}"}}"#).as_bytes()
        );
        validate_payload(&bytes).unwrap();
        let max = 256 - bytes.len() + 6;
        let mut full = payload::encode(&"A".repeat(max), severity).unwrap();
        assert_eq!(full.len(), 256);
        validate_payload(&full).unwrap();
        full.push(b' ');
        assert_eq!(validate_payload(&full), Err(PushError::InvalidPayload));
        assert!(payload::encode(&"A".repeat(max + 1), severity).is_err());
    }
    validate_payload(b" \t{ \"severity\" : \"estop\", \"event_id\" : \"_\" }\r\n").unwrap();
}

#[test]
fn rejects_escapes_duplicates_coercion_and_disallowed_ids() {
    for id in [
        "", "a.b", "a/b", "a+b", "a b", "a\n", "a@", "é", "🤖", "a\"",
    ] {
        assert!(payload::encode(id, Severity::Critical).is_err());
        let raw = format!(r#"{{"event_id":"{id}","severity":"estop"}}"#);
        assert!(validate_payload(raw.as_bytes()).is_err());
    }
    for raw in [
        r#"{"event_id":"x","severity":"warning"}"#,
        r#"{"event_id":"x","severity":"Estop"}"#,
        r#"{"event_id":"x","severity":{"estop":null}}"#,
        r#"{"event_id":"x","severity":"estop","host":"x"}"#,
        r#"{"event_id":"x","event_id":"y","severity":"estop"}"#,
        r#"{"event_id":"x","severity":"estop","severity":"estop"}"#,
        r#"{"event_id":"\u0041","severity":"estop"}"#,
        r#"{"event_id":1,"severity":"estop"}"#,
        r#"{"event_id":"x","severity":"estop"}x"#,
        r#"{"event_id":"x"}"#,
        r#"["x","estop"]"#,
    ] {
        assert_eq!(
            validate_payload(raw.as_bytes()),
            Err(PushError::InvalidPayload),
            "{raw}"
        );
    }
}

#[test]
fn restricts_destinations_and_requires_explicit_literal_loopback() {
    for bad in [
        "file:///etc/hosts",
        "ftp://example.org/topic",
        "http://example.org/topic",
        concat!("http://", "10.0.0.1/topic"),
        "http://localhost/topic",
        "http://127.1/x",
        "http://127.0.0.2/x",
        "http://2130706433",
        "http://[::ffff:127.0.0.1]",
        "https://user:pass@example.org/x",
        "https://@example.org/x",
        "https://example.org:0",
        "https://127.0.0.1/x",
        "https://[::1]/x",
        concat!("https://", "169.254.169.254/x"),
        concat!("https://", "192.168.1.5"),
        "https://localhost",
        "https://example.org/x#fragment",
        "https://example.org/\r\nX-Test:x",
        "https:///example.org",
        "https://example.org\\x",
    ] {
        assert!(
            RelayAllowlist::default().endpoint(bad, true).is_err(),
            "{bad}"
        );
    }
    for local in ["http://127.0.0.1:1234/x", "http://[::1]/topic"] {
        assert!(RelayAllowlist::default().endpoint(local, false).is_err());
        assert!(RelayAllowlist::default().endpoint(local, true).is_ok());
    }
    let mut url = String::from("https://push.example.org/");
    url.push_str(&"x".repeat(4096 - url.len()));
    assert!(RelayAllowlist::default().endpoint(&url, false).is_ok());
    url.push('x');
    assert!(RelayAllowlist::default().endpoint(&url, false).is_err());
}

struct Mock {
    listener: TcpListener,
    url: String,
}

impl Mock {
    fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}/test-topic?up=1", listener.local_addr().unwrap());
        Self { listener, url }
    }

    fn sender(&self, dir: &TempDir) -> PushSender {
        let sender = PushSender::start(Registry::open(dir.path(), true).unwrap()).unwrap();
        sender
            .registry()
            .register("phone", &self.url, TOKEN)
            .unwrap();
        sender
    }

    fn request(&self, expected: &Payload) -> TcpStream {
        let deadline = Instant::now() + WAIT;
        let stream = loop {
            match self.listener.accept() {
                Ok((s, _)) => break s,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
                {
                    thread::sleep(Duration::from_millis(1))
                }
                Err(e) => panic!("missing request {e}"),
            }
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(stream);
        let mut lines = (&mut reader).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            "POST /test-topic?up=1 HTTP/1.1"
        );
        let priority = if expected.severity == Severity::Approval {
            "high"
        } else {
            "urgent"
        };
        let headers: Vec<_> = lines
            .map(Result::unwrap)
            .take_while(|line| !line.is_empty())
            .collect();
        assert_eq!(
            headers,
            vec![
                format!("Host: {}", self.listener.local_addr().unwrap()),
                "Content-Type: application/json".into(),
                format!("Priority: {priority}"),
                format!("Content-Length: {}", expected.as_bytes().len()),
                "Connection: close".into(),
            ]
        );
        let mut body = vec![0; expected.as_bytes().len()];
        reader.read_exact(&mut body).unwrap();
        validate_payload(&body).unwrap();
        assert_eq!(body, expected.as_bytes());
        reader.into_inner()
    }

    fn reply(&self, payload: &Payload, status: u16) {
        let mut s = self.request(payload);
        write!(
            s,
            "HTTP/1.1 {status} Mock\r\nLocation: {}\r\nContent-Length: 0\r\n\r\n",
            self.url
        )
        .unwrap();
    }

    fn assert_empty(&self) {
        assert_eq!(
            self.listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

fn receipt(r: Delivery) -> Result<u16, PushError> {
    r.recv_timeout(WAIT).expect("missing delivery result")
}

#[test]
fn delivers_100_once_each_across_all_priorities_and_none_to_revoked() {
    let dir = TempDir::new("push-100");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    sender
        .registry()
        .register("revoked", &mock.url, TOKEN)
        .unwrap();
    sender.registry().revoke("revoked").unwrap();
    let mut pending = Vec::new();
    for n in 0..100 {
        let p = Payload::generate([Severity::Estop, Severity::Approval, Severity::Critical][n % 3])
            .unwrap();
        let r = sender.try_send("phone", &p).unwrap();
        assert_eq!(
            sender.try_send("phone", &p).unwrap_err(),
            PushError::Duplicate
        );
        assert_eq!(
            sender.try_send("revoked", &p).unwrap_err(),
            PushError::Inactive
        );
        pending.push((p, r));
    }
    pending.sort_by_key(|(p, _)| p.severity != Severity::Estop);
    for (p, r) in pending {
        mock.reply(&p, 200);
        assert_eq!(receipt(r), Ok(200));
        assert_eq!(
            sender.try_send("phone", &p).unwrap_err(),
            PushError::Duplicate
        );
    }
    mock.assert_empty();
}

#[test]
fn rejects_redirects_and_client_errors_without_retry_and_revokes_gone() {
    let dir = TempDir::new("push-status");
    let mock = Mock::new();
    for status in [302, 307, 401, 403, 404, 410] {
        let sender = mock.sender(&dir);
        let p = Payload::generate(Severity::Approval).unwrap();
        let r = sender.try_send("phone", &p).unwrap();
        mock.reply(&p, status);
        assert_eq!(receipt(r), Err(PushError::Rejected(status)));
        if matches!(status, 404 | 410) {
            assert_eq!(
                sender.try_send("phone", &p).unwrap_err(),
                PushError::Inactive
            );
        } else {
            let retry = sender.try_send("phone", &p).unwrap();
            mock.reply(&p, 200);
            assert_eq!(receipt(retry), Ok(200));
        }
        drop(sender);
        mock.assert_empty();
        if matches!(status, 404 | 410) {
            let reopened = PushSender::start(Registry::open(dir.path(), true).unwrap()).unwrap();
            assert_eq!(
                reopened.try_send("phone", &p).unwrap_err(),
                PushError::Inactive
            );
        }
    }
}

#[test]
fn retries_network_and_server_failures_with_a_hard_limit() {
    let dir = TempDir::new("push-retry");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    for last in [202, 503] {
        let p = Payload::generate(Severity::Estop).unwrap();
        let r = sender.try_send("phone", &p).unwrap();
        let start = Instant::now();
        drop(mock.request(&p));
        mock.reply(&p, 500);
        mock.reply(&p, last);
        assert!(start.elapsed() >= Duration::from_millis(550));
        assert_eq!(
            receipt(r),
            if last == 202 {
                Ok(last)
            } else {
                Err(PushError::Rejected(last))
            }
        );
        mock.assert_empty();
    }
}

#[test]
fn revoke_interrupts_open_socket_and_cancels_queued_work() {
    let dir = TempDir::new("push-cancel");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    let p = Payload::generate(Severity::Estop).unwrap();
    let first = sender.try_send("phone", &p).unwrap();
    let mut socket = mock.request(&p);
    let second = sender
        .try_send("phone", &Payload::generate(Severity::Critical).unwrap())
        .unwrap();
    sender.registry().revoke("phone").unwrap();
    assert_eq!(receipt(first), Err(PushError::Cancelled));
    assert_eq!(receipt(second), Err(PushError::Cancelled));
    assert!(!matches!(socket.read(&mut [0]),Ok(n) if n > 0));
    mock.assert_empty();
}

#[test]
fn unregister_cancels_retry_even_when_device_is_readded() {
    let dir = TempDir::new("push-unregister");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    let p = Payload::generate(Severity::Estop).unwrap();
    let r = sender.try_send("phone", &p).unwrap();
    mock.reply(&p, 503);
    sender.registry().unregister("phone").unwrap();
    assert_eq!(
        sender.try_send("phone", &p).unwrap_err(),
        PushError::Inactive
    );
    sender
        .registry()
        .register("phone", &mock.url, TOKEN)
        .unwrap();
    assert_eq!(receipt(r), Err(PushError::Cancelled));
    mock.assert_empty();
}

#[test]
fn owner_only_store_hashes_token_and_revalidates_on_open() {
    let dir = TempDir::new("push-storage");
    let path = dir.path().join("push_registrations.json");
    let sender = PushSender::open(dir.path()).unwrap();
    assert!(PushSender::open(dir.path()).is_err());
    sender
        .registry()
        .register("phone", "https://push.example.org/topic", TOKEN)
        .unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains(std::str::from_utf8(TOKEN).unwrap()));
    let data: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(data["phone"]["token_hash"].as_str().unwrap().len(), 64);
    assert!(data["phone"]["registered_at_ms"].as_i64().unwrap() > 0);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    drop(sender);
    let sender = PushSender::open(dir.path()).unwrap();
    sender.registry().unregister("phone").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "{}");
    drop(sender);
    fs::write(
        path,
        raw.replace("https://push.example.org", "http://127.0.0.1"),
    )
    .unwrap();
    let sender = PushSender::open(dir.path()).unwrap();
    assert_eq!(
        sender.registry().admit("phone", "x", |_, _| Ok(())),
        Err(PushError::Inactive)
    );
}

#[test]
fn fifo_is_per_device_and_stale_gone_cannot_revoke_replacement() {
    let dir = TempDir::new("push-fifo");
    let store = Registry::open(dir.path(), false).unwrap();
    let url = "https://push.example.org/topic";
    for id in ["a", "b"] {
        store.register(id, url, TOKEN).unwrap();
    }
    let old = store.admit("a", "0", |_, lease| Ok(lease)).unwrap();
    store.admit("b", "0", |_, _| Ok(())).unwrap();
    old.finish("0", Ok(200)).unwrap();
    for n in 1..256 {
        store.admit("a", &n.to_string(), |_, _| Ok(())).unwrap();
        old.finish(&n.to_string(), Ok(200)).unwrap();
    }
    assert_eq!(
        store.admit("a", "0", |_, _| Ok(())),
        Err(PushError::Duplicate)
    );
    store.admit("a", "256", |_, _| Ok(())).unwrap();
    old.finish("256", Ok(200)).unwrap();
    store.admit("a", "0", |_, _| Ok(())).unwrap();
    old.finish("0", Ok(200)).unwrap();
    store.register("a", url, TOKEN).unwrap();
    assert_eq!(
        store.disable("a", Some(&old), false),
        Err(PushError::Cancelled)
    );
    assert_eq!(
        store.admit("a", "0", |_, _| Ok(())),
        Err(PushError::Duplicate)
    );
    store.admit("a", "new", |_, _| Ok(())).unwrap();
}

#[test]
fn queue_is_bounded_and_refused_work_does_not_consume_id() {
    let dir = TempDir::new("push-full");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    let p = Payload::generate(Severity::Approval).unwrap();
    let first = sender.try_send("phone", &p).unwrap();
    let _held = mock.request(&p);
    let mut receipts = Vec::new();
    for _ in 0..256 {
        receipts.push(
            sender
                .try_send("phone", &Payload::generate(Severity::Approval).unwrap())
                .unwrap(),
        );
    }
    let more = Payload::generate(Severity::Approval).unwrap();
    for _ in 0..2 {
        assert_eq!(
            sender.try_send("phone", &more).unwrap_err(),
            PushError::Busy
        );
    }
    // A saturated non-emergency queue still has room for an estop.
    let urgent = Payload::generate(Severity::Estop).unwrap();
    receipts.push(sender.try_send("phone", &urgent).unwrap());
    assert_eq!(
        sender.try_send("phone", &p).unwrap_err(),
        PushError::Duplicate
    );
    sender.registry().revoke("phone").unwrap();
    assert_eq!(receipt(first), Err(PushError::Cancelled));
    for r in receipts {
        assert_eq!(receipt(r), Err(PushError::Cancelled));
    }
    mock.assert_empty();
}
