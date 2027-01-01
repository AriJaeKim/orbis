use super::*;

#[test]
fn only_the_exact_owner_relay_can_resolve_to_tailnet_addresses() {
    let relays = RelayAllowlist::new(&[
        ("Relay.Example.org", 8443),
        ("100.64.1.2", 443),
        ("[fd7a:115c:a1e0::1]", 443),
    ])
    .unwrap();
    let accepts = |raw: &str, answers: &[&str]| {
        let url = relays.endpoint(raw, false).unwrap();
        let host = url.host_str().unwrap();
        let port = url.port_or_known_default().unwrap();
        let addrs = answers
            .iter()
            .map(|ip| std::net::SocketAddr::new(ip.parse().unwrap(), port))
            .collect();
        relays.policy(&url).check_resolved(host, addrs).is_ok()
    };
    let relay = "https://relay.example.org:8443/topic";
    let tailnet = ["100.64.1.2", "fd7a:115c:a1e0::1"];
    assert!(accepts(relay, &tailnet));
    for other in [
        "https://other.example.org:8443/topic",
        "https://relay.example.org/topic",
        "https://x.relay.example.org:8443/topic",
    ] {
        assert!(!accepts(other, &tailnet[..1]));
        assert!(!accepts(other, &tailnet[1..]));
        assert!(accepts(other, &["8.8.8.8"]));
    }
    for denied in [
        "127.0.0.1",
        "192.168.1.1",
        "10.1.2.3",
        "172.16.0.1",
        "169.254.1.2",
        "100.100.100.200",
        "::1",
        "::ffff:127.0.0.1",
        "fe80::1",
        "fd00::1",
        "8.8.8.8",
    ] {
        assert!(!accepts(relay, &[denied]));
        assert!(!accepts(relay, &[tailnet[0], denied]));
    }
    assert!(
        relays
            .endpoint("http://relay.example.org:8443/topic", false)
            .is_err()
    );
    assert!(
        relays
            .endpoint(concat!("https://", "100.64.1.2:444/topic"), false)
            .is_err()
    );
    for bad in [
        "127.0.0.1",
        "localhost",
        "192.168.1.1",
        "*.example.org",
        "[::1]",
    ] {
        assert!(RelayAllowlist::new(&[(bad, 443)]).is_err());
    }
    let dir = TempDir::new("push-relays");
    let sender = PushSender::open_with_relays(dir.path(), relays).unwrap();
    for (id, url) in [
        ("ipv4", concat!("https://", "100.64.1.2/topic")),
        ("ipv6", concat!("https://", "[fd7a:115c:a1e0::1]/topic")),
    ] {
        sender.registry().register(id, url, TOKEN).unwrap();
    }
}

#[test]
fn post_publish_error_retains_replacement_and_cancels_old_lease() {
    let dir = TempDir::new("push-post-publish");
    let store = Registry::open(dir.path(), false).unwrap();
    store
        .register("phone", "https://old.example.org/topic", TOKEN)
        .unwrap();
    let old = store
        .admit("phone", "queued", |_, lease| Ok(lease))
        .unwrap();
    store
        .fail_after_publish
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let new = "https://new.example.org/topic";
    assert_eq!(store.register("phone", new, TOKEN), Err(PushError::Storage));
    assert_eq!(old.check(), Err(PushError::Cancelled));
    let endpoint = |registry: &Registry| {
        registry
            .admit("phone", "queued", |url, _| Ok(url.to_string()))
            .unwrap()
    };
    assert_eq!(endpoint(&store), new);
    drop(store);
    assert_eq!(endpoint(&Registry::open(dir.path(), false).unwrap()), new);
}

