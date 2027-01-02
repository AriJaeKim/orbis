use super::*;
use crate::workload_balancer::{PeerConfig, PeerEndpoint};
use std::net::TcpStream;

const WAIT: Duration = Duration::from_secs(5);

fn begin(server: &LoopbackServer, svc: &Arc<SessionService>, raw: &[u8]) -> TcpStream {
    let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    socket.write_all(raw).unwrap();
    let snap = Snapshot {
        status: &live_delegate_status().into(),
        providers: &providers(),
    };
    assert!(server.serve_one_with_sessions(&snap, Some(svc)).unwrap());
    socket
}

// Read a real outbound request, keeping its worker occupied until we reply.
fn receive(
    tls: &crate::tls::Listener,
    path: &str,
    local: &mut TcpStream,
) -> crate::tls::HttpStream {
    let until = Instant::now() + WAIT;
    let socket = loop {
        match tls.socket.accept() {
            Ok((socket, _)) => break socket,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock && Instant::now() < until => {
                local.set_nonblocking(true).unwrap();
                if local.peek(&mut [0; 1]).is_ok() {
                    local.set_nonblocking(false).unwrap();
                    let mut reply = String::new();
                    local.read_to_string(&mut reply).unwrap();
                    panic!("no outbound {path}: {reply}");
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => panic!("waiting for {path}: {err}"),
        }
    };
    local.set_nonblocking(false).unwrap();
    socket.set_nonblocking(false).unwrap();
    let mut stream = tls
        .handshake(socket, crate::tls::Mode::default(), WAIT)
        .unwrap();
    let bytes = read_request_head(&mut stream, until).unwrap();
    let headers = std::str::from_utf8(&bytes).unwrap();
    assert_eq!(headers.split_whitespace().nth(1), Some(path));
    if let Some(len) = headers
        .lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
    {
        stream
            .read_exact(&mut vec![0; len.parse().unwrap()])
            .unwrap();
    }
    stream
}

fn reply(mut peer: crate::tls::HttpStream, mut local: TcpStream, status: u16, body: Value) {
    write_response(&mut peer, json_response(status, &body));
    drop(peer);
    let mut wire = String::new();
    local.read_to_string(&mut wire).unwrap();
    assert!(wire.starts_with(&format!("HTTP/1.1 {status} ")), "{wire}");
}

#[test]
fn one_blocked_result_poll_leaves_room_for_placement_forwarded_lease_and_stop() {
    let (root, svc, _) = session_harness();
    let svc = Arc::new(svc);
    let mut peer = LoopbackServer::bind(0, None).unwrap();
    let (port, client) = listen_tls(&mut peer);
    let tls = peer.tls.as_ref().unwrap();
    let store = ToggleStore::new(&root);
    let patch = json!({"fleet_sharing": {"backlog_main": RECEIVER_ID}});
    store
        .apply_patch(&serde_json::from_value(patch).unwrap(), 1)
        .unwrap();
    crate::peer_identity::keys::HostKeyStore::load_or_create(&root, SENDER_ID, epoch_secs())
        .unwrap();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_toggle_store(store)
        .with_workload_balancer(root);
    let balancer = server.workload_balancer.as_ref().unwrap();
    let endpoint = PeerEndpoint {
        name: RECEIVER_ID.into(),
        ip: "127.0.0.1".into(),
        config: PeerConfig { port },
        session: Some(Arc::new(BearerToken::new(&"b".repeat(48)).unwrap())),
    };
    balancer.simulated_endpoint(endpoint.clone());
    let report = json!({
        "schema_version": SCHEMA_VERSION, "results": true, "agents": [],
        "capacity":{"ram_pct":12.0,"cpu_pct":20,"active_heavy_jobs":1,"capabilities":["provider:codex"]},
        "models":{"codex":["gpt-6.2-sol"]},
        "projects":[{"id":"shared","name":"Library","repoTag":"books"}]
    });
    balancer.simulated_report(endpoint, serde_json::to_vec(&report).unwrap());
    let header = auth(&format!("Bearer {TOKEN}"));
    let path = format!("/v1/delegates/{RECEIVER_ID}:child");
    let start = |raw: &[u8]| {
        crate::tailnet_dispatch::TEST_CLIENT.set(Some(client.clone()));
        begin(&server, &svc, raw)
    };
    let mut poll = start(&get(&path, &header));
    let blocked = receive(tls, "/v1/peers?scope=result&id=child", &mut poll);
    let counts = || {
        (
            server.active_peer_polls.load(Ordering::Acquire),
            server.active_peer_dispatches.load(Ordering::Acquire),
        )
    };
    // A client can see EOF just before the worker drops its guards.
    let drained_to = |n| {
        let deadline = Instant::now() + WAIT;
        while counts() != (n, n) || server.active_connections() != n {
            assert!(
                Instant::now() < deadline,
                "workers still active: {:?}",
                counts()
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    assert_eq!(counts(), (1, 1));
    for method in ["GET", "HEAD"] {
        let raw = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\n{header}\r\n");
        let mut wire = String::new();
        begin(&server, &svc, raw.as_bytes())
            .read_to_string(&mut wire)
            .unwrap();
        assert!(
            wire.starts_with("HTTP/1.1 429") && wire.contains("peer_dispatch_busy"),
            "{wire}"
        );
        assert_eq!(counts(), (1, 1));
    }

    let place = json!({
        "id":"placed","provider":"codex","model":"gpt-6.2-sol",
        "parent_thread_id":"main-console","permission_mode":"read_only","task_kind":"research",
        "prompt":"Summarize", "target_node":RECEIVER_ID,"remote_project_id":"shared"
    });
    let actions = [
        (
            "/v1/delegates",
            place,
            "/v1/peers?scope=handoff",
            201,
            json!({"schema_version":SCHEMA_VERSION,"delegate":{"id":"placed"}}),
        ),
        (
            "/v1/backlog/claim-next",
            json!({"worker_id":"w"}),
            "/v1/peers?scope=backlog_claim",
            200,
            json!({"claimed_by_worker":"w"}),
        ),
        (
            "/v1/peers",
            json!({"action":"estop","node_id":RECEIVER_ID}),
            "/v1/peers/estop",
            200,
            json!({"active":true,"corrupt":false,"scope":"global","activated_by":"peer","activated_at":Utc::now()}),
        ),
    ];
    for (path, input, target, status, body) in actions {
        let mut local = start(&post(path, &header, input.to_string().as_bytes()));
        let peer = receive(tls, target, &mut local);
        assert_eq!(counts(), (1, 2));
        reply(peer, local, status, body);
        drained_to(1);
    }
    reply(blocked, poll, 404, json!({}));
    drained_to(0);
}

#[test]
fn full_outbound_pool_releases_a_head_poll_permit() {
    let (root, svc, _) = session_harness();
    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_workload_balancer(root);
    let first = try_acquire_slot(&server.active_peer_dispatches, 2).unwrap();
    let second = try_acquire_slot(&server.active_peer_dispatches, 2).unwrap();
    let raw = format!(
        "HEAD /v1/delegates/{RECEIVER_ID}:child HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\n\r\n"
    );
    let mut wire = String::new();
    begin(&server, &Arc::new(svc), raw.as_bytes())
        .read_to_string(&mut wire)
        .unwrap();
    assert!(wire.contains("peer_dispatch_busy"), "{wire}");
    assert_eq!(server.active_peer_polls.load(Ordering::Acquire), 0);
    drop((first, second));
    assert_eq!(server.active_peer_dispatches.load(Ordering::Acquire), 0);
    assert_eq!(server.active_connections(), 0);
}
