use super::*;

#[test]
fn bonsai_local_loopback_round_trip_parses_content_and_usage() {
    let body = serde_json::json!({
        "id": "chatcmpl-bonsai-001",
        "object": "chat.completion",
        "model": "bonsai-2.5-27b",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Pong from local Bonsai!"
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 18,
            "completion_tokens": 7,
            "total_tokens": 25
        }
    })
    .to_string();

    let raw_response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();

    let (base_url, server) = spawn_one_shot_server(raw_response);
    let runner = NativeHarnessRunner::loopback_default();

    let request = NativeChatRequest::new(
        NativeProviderTarget::BonsaiLocal {
            base_url,
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        },
        vec![
            ChatMessage::system("You are concise."),
            ChatMessage::user("Ping"),
        ],
    )
    .with_temperature(0.2)
    .with_max_tokens(64);

    let reply = runner.complete(&request).expect("loopback round-trip");
    assert_eq!(reply.model, "bonsai-2.5-27b");
    assert_eq!(reply.content, "Pong from local Bonsai!");
    assert_eq!(reply.finish_reason.as_deref(), Some("stop"));
    assert_eq!(
        reply.usage,
        NormalizedTokenUsage {
            prompt_tokens: Some(18),
            completion_tokens: Some(7),
            total_tokens: Some(25),
        }
    );

    // Verify the HTTP wire request sent to the local mock server.
    let wire = server.join().expect("server thread");
    let wire_str = String::from_utf8(wire).expect("utf8 wire request");
    let (head, json_body) = wire_str.split_once("\r\n\r\n").expect("split head/body");
    assert!(head.starts_with("POST /v1/chat/completions HTTP/1.1\r\n"));
    assert!(
        !head.to_ascii_lowercase().contains("authorization:"),
        "local Bonsai target without key must not send Authorization header"
    );
    let sent: Value = serde_json::from_str(json_body).expect("valid JSON request");
    assert_eq!(sent["model"], "bonsai-2.5-27b");
    assert_eq!(sent["stream"], false);
    assert_eq!(sent["max_tokens"], 64);
    assert_eq!(sent["messages"][0]["role"], "system");
    assert_eq!(sent["messages"][1]["content"], "Ping");
}

#[test]
fn loopback_chunked_response_and_derived_total_tokens() {
    let body = serde_json::json!({
        "model": "qwen2.5-coder:7b",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "chunked hello" },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 11,
            "completion_tokens": 4
        }
    })
    .to_string();

    let (part1, part2) = body.split_at(body.len() / 2);
    let raw_response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x};ext=1\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        part1.len(),
        part1,
        part2.len(),
        part2
    )
    .into_bytes();

    let (base_url, server) = spawn_one_shot_server(raw_response);
    let runner = NativeHarnessRunner::loopback_default();

    let request = NativeChatRequest::new(
        NativeProviderTarget::OllamaLocal {
            base_url,
            model: "qwen2.5-coder:7b".to_owned(),
        },
        vec![ChatMessage::user("hi")],
    );

    let reply = runner.complete(&request).expect("chunked round-trip");
    let _ = server.join().expect("server thread");
    assert_eq!(reply.content, "chunked hello");
    assert_eq!(
        reply.usage,
        NormalizedTokenUsage {
            prompt_tokens: Some(11),
            completion_tokens: Some(4),
            total_tokens: Some(15),
        }
    );
}

#[test]
fn oversized_content_length_response_rejected_fail_closed() {
    let oversized = MAX_RESPONSE_BYTES + 1;
    let raw_response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {oversized}\r\nConnection: close\r\n\r\n{{}}"
    )
    .into_bytes();

    let (base_url, server) = spawn_one_shot_server(raw_response);
    let runner = NativeHarnessRunner::loopback_default();
    let request = NativeChatRequest::new(
        NativeProviderTarget::BonsaiLocal {
            base_url,
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        },
        vec![ChatMessage::user("hello")],
    );

    let err = runner
        .complete(&request)
        .expect_err("oversized Content-Length must fail closed");
    let _ = server.join();
    assert_eq!(
        err,
        NativeHarnessError::ResponseTooLarge {
            limit: MAX_RESPONSE_BYTES
        }
    );
}