#[test]
fn stalled_device_does_not_delay_healthy_estop_and_estop_jumps_queued_work() {
    let dir = TempDir::new("push-priority");
    let dead = Mock::new();
    let live = Mock::new();
    let sender = dead.sender(&dir);
    sender
        .registry()
        .register("live", &live.url, TOKEN)
        .unwrap();
    let first = Payload::generate(Severity::Approval).unwrap();
    let stalled = sender.try_send("phone", &first).unwrap();
    let _held = dead.request(&first);
    let open = sender.try_send("live", &first).unwrap();
    let mut socket = live.request(&first);
    let approval = Payload::generate(Severity::Approval).unwrap();
    let critical = Payload::generate(Severity::Critical).unwrap();
    let estop = Payload::generate(Severity::Estop).unwrap();
    let a = sender.try_send("live", &approval).unwrap();
    let c = sender.try_send("live", &critical).unwrap();
    let e = sender.try_send("live", &estop).unwrap();
    let start = Instant::now();
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    assert_eq!(receipt(open), Ok(200));
    live.reply(&estop, 202);
    assert_eq!(receipt(e), Ok(202));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        stalled.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    ));
    live.reply(&approval, 200);
    live.reply(&critical, 200);
    assert_eq!(receipt(a), Ok(200));
    assert_eq!(receipt(c), Ok(200));
    sender.registry().revoke("phone").unwrap();
    assert_eq!(receipt(stalled), Err(PushError::Cancelled));
}

#[test]
fn exhausted_transport_and_server_failures_release_the_id() {
    let dir = TempDir::new("push-terminal");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    for error in [PushError::Transport, PushError::Rejected(503)] {
        let p = Payload::generate(Severity::Critical).unwrap();
        let r = sender.try_send("phone", &p).unwrap();
        for _ in 0..3 {
            if error == PushError::Transport {
                drop(mock.request(&p));
            } else {
                mock.reply(&p, 503);
            }
        }
        assert_eq!(receipt(r), Err(error));
        let retry = sender.try_send("phone", &p).unwrap();
        mock.reply(&p, 202);
        assert_eq!(receipt(retry), Ok(202));
        assert_eq!(
            sender.try_send("phone", &p).unwrap_err(),
            PushError::Duplicate
        );
    }
}

#[test]
fn replacement_releases_queued_ids_and_preserves_acknowledged_ids() {
    let dir = TempDir::new("push-replace");
    let old = Mock::new();
    let new = Mock::new();
    let sender = old.sender(&dir);
    let done = Payload::generate(Severity::Critical).unwrap();
    let delivered = sender.try_send("phone", &done).unwrap();
    old.reply(&done, 200);
    assert_eq!(receipt(delivered), Ok(200));
    let first = Payload::generate(Severity::Approval).unwrap();
    let open = sender.try_send("phone", &first).unwrap();
    let _held = old.request(&first);
    let queued = Payload::generate(Severity::Estop).unwrap();
    let waiting = sender.try_send("phone", &queued).unwrap();
    sender
        .registry()
        .register("phone", &new.url, TOKEN)
        .unwrap();
    let retry = sender.try_send("phone", &queued).unwrap();
    assert_eq!(receipt(open), Err(PushError::Cancelled));
    assert_eq!(receipt(waiting), Err(PushError::Cancelled));
    assert_eq!(
        sender.try_send("phone", &queued).unwrap_err(),
        PushError::Duplicate
    );
    assert_eq!(
        sender.try_send("phone", &done).unwrap_err(),
        PushError::Duplicate
    );
    new.reply(&queued, 200);
    assert_eq!(receipt(retry), Ok(200));
    old.assert_empty();
}

#[test]
fn tightened_policy_quarantines_only_bad_endpoint_and_corrupt_json_fails_closed() {
    let dir = TempDir::new("push-tighten");
    let relays = RelayAllowlist::new(&[("100.64.1.2", 443)]).unwrap();
    let sender = PushSender::open_with_relays(dir.path(), relays).unwrap();
    sender
        .registry()
        .register("bad", concat!("https://", "100.64.1.2/topic"), TOKEN)
        .unwrap();
    sender
        .registry()
        .register("ok", "https://push.example.org/topic", TOKEN)
        .unwrap();
    drop(sender);
    let store = Registry::open(dir.path(), false).unwrap();
    assert_eq!(
        store.admit("bad", "x", |_, _| Ok(())),
        Err(PushError::Inactive)
    );
    assert_eq!(store.admit("ok", "x", |_, _| Ok(())), Ok(()));
    store
        .register("bad", "https://new.example.org/topic", TOKEN)
        .unwrap();
    assert_eq!(store.admit("bad", "x", |_, _| Ok(())), Ok(()));
    drop(store);
    fs::write(dir.path().join("push_registrations.json"), b"{").unwrap();
    assert!(matches!(
        Registry::open(dir.path(), false),
        Err(PushError::Storage)
    ));
}

