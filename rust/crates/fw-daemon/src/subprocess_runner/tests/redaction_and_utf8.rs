use super::*;

#[test]
fn invalid_utf8_output_never_exceeds_max_capture_bytes() {
    // 1. Direct unit check on `truncate_utf8_bytes` with 0xFF (each becomes 3-byte U+FFFD).
    let raw = [0xFFu8; 32];
    for cap in 0..=40 {
        let (decoded, truncated) = truncate_utf8_bytes(&raw, cap);
        assert!(
            decoded.len() <= cap,
            "cap={cap}: decoded.len()={} exceeded cap",
            decoded.len()
        );
        if cap < raw.len() * 3 {
            assert!(truncated, "cap={cap} should mark truncated");
        }
    }

    // 2. End-to-end subprocess check with small `max_capture_bytes`.
    let cap = 64usize;
    let runner = SubprocessAgentRunner::with_config(
        SubprocessRunnerConfig::default()
            .with_timeout_ms(10_000)
            .with_max_capture_bytes(cap)
            .allow_executable_path(helper_exe()),
    );
    let (tx, rx) = mpsc::channel();
    let sink = Arc::new(ChannelSink::new(tx));

    let req = sample_request("run-invalid-utf8", "go");
    let plan = helper_plan("invalid_utf8", "go");
    runner.start(&req, &plan, sink).unwrap();

    let event = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("invalid utf8 completion event");
    assert_eq!(event.state, DelegateState::Completed);

    let out = runner.output("run-invalid-utf8").expect("recorded output");
    assert!(
        out.stdout.len() <= cap,
        "stdout.len()={} exceeded max_capture_bytes={cap}",
        out.stdout.len()
    );
    assert!(out.stdout_truncated);
}