#[test]
fn oversized_streamed_eof_response_over_2_mib_rejected_fail_closed() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("local_addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut req_buf = [0u8; 4096];
        let _ = stream.read(&mut req_buf);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
        );
        let block = vec![b'a'; 64 * 1024];
        // Attempt to send 2 MiB + 128 KiB; client must abort once > 2 MiB.
        for _ in 0..34 {
            if stream.write_all(&block).is_err() {
                break;
            }
        }
    });

    let runner = NativeHarnessRunner::loopback_default();
    let request = NativeChatRequest::new(
        NativeProviderTarget::BonsaiLocal {
            base_url: format!("http://127.0.0.1:{}", addr.port()),
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        },
        vec![ChatMessage::user("hello")],
    );

    let err = runner
        .complete(&request)
        .expect_err("streamed body > 2 MiB must fail closed");
    let _ = handle.join();
    assert_eq!(
        err,
        NativeHarnessError::ResponseTooLarge {
            limit: MAX_RESPONSE_BYTES
        }
    );
}

#[test]
fn oversized_chunked_response_over_2_mib_rejected_fail_closed() {
    let oversized_chunk = MAX_RESPONSE_BYTES + 1;
    let raw_response = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{oversized_chunk:x}\r\n"
    )
    .into_bytes();

    let (base_url, server) = spawn_one_shot_server(raw_response);
    let runner = NativeHarnessRunner::loopback_default();
    let request = NativeChatRequest::new(
        NativeProviderTarget::BonsaiLocal {
            base_url,
            model: DEFAULT_BONSAI_MODEL.to_owned(),
        },
        vec![ChatMessage::user("hello")],
    );

    let err = runner
        .complete(&request)
        .expect_err("chunked body > 2 MiB must fail closed");
    let _ = server.join();
    assert_eq!(
        err,
        NativeHarnessError::ResponseTooLarge {
            limit: MAX_RESPONSE_BYTES
        }
    );
}

#[test]
fn loopback_transport_rejects_https_endpoint_and_ambiguous_framing() {
    let https_endpoint = NativeProviderTarget::OpenAiApiKey {
        base_url: "https://api.openai.com/v1".into(),
        model: "gpt-4.1-mini".into(),
        api_key_env: "OPENAI_API_KEY".into(),
    }
    .validate()
    .expect("valid https endpoint");

    let transport = LoopbackHttpTransport::default();
    let err = transport
        .post_chat_completions(&ChatTransportRequest {
            endpoint: https_endpoint,
            body_json: b"{}".to_vec(),
            authorization_bearer: None,
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        })
        .expect_err("loopback transport must reject https://");
    assert!(matches!(err, NativeHarnessError::UnsupportedTransport(_)));

    // Ambiguous Transfer-Encoding + Content-Length must fail closed.
    let ambiguous =
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
            .to_vec();
    let (base_url, server) = spawn_one_shot_server(ambiguous);
    let runner = NativeHarnessRunner::loopback_default();
    let err = runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url,
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect_err("ambiguous framing must fail closed");
    let _ = server.join();
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
}

