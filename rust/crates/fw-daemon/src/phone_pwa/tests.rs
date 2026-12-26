    use super::*;
    use crate::storage::tests::{RedirectFixture, RedirectGuard, temp_root};

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn bearer() -> BearerToken {
        BearerToken::new(TOKEN).unwrap()
    }

    fn auth_header() -> String {
        format!("Authorization: Bearer {TOKEN}\r\n")
    }

    fn get_req(path: &str, host: &str, extra: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{extra}\r\n").into_bytes()
    }

    fn post_req(path: &str, host: &str, extra: &str, body: &[u8]) -> Vec<u8> {
        let mut raw = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\n{extra}\r\n",
            body.len()
        )
        .into_bytes();
        raw.extend_from_slice(body);
        raw
    }

    fn json_body(r: &Response) -> Value {
        serde_json::from_slice(&r.body).unwrap()
    }

    #[test]
    fn validate_remote_bind_enforces_loopback_and_pinned_tailscale_cgnat_policy() {
        let pinned = IpAddr::V4(Ipv4Addr::new(100, 100, 100, 100));
        let other_cgnat = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1));

        // Loopback is always allowed regardless of remote_phone_enabled or pinned IP.
        for enabled in [false, true] {
            for allowed in [None, Some(pinned)] {
                assert_eq!(
                    validate_remote_bind(IpAddr::V4(Ipv4Addr::LOCALHOST), enabled, allowed),
                    Ok(())
                );
                assert_eq!(
                    validate_remote_bind(IpAddr::V6(Ipv6Addr::LOCALHOST), enabled, allowed),
                    Ok(())
                );
            }
        }

        // Tailscale CGNAT (100.64.0.0/10) requires BOTH remote_phone_enabled == true AND
        // an exact operator-pinned allowed_remote_bind_ip match.
        for ip in [
            Ipv4Addr::new(100, 64, 0, 0),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 100, 100, 100),
            Ipv4Addr::new(100, 127, 255, 255),
        ] {
            let ip = IpAddr::V4(ip);
            assert_eq!(
                validate_remote_bind(ip, false, None),
                Err(BindError::RemoteModeDisabled),
                "{ip}"
            );
            assert_eq!(
                validate_remote_bind(ip, false, Some(ip)),
                Err(BindError::RemoteModeDisabled),
                "{ip}"
            );
            assert_eq!(
                validate_remote_bind(ip, true, None),
                Err(BindError::RemoteBindIpNotPinned),
                "{ip}"
            );
            assert_eq!(validate_remote_bind(ip, true, Some(ip)), Ok(()), "{ip}");
        }

        // A different CGNAT address (e.g. ISP CGNAT interface) is rejected when another IP is pinned.
        assert_eq!(
            validate_remote_bind(other_cgnat, true, Some(pinned)),
            Err(BindError::RemoteBindIpMismatch)
        );
        assert_eq!(
            validate_remote_bind(pinned, true, Some(other_cgnat)),
            Err(BindError::RemoteBindIpMismatch)
        );

        // Wildcard addresses are ALWAYS refused, even when remote mode is enabled and pinned.
        for enabled in [false, true] {
            assert_eq!(
                validate_remote_bind(
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    enabled,
                    Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
                ),
                Err(BindError::WildcardNotAllowed)
            );
            assert_eq!(
                validate_remote_bind(
                    IpAddr::V6(Ipv6Addr::UNSPECIFIED),
                    enabled,
                    Some(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
                ),
                Err(BindError::WildcardNotAllowed)
            );
        }

        // Public, LAN, link-local, CGNAT edge, non-127.0.0.1 loopback, and IPv4-mapped IPv6
        // addresses fail closed in both modes, even if passed as allowed_remote_bind_ip.
        let rejected: [IpAddr; 12] = [
            IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(100, 128, 0, 0)),
            IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2)),
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)),
            IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
            IpAddr::V4(Ipv4Addr::new(169, 254, 1, 1)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            "2001:db8::1".parse().unwrap(),
            "::ffff:127.0.0.1".parse().unwrap(),
            "::ffff:100.64.0.1".parse().unwrap(),
        ];
        for ip in rejected {
            for enabled in [false, true] {
                assert_eq!(
                    validate_remote_bind(ip, enabled, Some(ip)),
                    Err(BindError::AddressNotAllowed),
                    "{ip} enabled={enabled}"
                );
            }
        }
    }

    #[test]
    fn validate_peer_ip_allows_loopback_and_remote_cgnat_only() {
        for remote in [false, true] {
            assert_eq!(
                validate_peer_ip(IpAddr::V4(Ipv4Addr::LOCALHOST), remote),
                Ok(())
            );
            assert_eq!(
                validate_peer_ip(IpAddr::V6(Ipv6Addr::LOCALHOST), remote),
                Ok(())
            );
        }

        let phone_ts = IpAddr::V4(Ipv4Addr::new(100, 64, 9, 42));
        assert_eq!(
            validate_peer_ip(phone_ts, false),
            Err(BindError::RemoteModeDisabled)
        );
        assert_eq!(validate_peer_ip(phone_ts, true), Ok(()));

        for disallowed in [
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50)),
            IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9)),
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            IpAddr::V4(Ipv4Addr::new(100, 63, 255, 255)),
            IpAddr::V4(Ipv4Addr::new(100, 128, 0, 1)),
            "::ffff:100.64.0.5".parse().unwrap(),
        ] {
            for remote in [false, true] {
                assert_eq!(
                    validate_peer_ip(disallowed, remote),
                    Err(BindError::AddressNotAllowed),
                    "{disallowed} remote={remote}"
                );
            }
        }
    }

    #[test]
    fn manifest_schema_is_phone_first_standalone_and_has_zero_private_paths() {
        let dir = temp_root("fw-pwa-manifest");
        let store = AttachmentStore::new(&dir, 4096).unwrap();

        let resp = route_request(
            &get_req(MANIFEST_PATH, "127.0.0.1:7777", &auth_header()),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(resp.status, 200);
        assert_eq!(
            resp.header("content-type"),
            Some("application/manifest+json; charset=utf-8")
        );
        assert_eq!(resp.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(resp.header("cache-control"), Some("no-store"));

        let v = json_body(&resp);
        assert_eq!(v["name"], "Fleet Watch");
        assert_eq!(v["short_name"], "Fleet Watch");
        assert_eq!(v["display"], "standalone");
        assert_eq!(v["theme_color"], "#07080A");
        assert_eq!(v["background_color"], "#07080A");
        assert_eq!(v["start_url"], "/app/");
        assert_eq!(v["scope"], "/app/");
        assert_eq!(v["id"], "/app/");

        let icons = v["icons"].as_array().unwrap();
        assert!(!icons.is_empty());
        for icon in icons {
            let src = icon["src"].as_str().unwrap();
            assert!(src.starts_with("/app/"), "{src}");
        }

        // Verify zero private filesystem paths, hostnames, IPs, or secrets appear anywhere.
        let text = String::from_utf8(resp.body.clone()).unwrap();
        for forbidden in [
            "C:",
            "c:",
            "\\",
            "/Users/",
            "/home/",
            "~",
            "file://",
            "127.0.0.1",
            "100.",
            ".ts.net",
            "local-api.json",
            TOKEN,
        ] {
            assert!(
                !text.contains(forbidden),
                "manifest leaked forbidden substring {forbidden:?}: {text}"
            );
        }

        // HEAD keeps Content-Length and drops body.
        let head = route_request(
            format!(
                "HEAD {MANIFEST_PATH} HTTP/1.1\r\nHost: 127.0.0.1\r\n{}\r\n",
                auth_header()
            )
            .as_bytes(),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(head.status, 200);
        assert!(head.body.is_empty());
        assert_eq!(head.header("content-length"), resp.header("content-length"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_wrong_auth_is_rejected_on_every_phone_pwa_route() {
        let dir = temp_root("fw-pwa-auth");
        let store = AttachmentStore::new(&dir, 4096).unwrap();
        let receipt = store.store(Some("valid_doc"), b"secret-bytes").unwrap();

        let requests = [
            get_req(MANIFEST_PATH, "127.0.0.1", ""),
            get_req(
                MANIFEST_PATH,
                "127.0.0.1",
                "Authorization: Bearer wrong\r\n",
            ),
            get_req(&receipt.download_path, "127.0.0.1", ""),
            get_req(
                &receipt.download_path,
                "127.0.0.1",
                &format!("Authorization: Basic {TOKEN}\r\n"),
            ),
            get_req("/v1/attachments/../../etc/passwd", "127.0.0.1", ""),
            post_req(ATTACHMENTS_PATH, "127.0.0.1", "", b"payload"),
            post_req(
                ATTACHMENTS_PATH,
                "127.0.0.1",
                "Authorization: Bearer badtoken\r\n",
                b"payload",
            ),
        ];

        for raw in requests {
            let r = route_request(&raw, PhonePwaConfig::default(), &store, &bearer());
            assert_eq!(r.status, 401, "{}", String::from_utf8_lossy(&raw));
            assert_eq!(r.header("www-authenticate"), Some("Bearer"));
            assert_eq!(r.header("cache-control"), Some("no-store"));
            assert_eq!(
                json_body(&r),
                json!({"schema_version": 1, "error": {"code": "unauthorized"}})
            );
            let wire = String::from_utf8_lossy(&r.to_bytes()).into_owned();
            assert!(!wire.contains(TOKEN) && !wire.contains("secret-bytes"));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_upload_and_download_round_trip_with_sha256_and_security_headers() {
        let dir = temp_root("fw-pwa-roundtrip");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        let payload = b"fleet-watch phone attachment bytes\n";
        let expected_sha = hex::encode(Sha256::digest(payload));

        // Upload without explicit ID -> auto-generated ID + 201 receipt.
        let post = route_request(
            &post_req(ATTACHMENTS_PATH, "127.0.0.1", &auth_header(), payload),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(post.status, 201);
        assert!(post.to_bytes().starts_with(b"HTTP/1.1 201 Created\r\n"));
        assert_eq!(post.header("x-content-type-options"), Some("nosniff"));
        let body = json_body(&post);
        let id = body["attachment"]["id"].as_str().unwrap().to_owned();
        assert!(AttachmentStore::validate_id(&id).is_ok());
        assert_eq!(body["attachment"]["size_bytes"], payload.len());
        assert_eq!(body["attachment"]["sha256"], expected_sha);
        assert_eq!(
            body["attachment"]["download_path"],
            format!("/v1/attachments/{id}")
        );
        assert_eq!(
            post.header("location"),
            Some(format!("/v1/attachments/{id}").as_str())
        );

        // Download verifies exact bytes, Content-Disposition: attachment, nosniff, and SHA256.
        let get = route_request(
            &get_req(
                &format!("/v1/attachments/{id}"),
                "127.0.0.1",
                &auth_header(),
            ),
            PhonePwaConfig::default(),
            &store,
            &bearer(),
        );
        assert_eq!(get.status, 200);
        assert_eq!(get.body, payload);
        assert_eq!(get.header("content-type"), Some("application/octet-stream"));
        assert_eq!(
            get.header("content-disposition"),
            Some(format!("attachment; filename=\"{id}\"").as_str())
        );
        assert_eq!(get.header("x-content-type-options"), Some("nosniff"));
        assert_eq!(get.header("cache-control"), Some("no-store"));
        assert_eq!(
            get.header("x-attachment-sha256"),
            Some(expected_sha.as_str())
        );

        // Explicit valid ID succeeds once and refuses duplicate overwrite with 409.
        let named = post_req(
            ATTACHMENTS_PATH,
            "127.0.0.1",
            &format!("{}X-Attachment-Id: Report_2026-12\r\n", auth_header()),
            b"ok",
        );
        assert_eq!(
            route_request(&named, PhonePwaConfig::default(), &store, &bearer()).status,
            201
        );
        assert_eq!(
            route_request(&named, PhonePwaConfig::default(), &store, &bearer()).status,
            409
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attachment_download_uses_image_bytes_instead_of_the_name() {
        let dir = temp_root("fw-pwa-image-download");
        let store = AttachmentStore::new(&dir, 1024).unwrap();
        for (id, bytes, mime) in [
            ("image_png", b"ordinary text".as_slice(), "application/octet-stream"),
            ("report", b"GIF89a", "image/gif"),
        ] {
            store.store(Some(id), bytes).unwrap();
            let response = route_request(
                &get_req(&format!("{ATTACHMENTS_PREFIX}{id}"), "127.0.0.1", &auth_header()),
                PhonePwaConfig::default(),
                &store,
                &bearer(),
            );
            assert_eq!(response.status, 200);
            assert_eq!(response.header("content-type"), Some(mime));
            assert_eq!(response.header("x-content-type-options"), Some("nosniff"));
            assert!(response.header("content-disposition").unwrap().starts_with("attachment;"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

include!("attachments_tests.rs");

include!("methods_tests.rs");
