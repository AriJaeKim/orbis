// The only socket test: binds 127.0.0.1 only, never leaves the host.
#[test]
fn server_binds_loopback_only_and_serves_routed_bytes() {
    let server = LoopbackServer::bind(0, None).unwrap();
    let addr = server.local_addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    let client = std::thread::spawn(move || {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        s.write_all(b"GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        out
    });
    let (st, p) = (status(), providers());
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while !client.is_finished() && Instant::now() < deadline {
        server.serve_one(&snap).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let out = client.join().unwrap();
    assert!(out.starts_with(b"HTTP/1.1 200 OK\r\n"));
    assert!(String::from_utf8_lossy(&out).contains("\"ok\":true"));
}

#[test]
fn valid_bearer_token_returns_200_and_304() {
    for path in ["/v1/status", "/v1/pacing", "/v1/providers"] {
        let ok = send_auth(&get(path, &auth(&format!("Bearer {TOKEN}"))));
        assert_eq!(ok.status, 200, "{path}");
        // Authentication does not change the representation or its tag.
        assert_eq!(ok.body, send(&get(path, "")).body, "{path}");
        let tag = ok.header("etag").unwrap();
        let hit = send_auth(&get(
            path,
            &format!(
                "{}If-None-Match: {tag}\r\n",
                auth(&format!("Bearer {TOKEN}"))
            ),
        ));
        assert_eq!(hit.status, 304, "{path}");
        assert!(hit.body.is_empty());
    }
    // Scheme is case-insensitive and 1*SP separates it from the credential.
    for value in [
        format!("bearer {TOKEN}"),
        format!("BEARER {TOKEN}"),
        format!("Bearer   {TOKEN}"),
    ] {
        assert_eq!(
            send_auth(&get("/v1/status", &auth(&value))).status,
            200,
            "{value}"
        );
    }
}

#[test]
fn missing_token_returns_401_with_fixed_body() {
    for path in ["/v1/status", "/v1/pacing", "/v1/providers", "/v1/ready"] {
        assert_unauthorized(&send_auth(&get(path, "")), path);
        // An ETag cannot be used to probe a protected route either.
        assert_unauthorized(&send_auth(&get(path, "If-None-Match: *\r\n")), path);
    }
    // HEAD gets the same status and headers without a body.
    let r = send_auth(b"HEAD /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(r.status, 401);
    assert!(r.body.is_empty());
    assert_eq!(r.header("www-authenticate"), Some("Bearer"));
    // Authentication precedes method handling on protected routes.
    let r = send_auth(b"POST /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_unauthorized(&r, "POST");
    // Unknown paths stay 404, without a challenge.
    let r = send_auth(&get("/v1/nope", ""));
    assert_eq!(r.status, 404);
    assert!(r.header("www-authenticate").is_none());
}

#[test]
fn wrong_or_malformed_token_returns_401_without_echo() {
    let mut flipped = TOKEN.to_owned().into_bytes();
    flipped[TOKEN.len() - 1] = b'0';
    let flipped = String::from_utf8(flipped).unwrap();
    let long = "a".repeat(MAX_TOKEN_LEN + 1);
    let cases = [
        format!("Bearer {flipped}"),
        format!("Bearer {}", &TOKEN[..TOKEN.len() - 1]),
        format!("Bearer {TOKEN}0"),
        format!("Bearer {}", TOKEN.to_ascii_uppercase()),
        format!("Basic {TOKEN}"),
        format!("Token {TOKEN}"),
        format!("Bearer{TOKEN}"),
        format!("Bearer {TOKEN} extra"),
        format!("Bearer ={TOKEN}"),
        format!("Bearer \"{TOKEN}\""),
        format!("Bearer {long}"),
        "Bearer".to_owned(),
        "Bearer ".to_owned(),
        String::new(),
    ];
    for value in &cases {
        let r = send_auth(&get("/v1/status", &auth(value)));
        assert_unauthorized(&r, value);
        let text = String::from_utf8_lossy(&r.to_bytes()).into_owned();
        assert!(!text.contains(TOKEN) && !text.contains(&flipped), "{value}");
        assert!(
            !text.contains("Basic") && !text.contains("extra"),
            "{value}"
        );
    }
    // A duplicated Authorization header is a malformed request, not a retry.
    let r = send_auth(&get(
        "/v1/status",
        &format!("{}{}", auth(&format!("Bearer {TOKEN}")), auth("Bearer x")),
    ));
    assert_eq!(r.status, 400);
    assert_eq!(code(&r), "duplicate_authorization");
    assert!(!String::from_utf8_lossy(&r.body).contains(TOKEN));
}

#[test]
fn cookie_auth_parser_rejects_malformed_and_duplicate_values_and_requires_web_host() {
    let tok = bearer();
    let legacy = tok.legacy_browser_cookie();
    assert_ne!(legacy, TOKEN);
    assert!(!tok.authorizes(Some(&format!("Bearer {legacy}"))));
    assert!(!tok.authorizes_cookie(Some(&format!("fw_session={TOKEN}"))));
    assert!(tok.authorizes_cookie(Some(&format!("fw_session={legacy}"))));
    assert!(tok.authorizes_cookie(Some(&format!("a=1; fw_session={legacy}; b=2"))));
    assert!(tok.authorizes_cookie(Some(&format!("fw_session={legacy};"))));

    let mut flipped = legacy.clone().into_bytes();
    flipped[legacy.len() - 1] = if flipped[legacy.len() - 1] == b'0' {
        b'1'
    } else {
        b'0'
    };
    let flipped = String::from_utf8(flipped).unwrap();
    let long = "a".repeat(MAX_TOKEN_LEN + 1);
    for bad in [
        None,
        Some(""),
        Some("other=1"),
        Some("fw_session"),
        Some("fw_session="),
        Some("fw_session= "),
        Some(&*format!("fw_session={TOKEN}")),
        Some(&*format!("fw_session={flipped}")),
        Some(&*format!("fw_session=\"{legacy}\"")),
        Some(&*format!("fw_session= {legacy}")),
        Some(&*format!("fw_session = {legacy}")),
        Some(&*format!("FW_SESSION={legacy}")),
        Some(&*format!("fw_session={long}")),
        Some(&*format!("fw_session={legacy}; fw_session={legacy}")),
        Some(&*format!("garbage; fw_session={legacy}")),
    ] {
        assert!(!tok.authorizes_cookie(bad), "unexpected match for {bad:?}");
    }

    // Without web_host (index_html_path) configured, even the exact right cookie returns 401.
    let r = send_auth(&get(
        "/v1/status",
        &format!("Cookie: fw_session={legacy}\r\n"),
    ));
    assert_unauthorized(&r, "cookie without web_host");
    assert!(!String::from_utf8_lossy(&r.to_bytes()).contains(&legacy));

    // Duplicate Cookie headers return 400 duplicate_cookie without echoing the secret.
    let dup = send_auth(&get(
        "/v1/status",
        &format!("Cookie: a=1\r\nCookie: fw_session={legacy}\r\n"),
    ));
    assert_eq!(dup.status, 400);
    assert_eq!(code(&dup), "duplicate_cookie");
    assert!(!String::from_utf8_lossy(&dup.to_bytes()).contains(&legacy));
}

#[test]
fn strict_loopback_host_rejects_tailscale_and_malformed_authorities() {
    for ok in [
        "127.0.0.1",
        "127.0.0.1:7777",
        "localhost",
        "LOCALHOST:39180",
        "[::1]",
        "[::1]:7777",
    ] {
        assert!(
            is_strict_loopback_host(Some(ok)),
            "expected loopback for {ok}"
        );
    }
    for bad in [
        None,
        Some(""),
        Some("localhost."),
        Some("127.0.0.1:"),
        Some("127.0.0.1:999999"),
        Some("[::1"),
        Some("mybox.tail1234.ts.net"),
        Some("mybox.tail1234.ts.net:8444"),
        Some("100.64.0.1:8444"),
        Some("evil.example"),
    ] {
        assert!(
            !is_strict_loopback_host(bad),
            "expected non-loopback for {bad:?}"
        );
    }
}

#[test]
fn health_stays_unauthenticated_when_a_token_is_configured() {
    for extra in [
        String::new(),
        auth("Bearer wrong"),
        auth("garbage"),
        auth(&format!("Bearer {TOKEN}")),
    ] {
        let r = send_auth(&get("/v1/health", &extra));
        assert_eq!(r.status, 200, "{extra:?}");
        assert_eq!(body(&r)["ok"], true);
        assert!(r.header("www-authenticate").is_none());
    }
}

#[test]
fn bearer_token_validation_and_debug_never_reveal_the_secret() {
    for bad in [
        "",
        &TOKEN[..MIN_TOKEN_LEN - 1],
        &"a".repeat(MAX_TOKEN_LEN + 1),
        "0123456789abcdef 0123456789abcdef",
        "0123456789abcdef\"0123456789abcdef",
        "================================",
        "=0123456789abcdef0123456789abcdef",
    ] {
        let e = BearerToken::new(bad).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert!(bad.is_empty() || !e.to_string().contains(bad), "{bad:?}");
    }
    for good in [
        TOKEN.to_owned(),
        "a".repeat(MAX_TOKEN_LEN),
        format!("{TOKEN}-._~+/=="),
    ] {
        assert!(BearerToken::new(&good).unwrap().matches(&good), "{good}");
    }
    let t = bearer();
    assert_eq!(format!("{t:?}"), "BearerToken(<redacted>)");
}

#[test]
fn token_comparison_is_constant_time_over_full_digests() {
    let t = bearer();
    assert!(t.matches(TOKEN));
    // A difference at any single position, a prefix, an extension and a different
    // length all fail through the same full 32-byte fold.
    for i in 0..TOKEN.len() {
        let mut b = TOKEN.as_bytes().to_vec();
        b[i] ^= 0x01;
        assert!(!t.matches(std::str::from_utf8(&b).unwrap()), "{i}");
    }
    for other in ["", "0", &TOKEN[..16], &format!("{TOKEN}{TOKEN}")] {
        assert!(!t.matches(other), "{other:?}");
    }
    // digest_eq compares fixed-size digests, so the expected length never shortens
    // or lengthens the loop: every input is reduced to 32 bytes first.
    let expected: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
    assert!(digest_eq(&expected, TOKEN.as_bytes()));
    for byte in 0..32 {
        let mut e = expected;
        e[byte] ^= 0x80;
        assert!(!digest_eq(&e, TOKEN.as_bytes()), "{byte}");
    }
    // The token's digest, not the token, is what the server keeps.
    assert_eq!(t.digest, expected);
}

#[test]
fn ct_eq_32_equal_digests() {
    let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
    let b = a;
    assert!(ct_eq_32(&a, &b));
    assert!(ct_eq_32(&[0u8; 32], &[0u8; 32]));
    assert!(ct_eq_32(&[0xFFu8; 32], &[0xFFu8; 32]));
}

#[test]
fn ct_eq_32_first_byte_mismatch() {
    let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
    for bit in 0..8 {
        let mut b = a;
        b[0] ^= 1 << bit;
        assert!(!ct_eq_32(&a, &b), "bit {bit}");
    }
}

#[test]
fn ct_eq_32_last_byte_mismatch() {
    let a: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
    for bit in 0..8 {
        let mut b = a;
        b[31] ^= 1 << bit;
        assert!(!ct_eq_32(&a, &b), "bit {bit}");
    }
}

#[test]
fn digest_eq_length_mismatch() {
    let expected: [u8; 32] = Sha256::digest(TOKEN.as_bytes()).into();
    let longer = format!("{TOKEN}x");
    let doubled = format!("{TOKEN}{TOKEN}");
    for presented in [
        &b""[..],
        &TOKEN.as_bytes()[..1],
        &TOKEN.as_bytes()[..TOKEN.len() - 1],
        longer.as_bytes(),
        doubled.as_bytes(),
    ] {
        assert!(!digest_eq(&expected, presented), "len {}", presented.len());
    }
    assert!(digest_eq(&expected, TOKEN.as_bytes()));
}

// Binds 127.0.0.1 only: the authenticated server answers 401 then 200.
#[test]
fn authenticated_server_requires_bearer_over_loopback() {
    let server = LoopbackServer::bind(0, Some(bearer())).unwrap();
    assert!(server.requires_token());
    let addr = server.local_addr().unwrap();
    assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
    let client = std::thread::spawn(move || {
        let ask = |extra: &str| {
            let mut s = TcpStream::connect(addr).unwrap();
            s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            s.write_all(
                format!("GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}\r\n").as_bytes(),
            )
            .unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            out
        };
        (ask(""), ask(&format!("Authorization: Bearer {TOKEN}\r\n")))
    });
    let (st, p) = (status(), providers());
    let snap = Snapshot {
        status: &st.into(),
        providers: &p,
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    while !client.is_finished() && Instant::now() < deadline {
        server.serve_one(&snap).unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    let (denied, allowed) = client.join().unwrap();
    assert!(denied.starts_with(b"HTTP/1.1 401 Unauthorized\r\n"));
    assert!(String::from_utf8_lossy(&denied).contains("WWW-Authenticate: Bearer\r\n"));
    assert!(allowed.starts_with(b"HTTP/1.1 200 OK\r\n"));
    assert!(String::from_utf8_lossy(&allowed).contains("\"weekly_pct\":45.1"));
}
