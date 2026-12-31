#[test]
fn path_traversal_bad_ids_and_oversized_payloads_are_rejected() {
    let dir = temp_root("fw-pwa-traversal");
    let store = AttachmentStore::new(&dir, 64).unwrap();

    let bad_ids = [
        "",
        ".",
        "..",
        "../secret",
        "..\\secret",
        "a/b",
        "a\\b",
        "foo.txt",
        "foo%2fbar",
        "foo%2e%2ebar",
        "has space",
        "null\0byte",
        "CON",
        "nul",
        "COM1",
        &"a".repeat(MAX_ATTACHMENT_ID_LEN + 1),
    ];
    for bad in bad_ids {
        assert!(
            matches!(
                AttachmentStore::validate_id(bad),
                Err(AttachmentError::InvalidId)
            ),
            "{bad:?}"
        );
        // Only send HTTP-valid target characters through HTTP parser; control chars fail 400 too.
        let resp = route_request(
            &get_req(
                &format!("/v1/attachments/{bad}"),
                "127.0.0.1",
                &auth_header(),
            ),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(resp.status, 400, "{bad:?}");
    }

    // Oversized POST is refused with 413.
    let too_big = vec![b'x'; 65];
    let post_big = route_request(
        &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), &too_big),
        PhonePwaConfig::default(),
        &store,
        &bearer(),
    );
    assert_eq!(post_big.status, 413);
    assert_eq!(
        json_body(&post_big)["error"]["code"],
        "attachment_too_large"
    );

    // Oversized file planted on disk is also refused on GET with 413.
    fs::write(dir.join("oversized_on_disk"), &too_big).unwrap();
    let get_big = route_request(
        &get_req(
            "/v1/attachments/oversized_on_disk",
            "127.0.0.1",
            &auth_header(),
        ),
        PhonePwaConfig::default(),
        &store,
        &bearer(),
    );
    assert_eq!(get_big.status, 413);
    assert_eq!(json_body(&get_big)["error"]["code"], "attachment_too_large");

    // Synthetic containment check blocks sibling prefix traps and nested paths.
    let root = Path::new("/srv/fw/attachments");
    assert!(
        AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments/ok")).is_ok()
    );
    assert!(matches!(
        AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments_evil/ok")),
        Err(AttachmentError::PathEscape)
    ));
    assert!(matches!(
        AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/secret")),
        Err(AttachmentError::PathEscape)
    ));
    assert!(matches!(
        AttachmentStore::verify_contained_path(root, Path::new("/srv/fw/attachments/sub/ok")),
        Err(AttachmentError::PathEscape)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn symlink_and_junction_escapes_are_blocked_with_403() {
    let fixture = RedirectFixture::new("fw-pwa-escape");
    // Redirected attachments root itself is rejected at construction.
    assert!(matches!(
        AttachmentStore::new(&fixture.link, 4096),
        Err(AttachmentError::PathEscape)
    ));

    let store_dir = fixture.root.join("attachments");
    let store = AttachmentStore::new(&store_dir, 4096).unwrap();

    let outside_file = fixture.target.join("secret.txt");
    fs::write(&outside_file, b"TOP_SECRET_OUTSIDE_ROOT").unwrap();

    // Directory redirect (NTFS junction on Windows / symlink on Unix) planted inside
    // the attachments root under a valid ID is blocked with 403.
    let _dir_escape = RedirectGuard::new(store_dir.join("escape_dir"), &fixture.target);
    let resp = route_request(
        &get_req("/v1/attachments/escape_dir", "127.0.0.1", &auth_header()),
        PhonePwaConfig::default(),
        &store,
        &bearer(),
    );
    assert_eq!(resp.status, 403);
    assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");

    // File symlink planted inside the attachments root pointing outside (Unix always,
    // Windows when symlink privileges / Developer Mode are enabled).
    #[cfg(unix)]
    {
        let file_link = store_dir.join("escape_file");
        std::os::unix::fs::symlink(&outside_file, &file_link).unwrap();
        let resp = route_request(
            &get_req("/v1/attachments/escape_file", "127.0.0.1", &auth_header()),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(resp.status, 403);
        assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");
        assert!(!String::from_utf8_lossy(&resp.body).contains("TOP_SECRET"));
        let _ = fs::remove_file(&file_link);
    }
    #[cfg(windows)]
    {
        let file_link = store_dir.join("escape_file");
        if std::os::windows::fs::symlink_file(&outside_file, &file_link).is_ok() {
            let resp = route_request(
                &get_req("/v1/attachments/escape_file", "127.0.0.1", &auth_header()),
                PhonePwaConfig::default(),
                &store,
                &bearer(),
            );
            assert_eq!(resp.status, 403);
            assert_eq!(json_body(&resp)["error"]["code"], "attachment_path_blocked");
            assert!(!String::from_utf8_lossy(&resp.body).contains("TOP_SECRET"));
            let _ = fs::remove_file(&file_link);
        }
    }

    // register_local_file also refuses redirected/symlinked source paths.
    assert!(matches!(
        store.register_local_file(Some("from_redirect"), &fixture.link.join("secret.txt")),
        Err(AttachmentError::PathEscape)
    ));
    let receipt = store
        .register_local_file(Some("safe_copy"), &outside_file)
        .unwrap();
    assert_eq!(receipt.id, "safe_copy");
    assert_eq!(receipt.size_bytes, b"TOP_SECRET_OUTSIDE_ROOT".len());
    assert_eq!(
        store.read("safe_copy").unwrap().bytes,
        b"TOP_SECRET_OUTSIDE_ROOT"
    );
}

#[test]
fn host_header_enforces_loopback_unless_remote_phone_mode_allows_tailscale() {
    let dir = temp_root("fw-pwa-host");
    let store = AttachmentStore::new(&dir, 1024).unwrap();
    let pinned_ip = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 5));
    let local = PhonePwaConfig::default();
    let unpinned_remote = PhonePwaConfig {
        remote_phone_enabled: true,
        allowed_remote_bind_ip: None,
    };
    let remote = PhonePwaConfig {
        remote_phone_enabled: true,
        allowed_remote_bind_ip: Some(pinned_ip),
    };

    for host in ["127.0.0.1:7777", "localhost:8080", "[::1]:9000"] {
        for cfg in [local, unpinned_remote, remote] {
            assert_eq!(
                route_request(
                    &get_req(MANIFEST_PATH, host, &auth_header()),
                    cfg,
                    &store,
                    &bearer()
                )
                .status,
                200,
                "{host}"
            );
        }
    }

    for ts_host in ["100.64.0.5:7777", "my-pc.tail1234.ts.net:7777"] {
        assert_eq!(
            route_request(
                &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                local,
                &store,
                &bearer()
            )
            .status,
            400,
            "local mode must reject {ts_host}"
        );
        assert_eq!(
            route_request(
                &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                unpinned_remote,
                &store,
                &bearer()
            )
            .status,
            400,
            "unpinned remote mode must reject {ts_host}"
        );
        assert_eq!(
            route_request(
                &get_req(MANIFEST_PATH, ts_host, &auth_header()),
                remote,
                &store,
                &bearer()
            )
            .status,
            200,
            "pinned remote mode should allow {ts_host}"
        );
    }

    // A different CGNAT IP (not the pinned one) is rejected even in remote mode.
    assert_eq!(
        route_request(
            &get_req(MANIFEST_PATH, "100.127.255.1:7777", &auth_header()),
            remote,
            &store,
            &bearer()
        )
        .status,
        400,
        "mismatched CGNAT Host must be rejected"
    );

    for bad_host in [
        "0.0.0.0:7777",
        "8.8.8.8:7777",
        "192.168.1.5:7777",
        "evil.example",
        "ts.net",
        "single.ts.net",
        "100.63.255.255:7777",
        "100.128.0.1:7777",
    ] {
        assert_eq!(
            route_request(
                &get_req(MANIFEST_PATH, bad_host, &auth_header()),
                remote,
                &store,
                &bearer()
            )
            .status,
            400,
            "remote mode must reject {bad_host}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn server_refuses_disallowed_bind_addresses_before_opening_socket() {
    let dir = temp_root("fw-pwa-bind");
    let store = AttachmentStore::new(&dir, 1024).unwrap();
    let pinned = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));
    let other = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 2));

    let err = PhonePwaServer::bind(
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
        PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: Some(pinned),
        },
        bearer(),
        store.clone(),
    )
    .err()
    .expect("0.0.0.0 must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

    let err = PhonePwaServer::bind(
        SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 0)),
        PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: Some(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))),
        },
        bearer(),
        store.clone(),
    )
    .err()
    .expect("public IP must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

    let err = PhonePwaServer::bind(
        SocketAddr::new(pinned, 0),
        PhonePwaConfig {
            remote_phone_enabled: false,
            allowed_remote_bind_ip: Some(pinned),
        },
        bearer(),
        store.clone(),
    )
    .err()
    .expect("Tailscale IP must fail closed when remote phone mode is disabled");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

    let err = PhonePwaServer::bind(
        SocketAddr::new(pinned, 0),
        PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: None,
        },
        bearer(),
        store.clone(),
    )
    .err()
    .expect("Tailscale IP must fail closed when allowed_remote_bind_ip is None");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

    let err = PhonePwaServer::bind(
        SocketAddr::new(other, 0),
        PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: Some(pinned),
        },
        bearer(),
        store,
    )
    .err()
    .expect("mismatched CGNAT IP must fail closed");
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn serve_stream_rejects_disallowed_peers_with_403_before_reading_headers() {
    let dir = temp_root("fw-pwa-peer-check");
    let store = AttachmentStore::new(&dir, 1024).unwrap();
    let pinned = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 10));

    // Helper that creates a connected TCP pair without sending any client bytes,
    // runs serve_stream with a synthetic peer address, and returns the raw response.
    let probe_peer = |server: &PhonePwaServer, peer: SocketAddr| -> Vec<u8> {
        let pair_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let pair_addr = pair_listener.local_addr().unwrap();
        let mut client = TcpStream::connect(pair_addr).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (server_stream, _) = pair_listener.accept().unwrap();
        // Notice: client sends ZERO bytes; peer rejection must fire before reading headers.
        server.serve_stream(server_stream, peer, None);
        let mut out = Vec::new();
        client.read_to_end(&mut out).unwrap();
        out
    };

    let local_server = PhonePwaServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        PhonePwaConfig::default(),
        bearer(),
        store.clone(),
    )
    .unwrap();

    // Local mode rejects LAN, public, and CGNAT peers with 403 before reading headers.
    for peer in [
        SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 50000)),
        SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 50001)),
        SocketAddr::from((Ipv4Addr::new(100, 64, 0, 25), 50002)),
    ] {
        let raw = probe_peer(&local_server, peer);
        let text = String::from_utf8(raw).unwrap();
        assert!(
            text.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "local mode must reject {peer}: {text}"
        );
        assert!(text.contains("peer_not_allowed"), "{text}");
    }

    let remote_server = PhonePwaServer::bind(
        SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        PhonePwaConfig {
            remote_phone_enabled: true,
            allowed_remote_bind_ip: Some(pinned),
        },
        bearer(),
        store,
    )
    .unwrap();

    // Remote mode still rejects LAN and public peers before reading headers.
    for peer in [
        SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 50003)),
        SocketAddr::from((Ipv4Addr::new(8, 8, 8, 8), 50004)),
    ] {
        let raw = probe_peer(&remote_server, peer);
        let text = String::from_utf8(raw).unwrap();
        assert!(
            text.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "remote mode must reject {peer}: {text}"
        );
        assert!(text.contains("peer_not_allowed"), "{text}");
    }

    // Remote mode accepts a Tailscale CGNAT peer (100.64.0.25) and serves the manifest.
    let pair_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let pair_addr = pair_listener.local_addr().unwrap();
    let mut client = TcpStream::connect(pair_addr).unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let (server_stream, _) = pair_listener.accept().unwrap();
    client
        .write_all(&get_req(MANIFEST_PATH, "100.64.0.10:7777", &auth_header()))
        .unwrap();
    remote_server.serve_stream(
        server_stream,
        SocketAddr::from((Ipv4Addr::new(100, 64, 0, 25), 50005)),
        None,
    );
    let mut ok_out = Vec::new();
    client.read_to_end(&mut ok_out).unwrap();
    let ok_text = String::from_utf8(ok_out).unwrap();
    assert!(
        ok_text.starts_with("HTTP/1.1 200 OK\r\n"),
        "remote mode should serve CGNAT peer: {ok_text}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn listener_accepts_a_device_key_until_it_is_revoked() {
    use crate::auth_store::device_credentials::{Issued, issue, revoke};
    use RuntimeEnvironment::{Production, Staging};
    let dir = temp_root("fw-pwa-device");
    let now = chrono::Utc::now().timestamp() as u64;
    let Issued::Granted(key, device) = issue(&dir, Staging, "phone-0001", "Phone", now).unwrap()
    else {
        panic!("device refused");
    };
    let store = AttachmentStore::new(&dir, 1024).unwrap();
    let bind = || {
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
        PhonePwaServer::bind(addr, PhonePwaConfig::default(), bearer(), store.clone()).unwrap()
    };
    let device_header = format!("Authorization: Bearer {}\r\n", *key);
    // A new listener each time, as after a restart. The body is read only once authorized.
    let upload = |server: &PhonePwaServer, header: &str| {
        let mut client = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        client.write_all(&post_req(ATTACHMENTS_PATH, "127.0.0.1", header, b"ok")).unwrap();
        let until = Instant::now() + IO_DEADLINE;
        while !server.serve_one().unwrap() && Instant::now() < until {
            thread::sleep(Duration::from_millis(5));
        }
        let mut head = [0; 12];
        client.read_exact(&mut head).unwrap();
        String::from_utf8(head[9..].to_vec()).unwrap()
    };
    assert_eq!(upload(&bind().with_devices(&dir, Staging), &device_header), "201");
    assert_eq!(upload(&bind().with_devices(&dir, Staging), &auth_header()), "201");
    assert_eq!(upload(&bind().with_devices(&dir, Production), &device_header), "401");
    assert_eq!(upload(&bind(), &device_header), "401");
    assert!(revoke(&dir, Staging, &device.id, now).unwrap());
    assert_eq!(upload(&bind().with_devices(&dir, Staging), &device_header), "401");
    let _ = fs::remove_dir_all(&dir);
}
