//! A fake T3 server that accepts any number of requests and records each method.
use super::*;
use std::sync::{Arc, Mutex, PoisonError};

type Seen = Arc<Mutex<Vec<String>>>;
type OnCall = Box<dyn Fn(&Value) + Send>;

struct Server {
    port: u16,
    seen: Seen,
    refuse_ping: Arc<std::sync::atomic::AtomicBool>,
}

impl Server {
    fn start() -> Self {
        Self::start_with(Box::new(|_| ()))
    }

    /// `on_call` sees each request before the reply.
    fn start_with(on_call: OnCall) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Seen::default();
        let refuse_ping = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (log, refuse) = (Arc::clone(&seen), Arc::clone(&refuse_ping));
        thread::spawn(move || {
            for stream in listener.incoming() {
                serve(stream.unwrap(), &log, refuse.load(std::sync::atomic::Ordering::Acquire), &on_call);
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

fn serve(mut stream: TcpStream, log: &Seen, refuse_ping: bool, on_call: &OnCall) {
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
    on_call(&body);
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
    assert_eq!(sent, Err(Failure::Stopped));
    assert_eq!(server.count("tools/call"), 0);
}

#[test]
fn the_caller_is_asked_before_an_emergency_stop_is_reported() {
    let server = Server::start();
    let dir = runtime(server.port);
    let pool = pool();
    // Warm the session, so that only the check before the tool call can ask.
    send_once(pool, dir.path(), server.port).unwrap();
    let asked = std::cell::Cell::new(0);
    let recheck = |_| {
        asked.set(asked.get() + 1);
        false
    };
    let options = Delivery {
        port: server.port, mode: DeliveryMode::Queue, request_id: None, retry_only: false,
        recheck: Some(&recheck), waiting: false,
    };
    let sent = send_with(pool, dir.path(), THREAD, "hello", options, || panic!("the session is warm"));
    assert_eq!((sent, asked.get()), (Err(Failure::NotSendable), 1));
    assert_eq!(server.count("tools/call"), 1);
}

struct Online(u16);
impl crate::live_routes::ServiceProbeBackend for Online {
    fn probe_services(
        &self,
    ) -> std::collections::BTreeMap<String, crate::live_routes::LocalServiceStatus> {
        let status = crate::live_routes::LocalServiceStatus { up: true, port: self.0, latency_ms: None };
        [("t3_code".into(), status)].into()
    }
}

/// A T3 folder with one running thread, and services that reach it through the shared pool.
fn running_thread(
    on_call: impl FnOnce(std::path::PathBuf) -> OnCall,
) -> (Server, crate::storage::tests::TempDir, crate::live_routes::LiveServices) {
    let dir = crate::storage::tests::TempDir::new("t3-estop-transfer");
    let path = dir.path().join("statev2.sqlite");
    rusqlite::Connection::open(&path).unwrap().execute_batch(
        "CREATE TABLE orchestration_v2_projection_threads(thread_id,archived_at,deleted_at);
         INSERT INTO orchestration_v2_projection_threads VALUES('one',NULL,NULL);
         CREATE TABLE orchestration_v2_projection_runs(thread_id,completed_at);
         INSERT INTO orchestration_v2_projection_runs VALUES('one',NULL);
         CREATE TABLE orchestration_v2_projection_subagents(thread_id,completed_at);",
    ).unwrap();
    let server = Server::start_with(on_call(path));
    let data = json!({"port":server.port,"origin":format!("http://127.0.0.1:{}", server.port)});
    std::fs::write(dir.path().join("server-runtime.json"), data.to_string()).unwrap();
    std::fs::write(dir.path().join(client::FIXTURE_GRANT), "").unwrap();
    let mut live = crate::live_routes::LiveServices::new()
        .with_service_prober(Arc::new(Online(server.port)));
    live.bridge_userdata = Some(dir.path().into());
    live.daemon_dir = Some(dir.path().join("daemon"));
    (server, dir, live)
}

#[test]
fn a_transfer_stops_t3_work_while_estop_is_active_and_polled() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (server, _dir, live) = running_thread(|path| {
        Box::new(move |body| {
            // Every request that prepares a call races with another engage.
            if body["method"] != "tools/call" {
                return close_sessions();
            }
            let sql = match body["params"]["name"].as_str().unwrap() {
                "t3_thread_interrupt" => "UPDATE orchestration_v2_projection_runs SET completed_at=1",
                "t3_thread_organize" => "UPDATE orchestration_v2_projection_threads SET archived_at=1",
                other => panic!("unexpected {other}"),
            };
            rusqlite::Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        })
    });
    let root = live.daemon_dir.clone().unwrap();
    crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
    let done = AtomicBool::new(false);
    let stopped = thread::scope(|scope| {
        scope.spawn(|| {
            let bus = crate::sse::EventBus::new();
            while !done.load(Ordering::Acquire) {
                crate::estop::poll(&root, &bus);
                thread::sleep(Duration::from_millis(1));
            }
        });
        let stopped = crate::t3_chat::transfer::stop(&live, "one");
        done.store(true, Ordering::Release);
        stopped
    });
    crate::estop::clear(&root).unwrap();
    assert_eq!(stopped, Ok(()));
    assert_eq!(server.count("tools/call"), 2);
}

#[test]
fn a_transfer_launches_nothing_while_estop_is_active() {
    let (server, _dir, live) = running_thread(|_| Box::new(|_| ()));
    let root = live.daemon_dir.clone().unwrap();
    let checkpoint = crate::t3_handoff::Checkpoint {
        source_node: "source".into(), source_thread_id: "one".into(), title: "Demo".into(),
        repo_remote_url: "https://git.example/team/demo".into(), branch: "topic".into(),
        head_sha: "0".repeat(40), handoff_summary: "Demo".into(), bookmark_sha256: None,
        generation: None, ml_tainted: false, auto_failover: false, epoch: 1,
        active_node: "source".into(), tombstone_target_node: None, resumed_thread_id: None,
        updated_at_secs: 0,
    };
    let launch = || crate::t3_chat::transfer::launch(&live, "p", &checkpoint, "key");
    crate::estop::engage(&root, None, chrono::Utc::now()).unwrap();
    // This code releases the takeover claim, so the launch can run after the stop is cleared.
    assert_eq!(launch(), Err("t3_unavailable"));
    assert_eq!(server.count("tools/call"), 0);
    crate::estop::clear(&root).unwrap();
    // Another test may engage ESTOP and close the shared sessions during one attempt.
    let sent = (0..20).any(|_| launch() == Err("t3_launch_unconfirmed"));
    assert!(sent && server.count("tools/call") == 1);
}

#[test]
fn a_takeover_in_flight_launches_nothing_once_shutdown_begins() {
    use crate::live_routes::LiveServices;
    let shared = Arc::new(std::sync::OnceLock::<LiveServices>::new());
    let seen = Arc::clone(&shared);
    let (server, _dir, live) = running_thread(move |_| {
        Box::new(move |body| {
            // Shutdown begins after admission, while the session is opening.
            if body["method"] == "initialize" {
                let live = seen.get().unwrap();
                let root = live.daemon_dir.clone().unwrap();
                let balancer = crate::workload_balancer::WorkloadBalancer::new(root);
                crate::t3_handoff::shutdown(live, &Arc::new(balancer));
            }
        })
    });
    assert!(shared.set(live.clone()).is_ok());
    std::fs::create_dir_all(live.daemon_dir.as_ref().unwrap()).unwrap();
    let checkpoint = crate::t3_handoff::Checkpoint {
        source_node: "source".into(), source_thread_id: "one".into(), title: "Demo".into(),
        repo_remote_url: "https://git.example/team/demo".into(), branch: "topic".into(),
        head_sha: "0".repeat(40), handoff_summary: "Demo".into(), bookmark_sha256: None,
        generation: None, ml_tainted: false, auto_failover: false, epoch: 1,
        active_node: "source".into(), tombstone_target_node: None, resumed_thread_id: None,
        updated_at_secs: 0,
    };
    let sent = crate::t3_chat::transfer::launch(&live, "p", &checkpoint, "key");
    assert_eq!(sent, Err("t3_unavailable"));
    assert_eq!(server.count("initialize"), 1);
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
