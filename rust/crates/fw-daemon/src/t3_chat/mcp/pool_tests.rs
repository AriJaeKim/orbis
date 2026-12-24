//! A fake T3 server that accepts any number of requests and records each method.
use super::*;
use std::sync::{Arc, Mutex, PoisonError};

type Seen = Arc<Mutex<Vec<String>>>;

struct Server {
    port: u16,
    seen: Seen,
    refuse_ping: Arc<std::sync::atomic::AtomicBool>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Seen::default();
        let refuse_ping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (log, refuse) = (Arc::clone(&seen), Arc::clone(&refuse_ping));
        thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &log, refuse.load(std::sync::atomic::Ordering::Acquire));
            }
        });
        Self { port, seen, refuse_ping }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn count(&self, method: &str) -> usize {
        self.seen().iter().filter(|seen| *seen == method).count()
    }

    fn wait_for(&self, method: &str, count: usize) {
        let until = Instant::now() + Duration::from_secs(5);
        while self.count(method) < count {
            assert!(Instant::now() < until, "missing {method}: {:?}", self.seen());
            thread::sleep(Duration::from_millis(5));
        }
    }
}

fn serve(mut stream: TcpStream, log: &Seen, refuse_ping: bool) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let delete = line.starts_with("DELETE");
    let mut length = 0;
    while line != "\r\n" {
        line.clear();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if let Some(len) = line.strip_prefix("Content-Length: ") {
            length = len.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).unwrap();
    let body = if delete { Value::Null } else { wire::parse(&bytes).unwrap() };
    let method = body["method"].as_str().unwrap_or("DELETE").to_owned();
    log.lock().unwrap_or_else(PoisonError::into_inner).push(method.clone());
    let result = match method.as_str() {
        "initialize" => json!({"protocolVersion":PROTOCOL}),
        "ping" if refuse_ping => return,
        "ping" => json!({}),
        "tools/call" => json!({"structuredContent":fixture("queued")}),
        _ => {
            write!(stream, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
            return;
        }
    };
    let reply = json!({"jsonrpc":"2.0","id":body["id"],"result":result}).to_string();
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nMcp-Session-Id: example\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}",
        reply.len()
    )
    .unwrap();
}

fn pool() -> &'static pool::Pool {
    Box::leak(Box::new(pool::Pool::new()))
}

fn send_once(pool: &'static pool::Pool, dir: &Path, port: u16) -> Result<Value, Failure> {
    let options = Delivery {
        port, mode: DeliveryMode::Queue, request_id: None, retry_only: false, recheck: None,
        waiting: false,
    };
    send_with(pool, dir, THREAD, "hello", options, || {
        Some(client::LocalClient::fixture("fixture-only"))
    })
}

#[test]
fn consecutive_sends_share_one_handshake() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    for _ in 0..4 {
        send_once(pool, dir.path(), server.port).unwrap();
    }
    assert_eq!(server.count("initialize"), 1);
    assert_eq!(server.count("tools/call"), 4);
    assert_eq!(server.count("ping"), 3);
    pool.close();
    server.wait_for("DELETE", 1);
}

#[test]
fn a_session_the_server_forgot_is_replaced_and_the_message_is_sent_once() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    send_once(pool, dir.path(), server.port).unwrap();
    server.refuse_ping.store(true, std::sync::atomic::Ordering::Release);
    send_once(pool, dir.path(), server.port).unwrap();
    assert_eq!(server.count("initialize"), 2);
    assert_eq!(server.count("tools/call"), 2);
    server.wait_for("DELETE", 1);
}

#[test]
fn an_emergency_stop_closes_idle_sessions_and_the_next_send_opens_its_own() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    send_once(pool, dir.path(), server.port).unwrap();
    pool.close();
    server.wait_for("DELETE", 1);
    send_once(pool, dir.path(), server.port).unwrap();
    assert_eq!(server.count("initialize"), 2);
    assert_eq!(server.count("ping"), 0);
}

#[test]
fn an_emergency_stop_during_preparation_sends_nothing() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    let options = Delivery {
        port: server.port, mode: DeliveryMode::Queue, request_id: None, retry_only: false,
        recheck: None, waiting: false,
    };
    let sent = send_with(pool, dir.path(), THREAD, "hello", options, || {
        pool.close();
        Some(client::LocalClient::fixture("fixture-only"))
    });
    assert_eq!(sent, Err(Failure::NotSendable));
    assert_eq!(server.count("tools/call"), 0);
}

#[test]
fn a_restarted_server_never_receives_the_old_session() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    send_once(pool, dir.path(), server.port).unwrap();
    let file = dir.path().join("server-runtime.json");
    let origin = format!("http://127.0.0.1:{}", server.port);
    let data = json!({"port":server.port,"origin":origin,"pid":7});
    std::fs::write(file, data.to_string()).unwrap();
    send_once(pool, dir.path(), server.port).unwrap();
    assert_eq!(server.count("initialize"), 2);
    assert_eq!(server.count("ping"), 0);
}