#[test]
fn runner_passes_limits_to_transport_and_rejects_oversized_or_late_bodies_before_status() {
    struct FakeTransport {
        status: u16,
        body_len: usize,
        delay: Duration,
        seen: Mutex<Option<(usize, Instant)>>,
    }
    impl ChatTransport for FakeTransport {
        fn forbids_cross_origin_redirects(&self) -> bool {
            true
        }

        fn validates_resolved_peer_addresses(&self) -> bool {
            true
        }

        fn post_chat_completions(
            &self,
            request: &ChatTransportRequest,
        ) -> Result<ChatTransportResponse, NativeHarnessError> {
            *self.seen.lock().unwrap() = Some((request.max_response_bytes, request.deadline));
            std::thread::sleep(self.delay);
            // Non-compliant on purpose: ignores the byte limit and deadline.
            Ok(ChatTransportResponse {
                status: self.status,
                body: vec![b'x'; self.body_len],
            })
        }
    }
    let secrets = MapSecretProvider::new()
        .with_secret("OPENAI_API_KEY", "sk-fake-limit-test-123456789")
        .expect("secret");
    let chat = NativeChatRequest::new(
        NativeProviderTarget::OpenAiApiKey {
            base_url: "https://api.openai.com/v1".into(),
            model: "gpt-4.1-mini".into(),
            api_key_env: "OPENAI_API_KEY".into(),
        },
        vec![ChatMessage::user("hi")],
    );

    // Oversized bodies fail with ResponseTooLarge for success AND error statuses.
    for status in [200u16, 500] {
        let transport = Arc::new(FakeTransport {
            status,
            body_len: MAX_RESPONSE_BYTES + 1,
            delay: Duration::ZERO,
            seen: Mutex::new(None),
        });
        let before = Instant::now();
        let err = NativeHarnessRunner::new(transport.clone(), Arc::new(secrets.clone()))
            .complete(&chat)
            .expect_err("oversized body must fail closed");
        assert_eq!(
            err,
            NativeHarnessError::ResponseTooLarge {
                limit: MAX_RESPONSE_BYTES
            },
            "status {status}"
        );
        let (limit, deadline) = transport.seen.lock().unwrap().expect("transport called");
        assert_eq!(limit, MAX_RESPONSE_BYTES);
        assert!(deadline > before && deadline <= Instant::now() + DEFAULT_REQUEST_TIMEOUT);
    }

    // A within-limit error body still maps to an ordinary HTTP status error.
    let ok_size = Arc::new(FakeTransport {
        status: 500,
        body_len: 16,
        delay: Duration::ZERO,
        seen: Mutex::new(None),
    });
    let err = NativeHarnessRunner::new(ok_size, Arc::new(secrets.clone()))
        .complete(&chat)
        .expect_err("500 must error");
    assert!(matches!(
        err,
        NativeHarnessError::HttpStatus { status: 500, .. }
    ));

    // A response returned after the deadline fails closed for success AND error statuses.
    for status in [200u16, 500] {
        let late = Arc::new(FakeTransport {
            status,
            body_len: 16,
            delay: Duration::from_millis(30),
            seen: Mutex::new(None),
        });
        let err = NativeHarnessRunner::new(late, Arc::new(secrets.clone()))
            .with_request_timeout(Duration::from_millis(1))
            .complete(&chat)
            .expect_err("late response must fail closed");
        assert!(
            matches!(err, NativeHarnessError::TransportIo(ref m) if m.contains("deadline")),
            "status {status}: {err:?}"
        );
    }

    // The loopback transport honors a tighter per-request byte limit while reading.
    let raw_response =
        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 64\r\nConnection: close\r\n\r\n"
            .iter()
            .copied()
            .chain(std::iter::repeat_n(b'e', 64))
            .collect::<Vec<u8>>();
    let (base_url, server) = spawn_one_shot_server(raw_response);
    let endpoint = NativeProviderTarget::BonsaiLocal {
        base_url,
        model: DEFAULT_BONSAI_MODEL.to_owned(),
    }
    .validate()
    .expect("valid loopback endpoint");
    let err = LoopbackHttpTransport::default()
        .post_chat_completions(&ChatTransportRequest {
            max_response_bytes: 8,
            ..ChatTransportRequest::new(endpoint, b"{}".to_vec(), None)
        })
        .expect_err("loopback must enforce request byte limit on error bodies");
    let _ = server.join();
    assert_eq!(err, NativeHarnessError::ResponseTooLarge { limit: 8 });
}

