#[test]
fn resource_telemetry_serves_native_daemon_samples_over_loopback() {
    const PATH: &str = "/v1/telemetry/resources";
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_unauthorized(&send(&get(PATH, &header)), "no configured bearer");
    assert_unauthorized(&send_auth(&get(PATH, "")), "no authorization header");

    let server = LoopbackServer::bind(0, Some(bearer()))
        .unwrap()
        .with_resource_telemetry()
        .with_live_services(crate::live_routes::LiveServices::new());
    let status = status();
    let providers = providers();
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let fetch = |path: &str| {
        let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        socket.write_all(&get(path, &header)).unwrap();
        assert!(server.serve_one(&snap).unwrap());
        let mut wire = String::new();
        socket.read_to_string(&mut wire).unwrap();
        let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200 OK"));
        assert!(headers.contains("Cache-Control: no-store"));
        serde_json::from_str::<Value>(payload).unwrap()
    };
    loop {
        let payload = fetch(PATH);
        if let Some(sample) = payload["samples"].as_array().unwrap().first() {
            assert_eq!(sample["pid"], std::process::id());
            assert!(sample["sampled_at_ms"].as_u64().unwrap() > 0);
            assert!(sample["start_time_ms"].as_u64().unwrap() > 0);
            assert!(sample["resident_bytes"].as_u64().unwrap() > 0);
            assert!(sample["cpu_percent"].as_f64().unwrap() >= 0.0);
            let latest = fetch(&format!("{PATH}?view=latest"));
            assert_eq!(latest["schema_version"], payload["schema_version"]);
            assert_eq!(latest["sample"]["pid"], std::process::id());
            assert!(latest["age_ms"].is_u64());
            assert!(latest.get("samples").is_none());
            assert!(payload["sensors"]["disk"]["state"].is_string());
            let live = fetch("/v1/live");
            assert_eq!(live["wave_inhibit"], false);
            assert!(live["sensor_envelopes"]["ram"]["state"].is_string());
            assert!(live["sensor_envelopes"]["disk"]["state"].is_string());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "sampler never published a daemon reading"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
