use super::super::transport::HEADER_END;
use super::*;
use std::net::{Ipv4Addr, TcpListener};
use std::thread;

#[test]
fn delimiters_match_windows_at_every_read_boundary() {
    let data = "é\r\n\r\n\r\n🙂".as_bytes();
    for delimiter in [HEADER_END, b"\r\n"] {
        let finder = memchr::memmem::Finder::new(delimiter);
        for end in 0..=data.len() {
            for start in 0..=end {
                let buf = &data[start..end];
                assert_eq!(
                    finder.find(buf),
                    buf.windows(delimiter.len()).position(|w| w == delimiter)
                );
            }
        }
    }
}

#[test]
fn loopback_transport_round_trips_against_local_tcp_listener() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();

    let server = thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let req = std::str::from_utf8(&buf[..n]).unwrap();
            let body = if req.starts_with("GET /v1/models ") {
                r#"{"data":[{"id":"qwen3-8b","context_window":32768}]}"#
            } else {
                r#"{"choices":[{"message":{"role":"assistant","content":"OK"}}],"usage":{"prompt_tokens":8,"completion_tokens":4}}"#
            };
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.flush().unwrap();
        }
    });

    let dir = temp_root("fw-provider-ingest-loopback");
    let store = CustomProviderStore::new(&dir);
    store
        .upsert(
            UpsertCustomProviderRequest {
                id: "ollama-local".into(),
                display_name: "Local Ollama".into(),
                kind: CustomProviderKind::Ollama,
                base_url: format!("http://127.0.0.1:{}", addr.port()),
                api_key_env: None,
                default_model: None,
                ingested_models: None,
            },
            fixed_now(),
        )
        .unwrap();

    let report = ingest_provider_models(
        &store,
        ProviderIngestRequest {
            provider_id: "ollama-local".into(),
            sample_models: Some(SampleModelsSpec::Limit(3)),
            model_ids: None,
            run_speed_probe: true,
        },
        &LoopbackIngestTransport,
        &MapSecretLookup::default(),
        fixed_now(),
    )
    .unwrap();

    server.join().unwrap();
    assert_eq!(report.ingested_count, 1);
    let profile = &report.ingested_models[0];
    let registered = store.registry.list().unwrap();
    assert_eq!(registered.len(), 1);
    assert_eq!(
        registered[0].efficiency_profile.output_to_input_ratio,
        Some(0.5)
    );
    assert_eq!(registered[0].efficiency_profile.ttft_ms_p50, None);
    assert_eq!(registered[0].family, "qwen");
    assert_eq!(profile.id, "qwen3-8b");
    assert!(profile.speed_probed);
    assert!(profile.ttft_ms.is_some());
    assert!(profile.tokens_per_sec.is_some());
    assert!(profile.supports_tools);
    assert!(profile.supports_json_mode);
    assert!(profile.supports_thinking);
    assert_eq!(profile.context_window, Some(32768));

    let _ = fs::remove_dir_all(&dir);
}