#[test]
fn estop_discovery_retries_after_registry_contention() {
    let dir = TempDir::new("push-busy");
    let mock = Mock::new();
    let sender = std::sync::Arc::new(mock.sender(&dir));
    sender.registry().while_locked(|| {
        sender.alert(Severity::Estop);
        // Outlast both old relay backoff delays (150 + 450 ms).
        thread::sleep(Duration::from_millis(850));
    });
    let deadline = Instant::now() + WAIT;
    let mut socket = loop {
        match mock.listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(1))
            }
            Err(e) => panic!("missing ESTOP retry {e}"),
        }
    };
    socket.set_nonblocking(false).unwrap();
    socket.set_read_timeout(Some(WAIT)).unwrap();
    let mut reader = BufReader::new(&mut socket);
    let mut body = Vec::new();
    for line in (&mut reader)
        .lines()
        .map(Result::unwrap)
        .take_while(|s| !s.is_empty())
    {
        if let Some(len) = line.strip_prefix("Content-Length: ") {
            body.resize(len.parse().unwrap(), 0);
        }
    }
    reader.read_exact(&mut body).unwrap();
    validate_payload(&body).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&body).unwrap()["severity"],
        "estop"
    );
    socket
        .write_all(b"HTTP/1.1 202 OK\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
}

#[test]
fn estop_raised_during_a_retry_is_sent_after_it() {
    let dir = TempDir::new("push-estop-slot");
    let mock = Mock::new();
    let sender = std::sync::Arc::new(mock.sender(&dir));
    let [first, stale, latest, later] =
        std::array::from_fn(|_| Payload::generate(Severity::Estop).unwrap());
    sender.registry().while_locked(|| {
        sender.retry_estop(first.clone(), None);
        let deadline = Instant::now() + WAIT;
        while sender.estop_retry().latest.is_some() {
            assert!(Instant::now() < deadline, "the worker never took the first alert");
            thread::sleep(Duration::from_millis(1));
        }
        sender.retry_estop(stale, None);
        sender.retry_estop(latest.clone(), None);
        assert!(sender.estop_retry().active);
    });
    mock.reply(&first, 202);
    mock.reply(&latest, 202);
    // The drained worker stops, and the next refused alert starts another.
    let deadline = Instant::now() + WAIT;
    while sender.estop_retry().active {
        assert!(Instant::now() < deadline, "the worker never stopped");
        thread::sleep(Duration::from_millis(1));
    }
    sender.retry_estop(later.clone(), None);
    mock.reply(&later, 202);
    mock.assert_empty();
}

#[test]
fn queued_estop_precedes_approval_retry_without_losing_approval() {
    let dir = TempDir::new("push-preempt");
    let mock = Mock::new();
    let sender = mock.sender(&dir);
    let approval = Payload::generate(Severity::Approval).unwrap();
    let estop = Payload::generate(Severity::Estop).unwrap();
    let a = sender.try_send("phone", &approval).unwrap();
    let mut stream = mock.request(&approval);
    let e = sender.try_send("phone", &estop).unwrap();
    stream
        .write_all(b"HTTP/1.1 503 Retry\r\nContent-Length: 0\r\n\r\n")
        .unwrap();
    mock.reply(&estop, 202);
    assert_eq!(receipt(e), Ok(202));
    mock.reply(&approval, 200);
    assert_eq!(receipt(a), Ok(200));
}