#[test]
fn upper_env_masking_fails_closed_for_credential_vars_and_preserves_harmless_env() {
    for (input, secret) in [
        ("AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI123", "wJalrXUtnFEMI123"),
        ("SECRET_KEY_BASE=supersecretbase99", "supersecretbase99"),
        ("OPENAI_API_KEY_PROD=opaqueprodkey88", "opaqueprodkey88"),
        ("GITHUB_TOKEN_RO=opaquetokenro77", "opaquetokenro77"),
        ("DB_PASS=hunter2dbpass", "hunter2dbpass"),
        ("DB_PASS2=hunter2dbpass2", "hunter2dbpass2"),
        ("MY_KEY2=mykeyval22", "mykeyval22"),
        ("DB_PWD=hunter2dbpwd", "hunter2dbpwd"),
        ("MASTER_KEY_V2=masterkeyval66", "masterkeyval66"),
        ("MY_ACCESS_KEY_1=accesskeyval55", "accesskeyval55"),
        ("JWT_SIGNING_V1=jwtsignval44", "jwtsignval44"),
        ("HMAC_SIG_V1=hmacval33", "hmacval33"),
        ("OAUTH_CLIENT_V1=oauthval22", "oauthval22"),
        ("USER_CRED_1=credval11", "credval11"),
        ("SESSION_COOKIE_V2=cookieval00", "cookieval00"),
        ("BEARER_HEADER_V1=bearerval99", "bearerval99"),
        ("PRIVATE_CERT_V1=privateval88", "privateval88"),
        ("APIKEY_V2=apikeyval77", "apikeyval77"),
        ("AUTH_HEADER_V1=authval66", "authval66"),
        ("PASSPHRASE_FILE=passphraseval55", "passphraseval55"),
    ] {
        let clean = redact_stream_line(input);
        assert_eq!(clean, "<redacted>", "failed to redact {input}");
        assert!(!clean.contains(secret), "leaked {secret} in {clean:?}");
    }

    // Harmless env vars remain unredacted.
    assert_eq!(redact_stream_line("CI=true"), "CI=true");
    assert_eq!(redact_stream_line("RUST_LOG=info"), "RUST_LOG=info");
    assert_eq!(
        redact_stream_line(r#"{"token":"abc123def","env":"CI=true"}"#),
        r#"{"token":"<redacted>","env":"CI=true"}"#
    );
}

#[test]
fn stream_value_span_blocks_escaped_quote_multi_tick_and_doubled_quote_bypasses() {
    let digest_escaped = redact_stream_line(
        r#"curl -H "Authorization: Digest username=\"Mufasa\", response=\"6629fae49393\"""#,
    );
    assert_eq!(digest_escaped, r#"curl -H "Authorization: <redacted>""#);
    assert!(!digest_escaped.contains("Mufasa"));
    assert!(!digest_escaped.contains("6629fae49393"));

    let secret_escaped = redact_stream_line(r#"curl -H "X-Secret: foo\"bar""#);
    assert_eq!(secret_escaped, r#"curl -H "X-Secret: <redacted>""#);
    assert!(!secret_escaped.contains("foo"));
    assert!(!secret_escaped.contains("bar"));

    let single_escaped = redact_stream_line(r#"curl -H 'X-Secret: foo\'bar'"#);
    assert_eq!(single_escaped, r#"curl -H 'X-Secret: <redacted>'"#);
    assert!(!single_escaped.contains("foo"));
    assert!(!single_escaped.contains("bar"));

    let double_ticks = redact_stream_line("user: bob, password: ``hunter2``, role: dev");
    assert_eq!(
        double_ticks,
        "user: bob, password: ``<redacted>``, role: dev"
    );
    assert!(!double_ticks.contains("hunter2"));

    let unclosed_ticks = redact_stream_line("user: bob, password: ``hunter2");
    assert_eq!(unclosed_ticks, "user: bob, password: <redacted>");
    assert!(!unclosed_ticks.contains("hunter2"));

    let doubled_quotes = redact_stream_line(r#"user: bob, password: ""hunter2"", role: dev"#);
    assert_eq!(
        doubled_quotes,
        r#"user: bob, password: ""<redacted>"", role: dev"#
    );
    assert!(!doubled_quotes.contains("hunter2"));

    let doubled_unclosed = redact_stream_line(r#"user: bob, password: ""hunter2"#);
    assert_eq!(doubled_unclosed, "user: bob, password: <redacted>");
    assert!(!doubled_unclosed.contains("hunter2"));

    let doubled_single = redact_stream_line("user: bob, password: ''hunter2'', role: dev");
    assert_eq!(
        doubled_single,
        "user: bob, password: ''<redacted>'', role: dev"
    );
    assert!(!doubled_single.contains("hunter2"));

    let empty_json = redact_stream_line(r#"{"password":"","user":"bob"}"#);
    assert_eq!(empty_json, r#"{"password":"<redacted>","user":"bob"}"#);
}

#[test]
fn single_line_json_escaped_pem_redacts_key_without_dropping_following_lines() {
    let begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let input = format!(
        "before line\n\
         {{\"pem\":\"{begin}\\nMIIEsupersecretbody\\n{end}\\n\"}}\n\
         after single-line pem\n\
         {begin}\n\
         MIIEmultilinesecret\n\
         {end}\n\
         after multi-line pem\n"
    );
    let cleaned = sanitize_stream_text(&input);
    assert!(cleaned.contains("before line"), "{cleaned:?}");
    assert!(cleaned.contains("after single-line pem"), "{cleaned:?}");
    assert!(cleaned.contains("after multi-line pem"), "{cleaned:?}");
    assert!(!cleaned.contains("MIIEsupersecretbody"), "{cleaned:?}");
    assert!(!cleaned.contains("MIIEmultilinesecret"), "{cleaned:?}");
}

#[test]
fn mixed_pem_cert_begin_and_private_key_end_does_not_latch_private_key_mode() {
    let cert_begin = ["-----BEGIN ", "CERTIFICATE-----"].concat();
    let key_begin = ["-----BEGIN ", "RSA PRIVATE ", "KEY-----"].concat();
    let key_end = ["-----END ", "RSA PRIVATE ", "KEY-----"].concat();
    let input = format!(
        "before mixed line\n\
         {cert_begin} harmless cert note {key_end}\n\
         after mixed line must survive\n\
         {cert_begin} note {key_begin}\n\
         MIIEsecretbodyaftercert\n\
         {key_end}\n\
         after real key must survive\n"
    );
    let cleaned = sanitize_stream_text(&input);
    assert!(cleaned.contains("before mixed line"), "{cleaned:?}");
    assert!(
        cleaned.contains("after mixed line must survive"),
        "mixed BEGIN CERTIFICATE / END PRIVATE KEY line falsely latched private_key mode: {cleaned:?}"
    );
    assert!(!cleaned.contains("MIIEsecretbodyaftercert"), "{cleaned:?}");
    assert!(
        cleaned.contains("after real key must survive"),
        "{cleaned:?}"
    );
}

#[test]
fn kill_and_reap_releases_child_mutex_before_waiting_and_cancel_completes_promptly() {
    let plan = helper_plan("hang", "x");
    let resolved = canonicalize_allowed_executable(Path::new(&plan.program)).unwrap();
    let plan_env = normalized_plan_env(&plan.env).unwrap();
    let mut cmd = build_std_command(
        &resolved,
        None,
        &plan,
        plan_env.as_ref(),
        PermissionMode::default(),
    );
    let guard = ChildGuard::spawn_in_tree(&mut cmd).unwrap();
    let child_lock = Arc::new(Mutex::new(Some(guard)));

    // Reaping takes the ChildGuard out of the mutex before kill_and_wait, leaving
    // the slot empty and immediately lockable.
    kill_and_reap(&child_lock);
    assert!(
        child_lock
            .try_lock()
            .expect("child lock must be uncontended")
            .is_none()
    );

    // Concurrent cancel() and runner drop on hanging children finish well before deadline.
    let runner = Arc::new(runner_for_helper(10_000));
    let sink = Arc::new(RecordingSink::new());
    let req = sample_request("run-cancel-lock", "x");
    runner.start(&req, &plan, sink).unwrap();

    let started = Instant::now();
    let outcome = runner.cancel(&req.run_id).unwrap();
    assert_eq!(outcome, CancelOutcome::Cancelled);
    assert!(
        started.elapsed() < Duration::from_millis(CANCEL_WAIT_DEADLINE_MS),
        "cancel took {:?}, approaching CANCEL_WAIT_DEADLINE_MS",
        started.elapsed()
    );
}

#[test]
fn redacts_cookie_set_cookie_and_authorization_through_end_of_line() {
    let cookie = redact_stream_line("Cookie: _ga=1; sessionid=abc123");
    assert_eq!(cookie, "Cookie: <redacted>");
    assert!(!cookie.contains("sessionid"));
    assert!(!cookie.contains("abc123"));

    let set_cookie = redact_stream_line("Set-Cookie: sid=xyz789; HttpOnly; Secure; Path=/");
    assert_eq!(set_cookie, "Set-Cookie: <redacted>");
    assert!(!set_cookie.contains("xyz789"));

    let auth = redact_stream_line("Authorization: Custom foo=1; param=tok999");
    assert_eq!(auth, "Authorization: <redacted>");
    assert!(!auth.contains("tok999"));

    let curl_cookie =
        redact_stream_line(r#"curl -H "Cookie: _ga=1; sessionid=abc123" https://example.com"#);
    assert_eq!(
        curl_cookie,
        r#"curl -H "Cookie: <redacted>" https://example.com"#
    );
    assert!(!curl_cookie.contains("sessionid"));

    let json_cookie = redact_stream_line(r#"{"cookie":"_ga=1; sessionid=abc123","user":"bob"}"#);
    assert_eq!(json_cookie, r#"{"cookie":"<redacted>","user":"bob"}"#);
}

#[test]
fn redacts_cli_secret_flags_with_whitespace_separator() {
    let pass = redact_stream_line("cli --password hunter2 --user bob");
    assert_eq!(pass, "cli --password <redacted> --user bob");
    assert!(!pass.contains("hunter2"));

    let tok = redact_stream_line("cli --token abc123");
    assert_eq!(tok, "cli --token <redacted>");
    assert!(!tok.contains("abc123"));

    let api_key = redact_stream_line("cli --api-key xyz --verbose");
    assert_eq!(api_key, "cli --api-key <redacted> --verbose");
    assert!(!api_key.contains("xyz"));

    let quoted = redact_stream_line(r#"cli --password "my secret pass" --user bob"#);
    assert_eq!(quoted, r#"cli --password "<redacted>" --user bob"#);
    assert!(!quoted.contains("secret"));

    let single_quoted = redact_stream_line("cli --token 'single quoted' --ok");
    assert_eq!(single_quoted, "cli --token '<redacted>' --ok");
    assert!(!single_quoted.contains("single"));

    let nested = redact_stream_line(r#"sh -c "tool --api-key secretval""#);
    assert_eq!(nested, r#"sh -c "tool --api-key <redacted>""#);
    assert!(!nested.contains("secretval"));

    let bool_before_secret = redact_stream_line("cli --use-token --api-key supersecret");
    assert_eq!(bool_before_secret, "cli --use-token --api-key <redacted>");
    assert!(!bool_before_secret.contains("supersecret"));

    let harmless = "cli --model gpt-5 --verbose";
    assert_eq!(redact_stream_line(harmless), harmless);
}

#[test]
fn wait_and_snapshot_drops_partial_tail_when_truncated_or_before_eof() {
    // Case 1: capture truncated mid-line before newline — drop partial tail so cut-off
    // token prefixes are never exposed.
    let truncated_cap = StreamCapture::new();
    {
        let mut state = truncated_cap.buf.lock().unwrap();
        state
            .bytes
            .extend_from_slice(b"ok line\nBearer ghp_partial_cut");
        state.truncated = true;
        state.eof = true;
    }
    let (out, truncated) =
        truncated_cap.wait_and_snapshot(Instant::now() + Duration::from_secs(1), 1024);
    assert!(truncated);
    assert_eq!(out, "ok line\n");
    assert!(!out.contains("ghp_partial"));

    // Case 2: drain deadline expired before EOF — also drop partial tail.
    let pre_eof_cap = StreamCapture::new();
    {
        let mut state = pre_eof_cap.buf.lock().unwrap();
        state
            .bytes
            .extend_from_slice(b"ok line\nBearer ghp_partial_cut");
        state.truncated = false;
        state.eof = false;
    }
    let (out, _truncated) = pre_eof_cap.wait_and_snapshot(Instant::now(), 1024);
    assert_eq!(out, "ok line\n");
    assert!(!out.contains("ghp_partial"));

    // Case 3: complete non-truncated EOF preserves a benign trailing partial line.
    let complete_cap = StreamCapture::new();
    {
        let mut state = complete_cap.buf.lock().unwrap();
        state.bytes.extend_from_slice(b"ok line\nfinal partial");
        state.truncated = false;
        state.eof = true;
    }
    let (out, truncated) =
        complete_cap.wait_and_snapshot(Instant::now() + Duration::from_secs(1), 1024);
    assert!(!truncated);
    assert_eq!(out, "ok line\nfinal partial");
}

#[test]
fn line_sanitizer_exact_stream_scrubber_masks_opaque_secret_across_chunks() {
    let opaque = "opaque-child-env-secret-9876543210";
    let mut sanitizer = LineSanitizer::with_exact_secrets(vec![opaque.to_owned()]);
    let mut out = String::new();
    let payload = format!("part1 {opaque} part2\n");
    for byte in payload.as_bytes() {
        sanitizer.push_bytes(&[*byte], &mut out);
        assert!(!out.contains(opaque));
    }
    sanitizer.finish_pending(&mut out);
    assert_eq!(out, "part1 <redacted> part2\n");
}