#[test]
fn chunked_framing_budgets_and_final_crlf_enforced() {
    // 1. Oversized chunk-size line arriving in a single read is rejected.
    let long_ext = "a".repeat(MAX_CHUNK_SIZE_LINE_BYTES + 16);
    let oversize_size_line = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;{long_ext}\r\nx\r\n0\r\n\r\n"
    )
    .into_bytes();
    let mut s = MemoryStream::new(oversize_size_line);
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("oversized chunk-size line must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 2. Oversized chunk trailers (> MAX_CHUNK_TRAILER_BYTES) rejected even when buffered.
    let mut oversize_trailers =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_vec();
    let trailer_line = format!("X-Pad: {}\r\n", "v".repeat(1000));
    for _ in 0..40 {
        oversize_trailers.extend_from_slice(trailer_line.as_bytes());
    }
    oversize_trailers.extend_from_slice(b"\r\n");
    let mut s = MemoryStream::new(oversize_trailers);
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("oversized trailers must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 3. Cumulative wire-byte budget rejected even when decoded body stays tiny.
    let mut wire_flood = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    let ext_chunk = format!("1;{}\r\na\r\n", "e".repeat(900));
    // 80 * ~908 bytes > 64 KiB wire overhead while decoded body is only 80 bytes.
    for _ in 0..80 {
        wire_flood.extend_from_slice(ext_chunk.as_bytes());
    }
    wire_flood.extend_from_slice(b"0\r\n\r\n");
    let mut s = MemoryStream::new(wire_flood);
    let err = read_http_response(&mut s, 1024, Instant::now() + Duration::from_secs(5), None)
        .expect_err("cumulative wire-byte budget must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 4. Premature EOF right after `0\r\n` (missing final terminating CRLF) rejected.
    let missing_final_crlf =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n".to_vec();
    let mut s = MemoryStream::new(missing_final_crlf);
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("premature EOF after 0\\r\\n must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 5. Premature EOF after a trailer line (missing final blank line) rejected.
    let missing_blank_after_trailer =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX-End: 1\r\n"
            .to_vec();
    let mut s = MemoryStream::new(missing_blank_after_trailer);
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("premature EOF after trailer without blank line must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 6. Valid chunked response with trailers and final terminating CRLF succeeds.
    let valid_with_trailers =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\nX-End: 1\r\n\r\n"
            .to_vec();
    let mut s = MemoryStream::new(valid_with_trailers);
    let resp = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect("valid chunked trailers with terminating CRLF");
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body, b"{}");

    // 7. Exact MAX_CHUNK_SIZE_LINE_BYTES chunk-size line with `\r` and `\n` split across
    //    two separate socket reads must succeed.
    let ext_len = MAX_CHUNK_SIZE_LINE_BYTES - 2; // "2;" + ext_len == 1024
    let exact_size_line_with_cr = format!("2;{}\r", "e".repeat(ext_len)).into_bytes();
    assert_eq!(exact_size_line_with_cr.len(), MAX_CHUNK_SIZE_LINE_BYTES + 1);
    let mut split_stream = SegmentedStream::new(vec![
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
        exact_size_line_with_cr,
        b"\n{}\r\n0\r\n\r\n".to_vec(),
    ]);
    let split_resp = read_http_response(
        &mut split_stream,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect("exact-cap chunk-size line with split CR/LF must succeed");
    assert_eq!(split_resp.status, 200);
    assert_eq!(split_resp.body, b"{}");

    // 8. Over-cap chunk-size line (MAX_CHUNK_SIZE_LINE_BYTES + 1) even with split CR/LF
    //    must still be rejected.
    let over_size_line_with_cr = format!("2;{}\r", "e".repeat(ext_len + 1)).into_bytes();
    assert_eq!(over_size_line_with_cr.len(), MAX_CHUNK_SIZE_LINE_BYTES + 2);
    let mut over_split_stream = SegmentedStream::new(vec![
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(),
        over_size_line_with_cr,
        b"\n{}\r\n0\r\n\r\n".to_vec(),
    ]);
    let over_err = read_http_response(
        &mut over_split_stream,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("over-cap chunk-size line with split CR/LF must fail");
    assert!(matches!(over_err, NativeHarnessError::ProtocolError(_)));
}

#[test]
fn absolute_phase_deadlines_enforced_for_connect_write_and_read() {
    // Generous deadline budget relative to per-op delay so CI scheduler jitter
    // (even >200ms on loaded macOS runners) still records >= 2 shrinking timeout
    // updates before failing closed on the absolute deadline.
    const PHASE_DEADLINE_BUDGET: Duration = Duration::from_millis(300);
    const PHASE_STEP_DELAY: Duration = Duration::from_millis(10);
    const WRITE_STEP_CHUNK_BYTES: usize = 1;
    const WRITE_STEP_PAYLOAD_LEN: usize = 64;
    const READ_STEP_CHUNK_BYTES: usize = 4;
    const READ_STEP_BODY_LEN: usize = 256;
    const POST_SYSCALL_DEADLINE: Duration = Duration::from_millis(25);
    const POST_SYSCALL_DELAY: Duration = Duration::from_millis(60);

    // 1. Connect phase with zero timeout fails closed immediately.
    let zero_connect_transport = LoopbackHttpTransport::new(LoopbackHttpConfig {
        connect_timeout: Duration::ZERO,
        ..LoopbackHttpConfig::default()
    });
    let endpoint = NativeProviderTarget::BonsaiLocal {
        base_url: "http://127.0.0.1:8080".into(),
        model: DEFAULT_BONSAI_MODEL.to_owned(),
    }
    .validate()
    .expect("valid loopback");
    let err = zero_connect_transport
        .post_chat_completions(&ChatTransportRequest {
            endpoint,
            body_json: b"{}".to_vec(),
            authorization_bearer: None,
            extra_headers: Vec::new(),
            max_response_bytes: MAX_RESPONSE_BYTES,
            deadline: Instant::now() + DEFAULT_REQUEST_TIMEOUT,
        })
        .expect_err("zero connect timeout must fail immediately");
    assert!(
        matches!(err, NativeHarnessError::TransportIo(ref m) if m.contains("connect deadline"))
    );

    // 2. Write phase enforces one absolute deadline and shrinks timeout per syscall.
    let mut slow_writer = MemoryStream::new(Vec::new());
    slow_writer.per_op_delay = PHASE_STEP_DELAY;
    slow_writer.max_chunk = WRITE_STEP_CHUNK_BYTES;
    let write_payload = [b'w'; WRITE_STEP_PAYLOAD_LEN];
    let write_err = write_all_with_deadline(
        &mut slow_writer,
        &write_payload,
        Instant::now() + PHASE_DEADLINE_BUDGET,
        None,
    )
    .expect_err("slow write exceeding absolute deadline must fail");
    assert!(
        matches!(write_err, NativeHarnessError::TransportIo(ref m) if m.contains("write deadline"))
    );
    assert!(
        slow_writer.write_timeouts.len() >= 2,
        "expected multiple timeout updates: {:?}",
        slow_writer.write_timeouts
    );
    assert!(
        slow_writer.write_timeouts.last().unwrap()
            < slow_writer.write_timeouts.first().unwrap(),
        "write timeout must shrink toward absolute deadline: {:?}",
        slow_writer.write_timeouts
    );

    // 3. Read phase enforces one absolute deadline and shrinks timeout per syscall.
    let mut payload = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {READ_STEP_BODY_LEN}\r\n\r\n"
    )
    .into_bytes();
    payload.extend(std::iter::repeat_n(b'r', READ_STEP_BODY_LEN));
    let mut slow_reader = MemoryStream::new(payload);
    slow_reader.per_op_delay = PHASE_STEP_DELAY;
    slow_reader.max_chunk = READ_STEP_CHUNK_BYTES;
    let read_err = read_http_response(
        &mut slow_reader,
        MAX_RESPONSE_BYTES,
        Instant::now() + PHASE_DEADLINE_BUDGET,
        None,
    )
    .expect_err("slow read exceeding absolute deadline must fail");
    assert!(
        matches!(read_err, NativeHarnessError::TransportIo(ref m) if m.contains("read deadline"))
    );
    assert!(
        slow_reader.read_timeouts.len() >= 2,
        "expected multiple read timeout updates: {:?}",
        slow_reader.read_timeouts
    );
    assert!(
        slow_reader.read_timeouts.last().unwrap() < slow_reader.read_timeouts.first().unwrap(),
        "read timeout must shrink toward absolute deadline: {:?}",
        slow_reader.read_timeouts
    );

    // 4. Post-syscall deadline checks reject calls that finish after the phase deadline.
    // 4a. connect_timeout completes after connect_deadline.
    let connect_post_err = connect_candidates_with_deadline(
        &[SocketAddr::from((Ipv4Addr::LOCALHOST, 8080))],
        Instant::now() + POST_SYSCALL_DEADLINE,
        "127.0.0.1:8080",
        None,
        |_addr, _remaining| {
            thread::sleep(POST_SYSCALL_DELAY);
            Ok(())
        },
    )
    .expect_err("connect finishing after deadline must fail");
    assert!(matches!(
        connect_post_err,
        NativeHarnessError::TransportIo(ref m) if m.contains("connect deadline")
    ));

    // 4b. flush completes after write_deadline.
    let mut slow_flush = MemoryStream::new(Vec::new());
    slow_flush.flush_delay = POST_SYSCALL_DELAY;
    let flush_post_err = write_all_with_deadline(
        &mut slow_flush,
        b"ok",
        Instant::now() + POST_SYSCALL_DEADLINE,
        None,
    )
    .expect_err("flush finishing after deadline must fail");
    assert!(matches!(
        flush_post_err,
        NativeHarnessError::TransportIo(ref m) if m.contains("write deadline")
    ));

    // 4c. single-shot read completes after read_deadline.
    let single_shot_payload = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}".to_vec();
    let mut slow_single_read = MemoryStream::new(single_shot_payload);
    slow_single_read.per_op_delay = POST_SYSCALL_DELAY;
    let read_post_err = read_http_response(
        &mut slow_single_read,
        MAX_RESPONSE_BYTES,
        Instant::now() + POST_SYSCALL_DEADLINE,
        None,
    )
    .expect_err("single-shot read finishing after deadline must fail");
    assert!(matches!(
        read_post_err,
        NativeHarnessError::TransportIo(ref m) if m.contains("read deadline")
    ));
}

#[test]
fn informational_1xx_responses_and_combined_transfer_encoding_handled() {
    // 1. Bounded 1xx informational responses (<= 4) are consumed before final 200 response.
    let body = serde_json::json!({
        "model": "bonsai-2.5-27b",
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": "after 1xx" },
            "finish_reason": "stop"
        }]
    })
    .to_string();
    let raw_with_1xx = format!(
        "HTTP/1.1 100 Continue\r\n\r\n\
         HTTP/1.1 103 Early Hints\r\nLink: </hint>; rel=preload\r\n\r\n\
         HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .into_bytes();
    let (base_url, server) = spawn_one_shot_server(raw_with_1xx);
    let runner = NativeHarnessRunner::loopback_default();
    let reply = runner
        .complete(&NativeChatRequest::new(
            NativeProviderTarget::BonsaiLocal {
                base_url,
                model: DEFAULT_BONSAI_MODEL.to_owned(),
            },
            vec![ChatMessage::user("hi")],
        ))
        .expect("bounded 1xx responses should succeed");
    let _ = server.join();
    assert_eq!(reply.content, "after 1xx");

    // 2. More than MAX_INFORMATIONAL_RESPONSES (4) 1xx blocks fails closed.
    let mut too_many_1xx = Vec::new();
    for _ in 0..=MAX_INFORMATIONAL_RESPONSES {
        too_many_1xx.extend_from_slice(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    too_many_1xx.extend_from_slice(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
    let mut s = MemoryStream::new(too_many_1xx);
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("excessive 1xx responses must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 3. HTTP 101 Switching Protocols fails closed.
    let mut s = MemoryStream::new(b"HTTP/1.1 101 Switching Protocols\r\n\r\n".to_vec());
    let err = read_http_response(
        &mut s,
        MAX_RESPONSE_BYTES,
        Instant::now() + Duration::from_secs(5),
        None,
    )
    .expect_err("HTTP 101 must fail");
    assert!(matches!(err, NativeHarnessError::ProtocolError(_)));

    // 4. Duplicate and combined Transfer-Encoding headers are rejected fail-closed.
    for bad_headers in [
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: chunked"
            .as_slice(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, chunked".as_slice(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked".as_slice(),
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: \r\nTransfer-Encoding: chunked".as_slice(),
    ] {
        let err = parse_response_headers(bad_headers, MAX_RESPONSE_BYTES)
            .expect_err("duplicate or unsupported Transfer-Encoding must fail");
        assert!(matches!(err, NativeHarnessError::ProtocolError(_)));
    }
}
