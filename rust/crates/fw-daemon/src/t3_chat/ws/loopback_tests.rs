//! A loopback stand-in for T3's ticket and WebSocket endpoints. Compiled for tests only.
use crate::{preview_routes::snapshot_ws::ws_accept_key, storage::tests::TempDir};
use chrono::Utc;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// Ends a test whose client never comes. The wait starts before the test's own setup, so it is far
/// longer than a loaded computer needs.
pub(crate) const CLIENT_WAIT: Duration = Duration::from_secs(60);

/// Handles one connection and returns what the client asked for.
pub(crate) type Step = Box<dyn FnOnce(TcpStream) -> String + Send>;
pub(crate) type Served = JoinHandle<(TcpListener, Vec<String>)>;

pub(crate) fn serve(steps: Vec<Step>) -> (u16, Served) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let log = steps.into_iter().map(|step| step(accept(&listener))).collect();
        (listener, log)
    });
    (port, handle)
}

pub(crate) fn accept(listener: &TcpListener) -> TcpStream {
    let until = Instant::now() + CLIENT_WAIT;
    while Instant::now() < until {
        if let Ok((stream, _)) = listener.accept() {
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(CLIENT_WAIT)).unwrap();
            return stream;
        }
        thread::sleep(Duration::from_millis(2));
    }
    panic!("missing loopback request")
}

/// The log, after checking that the client opened no further connection.
pub(crate) fn finish(served: Served) -> Vec<String> {
    let (listener, log) = served.join().unwrap();
    assert!(listener.accept().is_err(), "unexpected connection after {log:?}");
    log
}

pub(crate) fn head(stream: &TcpStream) -> Vec<String> {
    BufReader::new(stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).collect()
}

pub(crate) fn http(status: u16, body: String) -> Step {
    Box::new(move |mut stream| {
        let lines = head(&stream);
        assert!(lines.iter().any(|l| l == "Authorization: Bearer t3-session"), "{lines:?}");
        let length = body.len();
        write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {length}\r\n\r\n{body}")
            .unwrap();
        lines[0].clone()
    })
}

pub(crate) fn issue(ticket: &str) -> Step {
    http(200, json!({"ticket":ticket, "expiresAt":Utc::now() + chrono::Duration::minutes(5)}).to_string())
}

pub(crate) fn refuse_upgrade() -> Step {
    Box::new(|mut stream| {
        let lines = head(&stream);
        stream.write_all(b"HTTP/1.1 503 X\r\nContent-Length: 0\r\n\r\n").unwrap();
        lines[0].clone()
    })
}

/// Upgrade, read one command, then send `replies`. `hold` waits for the client to leave.
pub(crate) fn socket(payload: Value, replies: Vec<String>, hold: bool) -> Step {
    socket_with(move |sent| assert_eq!(*sent, payload), replies, hold)
}

/// Like [`socket`], for a command that is not known in advance.
pub(crate) fn socket_with(
    check: impl FnOnce(&Value) + Send + 'static, replies: Vec<String>, hold: bool,
) -> Step {
    Box::new(move |mut stream| {
        let lines = head(&stream);
        assert!(!lines.iter().any(|l| l.to_ascii_lowercase().starts_with("authorization:")));
        let key = lines.iter().find_map(|l| l.strip_prefix("Sec-WebSocket-Key: ")).unwrap();
        write!(stream, "HTTP/1.1 101 X\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            ws_accept_key(key)).unwrap();
        let Some(command) = command(&mut stream) else {
            return format!("{} without a command", lines[0]);
        };
        check(&command["payload"]);
        for reply in replies {
            // The client may leave before it has read an oversized frame.
            let _ = stream.write_all(&frame(&reply));
        }
        if hold {
            let _ = stream.read_to_end(&mut Vec::new());
        }
        lines[0].clone()
    })
}

pub(crate) fn command(stream: &mut TcpStream) -> Option<Value> {
    let mut start = [0; 2];
    stream.read_exact(&mut start).ok()?;
    assert_eq!((start[0], start[1] & 0x80), (0x81, 0x80));
    let mut length = usize::from(start[1] & 0x7f);
    if length == 126 {
        let mut long = [0; 2];
        stream.read_exact(&mut long).unwrap();
        length = u16::from_be_bytes(long).into();
    }
    let mut data = vec![0; length + 4];
    stream.read_exact(&mut data).unwrap();
    let (mask, body) = data.split_at_mut(4);
    body.iter_mut().zip(mask.iter().cycle()).for_each(|(b, m)| *b ^= m);
    Some(serde_json::from_slice(body).unwrap())
}

pub(crate) fn frame(text: &str) -> Vec<u8> {
    let mut out = vec![0x81, 127];
    out.extend((text.len() as u64).to_be_bytes());
    out.extend(text.as_bytes());
    out
}

pub(crate) fn runtime(port: u16) -> TempDir {
    let dir = TempDir::new("t3-ws");
    write_runtime(dir.path(), port, 1);
    dir
}

pub(crate) fn write_runtime(dir: &Path, port: u16, pid: u32) {
    let data = json!({"port":port, "origin":format!("http://127.0.0.1:{port}"), "pid":pid});
    std::fs::write(dir.join("server-runtime.json"), data.to_string()).unwrap();
}

pub(crate) const BOUND: &str = "POST /api/auth/websocket-ticket/rpc HTTP/1.1";
pub(crate) const PLAIN: &str = "POST /api/auth/websocket-ticket HTTP/1.1";

pub(crate) fn upgrade(ticket: &str) -> String {
    format!("GET /ws?orchestrationProtocol=2&wsTicket={ticket} HTTP/1.1")
}

pub(crate) const RECEIPT: &str = r#"{"_tag":"Exit","requestId":"1","exit":{"_tag":"Success","value":{"sequence":42}}}"#;
pub(crate) const PONG: &str = r#"{"_tag":"Pong"}"#;
