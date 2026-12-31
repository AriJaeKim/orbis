use super::*;
use fw_contract::capabilities::TokenScope;

fn request(method: &str, path: &str, auth: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: {auth}\r\nContent-Length: 0\r\n\r\n"
    )
}

fn wait_for(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn local_stop_persists_with_all_handlers_queue_and_ordinary_connections_full() {
    with_blocked_handlers(false, |server, _release| {
        let addr = server.local_addr().unwrap();
        let auth = format!("Bearer {TOKEN}");
        let status = request("GET", "/v1/status", &auth);
        // The first handlers_busy proves all 64 queue slots have been taken.
        let mut queued: Vec<_> = (0..=PENDING_REQUESTS)
            .map(|_| send(addr, &status))
            .collect();
        for client in &queued {
            client.set_nonblocking(true).unwrap();
        }
        let mut rejected = None;
        wait_for(|| {
            rejected = queued
                .iter()
                .position(|c| matches!(c.peek(&mut [0; 1]), Ok(1)));
            rejected.is_some()
        });
        let mut busy = queued.swap_remove(rejected.unwrap());
        busy.set_nonblocking(false).unwrap();
        let mut reply = String::new();
        busy.read_to_string(&mut reply).unwrap();
        assert!(reply.contains("handlers_busy"), "{reply}");
        assert_eq!(queued.len(), 64);
        wait_for(|| server.active_connections() == 128);
        let _partial: Vec<_> = (128..159).map(|_| send(addr, "GET /")).collect();
        wait_for(|| server.active_connections() == 159);
        let mint = |scope| {
            let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
            let token = server
                .token
                .as_ref()
                .unwrap()
                .mint_scoped(&[scope], 60, now)
                .unwrap();
            format!("Bearer {}", token.as_str())
        };
        for raw in [
            request("POST", "/v1/estop", "Bearer invalid"),
            request("POST", "/v1/estop", "Peer abc"),
            request("POST", "/v1/estop", &mint(TokenScope::UiRead)),
            request(
                "POST",
                "/v1/estop",
                &format!("{auth}\r\nX-Forwarded-For: 192.0.2.1"),
            ),
            request("POST", "/v1/estop?x=1", &auth),
            request("POST", "/v1/peers/estop", &auth),
            request("DELETE", "/v1/estop", &auth),
            request("GET", "/v1/estop", &auth),
            status,
        ] {
            let reply = exchange(addr, &raw);
            assert!(reply.contains("too_many_connections"), "{reply}");
        }
        let dir = server.toggles.as_ref().unwrap().state_dir();
        assert!(!crate::estop::active(dir));
        for credential in [auth, mint(TokenScope::AdminEstop)] {
            let reply = exchange(addr, &request("POST", "/v1/estop", &credential));
            assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
            assert!(crate::estop::active(dir));
            wait_for(|| server.active_connections() == 159);
        }
        probes(addr);
    });
}

#[test]
fn a_stalled_stop_cannot_queue_another_or_exceed_the_total_cap() {
    let server = LoopbackServer::bind(0, Some(BearerToken::new(TOKEN).unwrap()))
        .unwrap()
        .with_max_active_connections(2);
    let (server, dispatch) = start(server);
    let addr = server.local_addr().unwrap();
    let stop = request("POST", "/v1/estop", &format!("Bearer {TOKEN}"));
    let _stalled = send(addr, &stop.replace("Length: 0", "Length: 2"));
    wait_for(|| server.active_estops.load(Ordering::Acquire) == 1);
    let _ordinary = send(addr, "GET /");
    wait_for(|| server.active_connections() == 2);
    assert!(exchange(addr, &stop).contains("too_many_connections"));
    drop(dispatch);
    assert_eq!(server.active_connections(), 0);
}
