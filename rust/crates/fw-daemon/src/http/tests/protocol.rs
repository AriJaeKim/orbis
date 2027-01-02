#[test]
fn diagnostics_binaries_requires_authentication_and_is_read_only() {
    let path = "/v1/diagnostics/binaries";
    let header = auth(&format!("Bearer {TOKEN}"));
    assert_unauthorized(&send(&get(path, &header)), "no configured token");
    assert_unauthorized(&send_auth(&get(path, "")), "missing bearer");
    assert_unauthorized(&send_auth(&get(path, &auth("Bearer wrong"))), "bad bearer");
    assert_eq!(send_auth(&json_request("POST", path, &header, b"{}")).status, 405);
    let response = send_auth(&get(path, &header));
    assert_eq!(response.status, 200);
    assert_eq!(response.header("cache-control"), Some("no-store"));
    let report: fw_contract::binary_diagnostics::BinaryDiagnostics =
        serde_json::from_slice(&response.body).unwrap();
    assert_eq!(report.schema_version, 1);
    assert_eq!(
        report.binaries.map(|b| b.name),
        ["fw-daemon", "fw-mcp", "fleet-watch", "fw-hook-shim"]
    );
}

#[test]
fn health_returns_200_json() {
    let r = send(&get("/v1/health", ""));
    assert_eq!(r.status, 200);
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.header("connection"), Some("close"));
    assert_eq!(
        r.header("content-length").unwrap(),
        r.body.len().to_string()
    );
    let b = body(&r);
    assert_eq!(b["ok"], true);
    assert_eq!(b["schema_version"], 1);
    assert_eq!(b["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(b["environment"], ENVIRONMENT_PRODUCTION);
}

#[test]
fn staging_environment_is_reported_by_health_and_status() {
    let (s, p) = (status(), providers());
    let snap = Snapshot {
        status: &s.into(),
        providers: &p,
    };
    let token = bearer();
    let now = Utc::now();

    for (env, expected) in [
        (RuntimeEnvironment::Production, ENVIRONMENT_PRODUCTION),
        (RuntimeEnvironment::Staging, ENVIRONMENT_STAGING),
    ] {
        let health = route_with_environment(&get("/v1/health", ""), &snap, Some(&token), env, now);
        assert_eq!(health.status, 200);
        assert_eq!(body(&health)["environment"], expected);

        let capabilities = route_with_environment(
            &get("/v1/capabilities", &auth(&format!("Bearer {TOKEN}"))),
            &snap,
            Some(&token),
            env,
            now,
        );
        assert_eq!(capabilities.status, 200);
        assert_eq!(body(&capabilities)["environment"], expected);
        assert_eq!(
            body(&capabilities)["simd_backend"],
            fw_core::rag_compact::simd_backend()
        );

        let status = route_with_environment(
            &get("/v1/status", &auth(&format!("Bearer {TOKEN}"))),
            &snap,
            Some(&token),
            env,
            now,
        );
        assert_eq!(status.status, 200);
        assert_eq!(body(&status)["environment"], expected);
    }
}

#[test]
fn api_zstd_revalidates_only_matching_wire_bytes() {
    use crate::web_host_routes::MIN_COMPRESS_BYTES;
    let status = json!({"data": "x".repeat(MIN_COMPRESS_BYTES * 2)});
    let providers = providers();
    let snapshot = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let request = |encoding: &str, validator: &str| {
        let extra = format!(
            "Accept-Encoding: gzip\r\nAccept-Encoding: {encoding}\r\nIf-None-Match: {validator}\r\n"
        );
        route(&get("/v1/status", &extra), &snapshot)
    };
    let plain = route(&get("/v1/status", ""), &snapshot);
    let gzip = request("zstd;q=0", plain.header("ETag").unwrap());
    assert_eq!(gzip.header("Content-Encoding"), Some("gzip"));
    let z = request("zstd", gzip.header("ETag").unwrap());
    assert_eq!(z.status, 200);
    assert_eq!(z.header("Content-Encoding"), Some("zstd"));
    assert_eq!(z.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(
        z.header("Content-Length").unwrap(),
        z.body.len().to_string()
    );
    let decoded = zstd::bulk::decompress(&z.body, plain.body.len()).unwrap();
    assert_eq!(decoded, plain.body);
    let tag = z.header("ETag").unwrap();
    assert_eq!(tag, etag(&z.body));
    let hit = request("zstd", tag);
    assert_eq!(hit.status, 304);
    assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
    assert!(hit.body.is_empty());
}

#[test]
fn api_gzip_negotiates_at_threshold_and_round_trips() {
    use crate::web_host_routes::MIN_COMPRESS_BYTES;
    use std::io::Read;
    for (method, status, encoding, size, compressed) in [
        ("GET", 200, "gzip", MIN_COMPRESS_BYTES, true),
        ("GET", 200, "gzip;q=0", MIN_COMPRESS_BYTES, false),
        ("GET", 200, "gzip", MIN_COMPRESS_BYTES - 1, false),
        ("GET", 200, "zstd", MIN_COMPRESS_BYTES - 1, false),
        ("HEAD", 200, "gzip", MIN_COMPRESS_BYTES, false),
        ("GET", 204, "gzip", MIN_COMPRESS_BYTES, false),
        ("GET", 304, "gzip", MIN_COMPRESS_BYTES, false),
    ] {
        let raw = format!(
            "{method} /v1/status HTTP/1.1\r\nHost: localhost\r\nAccept-Encoding: {encoding}\r\n\r\n"
        );
        let head = parse_head(raw.as_bytes()).unwrap();
        let body = serde_json::to_vec(&"x".repeat(size - 2)).unwrap();
        let mut response = json_bytes_response(status, body.clone());
        encode_api_json(&head, &mut response);
        assert_eq!(response.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(
            response.header("Content-Length").unwrap(),
            response.body.len().to_string()
        );
        assert_eq!(
            response.header("Content-Encoding"),
            compressed.then_some("gzip")
        );
        if compressed {
            let mut decoded = Vec::new();
            flate2::read::GzDecoder::new(response.body.as_slice())
                .read_to_end(&mut decoded)
                .unwrap();
            assert_eq!(decoded, body);
        } else {
            assert_eq!(response.body, body);
        }
    }
}

#[test]
fn status_returns_200_with_strong_etag_and_sanitized_body() {
    let r = send(&get("/v1/status", ""));
    assert_eq!(r.status, 200);
    let tag = r.header("etag").unwrap();
    assert_eq!(tag, etag(&r.body));
    assert!(tag.starts_with('"') && tag.ends_with('"') && tag.len() == ETAG_HEX_LEN + 2);
    assert_eq!(r.header("cache-control"), Some("no-cache"));
    let b = body(&r);
    assert_eq!(b["environment"], ENVIRONMENT_PRODUCTION);
    assert_eq!(b["status"]["weekly_pct"], 45.1);
    assert!(b["status"].get("token").is_none());
    assert_eq!(b["status"]["nested"], json!({"keep": 1}));
    let text = String::from_utf8(r.body.clone()).unwrap();
    assert!(!text.contains("0123456789abcdef") && !text.contains("Bearer"));
    // Same snapshot, same representation, same tag.
    assert_eq!(send(&get("/v1/status", "")).header("etag"), Some(tag));
}

#[test]
fn etag_hit_returns_304_without_body_for_status_and_pacing() {
    for path in ["/v1/status", "/v1/pacing", "/v1/providers"] {
        let tag = send(&get(path, "")).header("etag").unwrap().to_owned();
        for inm in [
            tag.clone(),
            format!("W/{tag}"),
            format!("\"zzz\", {tag}"),
            "*".to_owned(),
        ] {
            let r = send(&get(path, &format!("If-None-Match: {inm}\r\n")));
            assert_eq!(r.status, 304, "{path} {inm}");
            assert!(r.body.is_empty());
            assert_eq!(r.header("etag"), Some(tag.as_str()));
            assert_eq!(r.header("content-length"), None);
            assert!(r.to_bytes().ends_with(b"\r\n\r\n"));
        }
    }
}

#[test]
fn pacing_etag_ignores_heartbeat_timestamp() {
    let first = json!({
        "weekly_pct": 45.1,
        "updated_at": "2026-12-05T20:42:00+00:00",
    });
    let later = json!({
        "weekly_pct": 45.1,
        "updated_at": "2026-12-05T20:42:00.025+00:00",
    });
    let p = providers();
    let first_snapshot = Snapshot {
        status: &first.into(),
        providers: &p,
    };
    let tag = route(&get("/v1/pacing", ""), &first_snapshot)
        .header("etag")
        .unwrap()
        .to_owned();

    let later_snapshot = Snapshot {
        status: &later.into(),
        providers: &p,
    };
    let response = route(
        &get("/v1/pacing", &format!("If-None-Match: {tag}\r\n")),
        &later_snapshot,
    );
    assert_eq!(response.status, 304);
    assert!(response.body.is_empty());
}

#[test]
fn http_guards_internal_errors_discard_diagnostics() {
    let diagnostic = "failed reading C:\\private\\keys\nstack at /srv/private/main.rs:12";
    for response in [
        map_service_error(ServiceError::Internal(diagnostic.into())),
        map_hook_timer_error(HookTimerError::Io(diagnostic.into())),
        map_schedule_error(ScheduleError::Io(diagnostic.into())),
    ] {
        assert_eq!(response.status, 500);
        assert_eq!(
            serde_json::from_slice::<Value>(&response.body).unwrap(),
            json!({"schema_version": SCHEMA_VERSION, "error": {"code": "internal_error"}})
        );
    }
}

#[test]
fn etag_miss_and_malformed_if_none_match_return_200() {
    for inm in ["\"deadbeef\"", "deadbeef", "W/", "\"", "\"a\"b\"", ""] {
        let r = send(&get("/v1/status", &format!("If-None-Match: {inm}\r\n")));
        assert_eq!(r.status, 200, "{inm:?}");
        assert!(!r.body.is_empty());
    }
    // A changed snapshot changes the tag, so the old tag misses.
    let old = send(&get("/v1/status", ""))
        .header("etag")
        .unwrap()
        .to_owned();
    let changed = json!({"weekly_pct": 46.0});
    let p = providers();
    let snap = Snapshot {
        status: &changed.into(),
        providers: &p,
    };
    let r = route(
        &get("/v1/status", &format!("If-None-Match: {old}\r\n")),
        &snap,
    );
    assert_eq!(r.status, 200);
    assert_ne!(r.header("etag"), Some(old.as_str()));
}

#[test]
fn pacing_projects_known_fields_and_keeps_missing_as_null() {
    let r = send(&get("/v1/pacing", ""));
    assert_eq!(r.status, 200);
    let p = &body(&r)["pacing"];
    assert_eq!(p["level"], "over");
    assert_eq!(p["weekly_pct"], 45.1);
    assert!(p["session_left_m"].is_null());
    assert!(p.get("pid").is_none() && p.get("token").is_none());
    assert!(p["burn_plan"].is_object());
    assert!(p["burn_goals"].is_object());
    assert!(p["burn_goal_status"].is_object());
    assert_eq!(p.as_object().unwrap().len(), PACING_FIELDS.len() + 4);
    let claude = &p["pre_reset_burn"]["providers"]["claude"];
    assert_eq!(
        claude["pre_reset_burn_window_mins"],
        fw_core::pacing::DEFAULT_PRE_RESET_BURN_WINDOW_MINS
    );
    assert!(claude["pre_reset_burn_active"].is_null());
}

#[test]
fn providers_strip_keys_but_keep_presence_and_env_name() {
    let r = send(&get("/v1/providers", ""));
    assert_eq!(r.status, 200);
    let a = &body(&r)["providers"]["anthropic"];
    assert_eq!(a["api_key_env"], "ANTHROPIC_API_KEY");
    assert_eq!(a["api_key_present"], true);
    assert!(a.get("api_key").is_none());
    assert!(!String::from_utf8_lossy(&r.body).contains("sk-ant"));
}

#[test]
fn head_returns_headers_without_body() {
    let raw = b"HEAD /v1/status HTTP/1.1\r\nHost: localhost\r\n\r\n";
    let r = send(raw);
    assert_eq!(r.status, 200);
    assert!(r.body.is_empty());
    assert_eq!(
        r.header("etag"),
        send(&get("/v1/status", "")).header("etag")
    );
}

#[test]
fn unknown_paths_return_404() {
    for path in [
        "/",
        "/v1",
        "/v1/",
        "/v1/status/",
        "/V1/status",
        "/v2/status",
        "/v1/status/../health",
        "/v1/statusx",
    ] {
        let r = send(&get(path, ""));
        assert_eq!(r.status, 404, "{path}");
        assert_eq!(code(&r), "not_found");
    }
    // Query strings are ignored for routing.
    assert_eq!(send(&get("/v1/health?x=1", "")).status, 200);
}

#[test]
fn wrong_methods_return_405_with_allow() {
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "TRACE", "get"] {
        let raw = format!("{method} /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let r = send(raw.as_bytes());
        assert_eq!(r.status, 405, "{method}");
        assert_eq!(r.header("allow"), Some(ALLOW));
        assert_eq!(code(&r), "method_not_allowed");
    }
    // Unknown path wins over method.
    let r = send(b"POST /nope HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(r.status, 404);
}

#[test]
fn oversized_heads_return_431_and_bodies_return_413() {
    let mut huge = get(
        "/v1/status",
        &format!("X-Pad: {}\r\n", "a".repeat(MAX_REQUEST_BYTES)),
    );
    let r = send(&huge);
    assert_eq!(r.status, 431);
    assert!(
        r.to_bytes()
            .starts_with(b"HTTP/1.1 431 Request Header Fields Too Large\r\n")
    );
    huge.truncate(MAX_REQUEST_BYTES + 1);
    assert_eq!(send(&huge).status, 431);
    assert_eq!(code(&send(&huge)), "request_header_too_large");
    // A small head followed by a body past the limit is still a body: 413.
    let mut big_body = get("/v1/status", "");
    big_body.extend(std::iter::repeat_n(b'x', MAX_REQUEST_BYTES));
    let r = send(&big_body);
    assert_eq!(r.status, 413);
    assert_eq!(code(&r), "request_body_not_allowed");
    // Exactly at the limit is accepted.
    let base = get("/v1/health", "X-Pad: \r\n").len();
    let at = get(
        "/v1/health",
        &format!("X-Pad: {}\r\n", "a".repeat(MAX_REQUEST_BYTES - base)),
    );
    assert_eq!(at.len(), MAX_REQUEST_BYTES);
    assert_eq!(send(&at).status, 200);
    // Bodies and too many headers.
    assert_eq!(
        send(&get("/v1/status", "Content-Length: 5\r\n")).status,
        413
    );
    let mut with_body = get("/v1/status", "");
    with_body.extend_from_slice(b"hello");
    assert_eq!(send(&with_body).status, 413);
    assert_eq!(
        send(&get("/v1/status", "Content-Length: 0\r\n")).status,
        200
    );
}

#[test]
fn exactly_max_headers_accepted_one_more_returns_431() {
    // `get` already sends Host, so MAX_HEADERS - 1 extra fields make exactly MAX_HEADERS.
    let fields = |n: usize| -> String { (0..n).map(|i| format!("X-{i}: v\r\n")).collect() };
    let at = send(&get("/v1/status", &fields(MAX_HEADERS - 1)));
    assert_eq!(at.status, 200);
    let over = send(&get("/v1/status", &fields(MAX_HEADERS)));
    assert_eq!(over.status, 431);
    assert_eq!(code(&over), "too_many_headers");
}

#[test]
fn header_edge_cases_return_400() {
    let cases: [(&[u8], &str); 4] = [
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: \"a\"\r\nIf-None-Match: \"b\"\r\n\r\n",
                "duplicate_if_none_match",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost : 127.0.0.1\r\n\r\n",
                "malformed_header",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: a\rb\r\n\r\n",
                "malformed_header",
            ),
            (
                b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\rX: y\r\n\r\n",
                "malformed_header",
            ),
        ];
    for (raw, want) in cases {
        let r = send(raw);
        assert_eq!(r.status, 400, "{:?}", String::from_utf8_lossy(raw));
        assert_eq!(code(&r), want, "{:?}", String::from_utf8_lossy(raw));
    }
}

#[test]
fn head_content_length_matches_get_body_length() {
    for path in ["/v1/health", "/v1/status", "/v1/pacing", "/v1/providers"] {
        let g = send(&get(path, ""));
        let raw = format!("HEAD {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let h = send(raw.as_bytes());
        assert_eq!(h.status, 200, "{path}");
        assert!(h.body.is_empty());
        assert_eq!(
            h.header("content-length"),
            Some(g.body.len().to_string().as_str()),
            "{path}"
        );
        assert_eq!(
            h.header("content-length"),
            g.header("content-length"),
            "{path}"
        );
    }
}

#[test]
fn health_has_no_etag_and_ignores_if_none_match() {
    let r = send(&get("/v1/health", "If-None-Match: *\r\n"));
    assert_eq!(r.status, 200);
    assert!(r.header("etag").is_none());
    assert!(!r.body.is_empty());
}

#[test]
fn sanitize_strips_hyphenated_camel_case_and_header_keys() {
    let leak = ["sk", "-ant-", "abcdefghijklmnop"].concat();
    let snap = json!({
        "x-api-key": "a", "X-Api-Key": "a", "accessToken": "a", "clientSecret": "a",
        "refresh-token": "a", "headers": {"x": "a"}, "Set-Cookie": "a",
        "proxy-authorization": "a", "instance": "a", "credentials": {"u": "a"},
        "api_key_env": "OPENAI_API_KEY", "api_key_present": true, "keep": "ok",
        "nested": [{"accessToken": "a", "keep": 1}],
    });
    let out = sanitize(&snap);
    let obj = out.as_object().unwrap();
    let mut keys: Vec<&str> = obj.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(keys, ["api_key_env", "api_key_present", "keep", "nested"]);
    assert_eq!(out["nested"], json!([{"keep": 1}]));
    // Values carrying raw secrets are redacted wherever they appear.
    let vals = sanitize(&json!({
        "note": format!("key was {leak}"), "list": ["Bearer abc", "plain"],
        "assign": "OPENAI_API_KEY=abc", leak: 1,
    }));
    assert_eq!(vals["note"], secrets::REDACTED);
    assert_eq!(vals["list"], json!([secrets::REDACTED, "plain"]));
    assert_eq!(vals["assign"], secrets::REDACTED);
    assert!(!vals.to_string().contains("sk-ant"));
}

#[test]
fn sanitize_strips_url_credentials_but_keeps_host() {
    let out = sanitize(&json!({
        "base_url": "https://user:hunter2@api.example.com/v1",
        "redis": "redis://tok3n@127.0.0.1:6379/0",
        "plain": "https://api.example.com/v1",
    }));
    assert_eq!(out["base_url"], "https://<redacted>@api.example.com/v1");
    assert_eq!(out["redis"], "redis://<redacted>@127.0.0.1:6379/0");
    assert_eq!(out["plain"], "https://api.example.com/v1");
    assert!(!out.to_string().contains("hunter2") && !out.to_string().contains("tok3n"));
    // Through a route too.
    let st = json!({"upstream": "http://u:p4ss@host.example"});
    let p = json!({});
    let r = route(
        &get("/v1/status", ""),
        &Snapshot {
            status: &st.into(),
            providers: &p,
        },
    );
    assert!(!String::from_utf8_lossy(&r.body).contains("p4ss"));
}

#[test]
fn malformed_requests_return_400_without_echo() {
    let cases: [&[u8]; 18] = [
            b"",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n",
            b"GET /v1/status HTTP/1.1\nHost: 127.0.0.1\n\n",
            b"GET  /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET http://127.0.0.1/v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status SPDY/3\r\nHost: 127.0.0.1\r\n\r\n",
            b"G(T /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\n folded\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nBad Name: x\r\nHost: 127.0.0.1\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: a\x01b\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nX: \xff\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nHost: localhost\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: +0\r\n\r\n",
            b"GET /v1/status HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nContent-Length: 0\r\n\r\n",
        ];
    for raw in cases {
        let r = send(raw);
        assert_eq!(r.status, 400, "{:?}", String::from_utf8_lossy(raw));
        assert_eq!(r.header("cache-control"), Some("no-store"));
        assert!(r.header("etag").is_none());
        let b = body(&r);
        assert_eq!(b.as_object().unwrap().len(), 2);
        assert!(!String::from_utf8_lossy(&r.body).contains("127.0.0.1"));
    }
    assert_eq!(
        send(b"GET /v1/status HTTP/2.0\r\nHost: 127.0.0.1\r\n\r\n").status,
        505
    );
}
