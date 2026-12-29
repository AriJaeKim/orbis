
use super::*;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};

fn spawn_stub_daemon(status_line: &'static str, body: String) -> SocketAddr {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut req_buf = Vec::new();
            let mut chunk = [0u8; 1024];
            while let Ok(n) = stream.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                req_buf.extend_from_slice(&chunk[..n]);
                if let Some(hdr_end) = req_buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                {
                    let hdr_str = std::str::from_utf8(&req_buf[..hdr_end]).unwrap_or("");
                    let cl = hdr_str
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    if req_buf.len() >= hdr_end + cl {
                        break;
                    }
                }
            }
            let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
        }
    });
    addr
}

#[test]
fn descriptor_and_arg_validation() {
    let desc = descriptor();
    assert_eq!(desc["name"], TOOL_NAME);
    assert_eq!(desc["annotations"]["readOnlyHint"], false);
    assert_eq!(desc["annotations"]["destructiveHint"], false);
    assert_eq!(desc["inputSchema"]["additionalProperties"], false);

    // Missing label
    assert!(parse_args(&Map::new()).is_err());

    // Unknown argument
    let mut unknown = Map::new();
    unknown.insert("label".into(), json!("Token"));
    unknown.insert("extra".into(), json!(true));
    assert!(parse_args(&unknown).is_err());

    // Bad delivery
    let mut bad_del = Map::new();
    bad_del.insert("label".into(), json!("Token"));
    bad_del.insert("delivery".into(), json!("env"));
    assert!(parse_args(&bad_del).is_err());

    // Bad timeout
    let mut bad_to = Map::new();
    bad_to.insert("label".into(), json!("Token"));
    bad_to.insert("timeout_secs".into(), json!(0));
    assert!(parse_args(&bad_to).is_err());

    // Valid minimal args
    let mut ok_map = Map::new();
    ok_map.insert("label".into(), json!("Sudo password"));
    let parsed = parse_args(&ok_map).unwrap();
    assert_eq!(parsed.label, "Sudo password");
    assert_eq!(parsed.delivery, DeliveryMode::File);
    assert_eq!(parsed.timeout_secs, DEFAULT_TIMEOUT_SECS);
    assert!(parsed.wait);
}

#[test]
fn loopback_roundtrip_handles_file_token_cancelled_and_non_loopback() {
    // Non-loopback rejected fail-closed
    let bad_ep = LocalApiEndpoint {
        addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 8080),
        token: "a".repeat(40),
    };
    let args = RequestSecretArgs {
        label: "API key".into(),
        hint: None,
        delivery: DeliveryMode::File,
        timeout_secs: 30,
        wait: true,
    };
    let rejected = execute_request_secret(&bad_ep, &args, Duration::from_secs(2));
    assert!(rejected.is_error);
    assert_eq!(rejected.payload["reason"], "non_loopback_endpoint");

    // File delivery fulfilled
    let file_path = std::env::temp_dir().join("fw-secret-test.tmp");
    let addr_file = spawn_stub_daemon(
        "200 OK",
        json!({
            "schema_version": 1,
            "ok": true,
            "status": "fulfilled",
            "request_id": "sec_0123456789abcdef0123456789abcdef",
            "delivery": "file",
            "file_path": file_path.to_str().unwrap()
        })
        .to_string(),
    );
    let ep_file = LocalApiEndpoint {
        addr: addr_file,
        token: "b".repeat(40),
    };
    let out_file = execute_request_secret(&ep_file, &args, Duration::from_secs(2));
    assert!(!out_file.is_error);
    assert_eq!(out_file.payload["status"], "fulfilled");
    assert_eq!(out_file.payload["file_path"], file_path.to_str().unwrap());

    // Cancelled status
    let addr_cancel = spawn_stub_daemon(
        "200 OK",
        json!({
            "schema_version": 1,
            "ok": false,
            "status": "cancelled",
            "request_id": "sec_0123456789abcdef0123456789abcdef"
        })
        .to_string(),
    );
    let ep_cancel = LocalApiEndpoint {
        addr: addr_cancel,
        token: "c".repeat(40),
    };
    let out_cancel = execute_request_secret(&ep_cancel, &args, Duration::from_secs(2));
    assert!(out_cancel.is_error);
    assert_eq!(out_cancel.payload["status"], "cancelled");
}

#[test]
fn rejects_polling_and_never_forwards_unexpected_secret_material() {
    let args = json!({"label":"Password", "wait":false});
    assert!(parse_args(args.as_object().unwrap()).is_err());
    let args = json!({"label":"Password", "delivery":"token"});
    assert!(parse_args(args.as_object().unwrap()).is_err());
    let args = parse_args(json!({"label":"PIN"}).as_object().unwrap()).unwrap();
    for mut reply in [
        json!({"status":"fulfilled", "delivery":"token", "value":"value-canary"}),
        json!({"status":"pending", "claim":"claim-canary"}),
        json!({"status":"fulfilled", "delivery":"file", "file_path":"path-canary", "value":"value-canary"}),
        json!({"status":"fulfilled", "delivery":"file", "file_path":"path-canary", "claim":"claim-canary"}),
        json!({"status":"fulfilled", "file_path":"path-canary"}),
    ] {
        reply["ok"] = json!(true);
        reply["schema_version"] = json!(1);
        reply["request_id"] = json!("sec_0123456789abcdef0123456789abcdef");
        let endpoint = LocalApiEndpoint {
            addr: spawn_stub_daemon("200 OK", reply.to_string()),
            token: "credential-canary".repeat(3),
        };
        let out = execute_request_secret(&endpoint, &args, Duration::from_secs(2));
        assert!(out.is_error);
        assert_eq!(out.payload["reason"], "invalid_daemon_response");
        assert!(!out.payload.to_string().contains("canary"));
    }
}
