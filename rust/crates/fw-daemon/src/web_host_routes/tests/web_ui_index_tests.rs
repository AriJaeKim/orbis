use super::*;

#[test]
fn get_root_returns_404_when_unconfigured() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new();
    let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp.status, 404);
}

#[test]
fn get_root_serves_configured_index_html_with_required_headers() {
    let dir = temp_dir("index-ok");
    let index_path = dir.join("index.html");
    let html = "<!doctype html><html><body>Fleet Watch UI</body></html>";
    fs::write(&index_path, html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

    // GET / stays accessible without a bearer token so browsers can load the UI shell,
    // and sets the HttpOnly SameSite=Strict session cookie + Cache-Control: private, no-cache
    // when a daemon BearerToken is configured.
    let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg, Some(&token), fixed_now());
    assert_eq!(resp.status, 200);
    assert_eq!(
        resp.header("Content-Type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        resp.header("Cache-Control"),
        Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
    );
    let expected_cookie = format!(
        "fw_session={}; HttpOnly; SameSite=Strict; Path=/",
        token.legacy_browser_cookie()
    );
    assert_eq!(resp.header("Set-Cookie"), Some(expected_cookie.as_str()));
    assert!(!expected_cookie.contains(token.raw_token()));
    assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
    assert_eq!(resp.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(resp.header("Referrer-Policy"), Some("no-referrer"));
    assert!(resp.header("Content-Security-Policy").is_some_and(|v| v.contains("frame-ancestors 'none'")));
    assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(resp.header("Content-Encoding"), None);
    assert_eq!(String::from_utf8(resp.body).unwrap(), html);

    // Non-loopback Tailscale Host must never auto-issue a legacy cookie when auth_store is off.
    let ts_req = b"GET / HTTP/1.1\r\nHost: mybox.tail1234.ts.net:8444\r\n\r\n";
    let ts_resp = route_with_web_host(ts_req, &snap, &cfg, Some(&token), fixed_now());
    assert_eq!(ts_resp.status, 200);
    assert_eq!(ts_resp.header("Set-Cookie"), None);

    // Without a configured BearerToken, GET / omits Set-Cookie and keeps no-cache.
    let resp_no_tok = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp_no_tok.status, 200);
    assert_eq!(resp_no_tok.header("Cache-Control"), Some("no-cache"));
    assert_eq!(resp_no_tok.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(resp_no_tok.header("Set-Cookie"), None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_mounts_phone_settings_inside_legacy_general_tab() {
    let dir = temp_dir("index-phone-settings");
    let index_path = dir.join("index.html");
    let opening =
        r#"<div class="settings-page is-active" id="settingsPageGeneral" role="tabpanel">"#;
    let closing = "<p>General preferences</p></div>";
    fs::write(&index_path, format!("{opening}{closing}")).unwrap();
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

    let response = respond_web_ui_index(None, Some(&cfg));
    assert_eq!(response.status, 200);
    let body = String::from_utf8(response.body).unwrap();
    let inserted = body
        .strip_prefix(opening)
        .unwrap()
        .strip_suffix(closing)
        .unwrap();
    assert_eq!(inserted, include_str!("../../phone_settings.html"));
    let cached = respond_web_ui_index(None, Some(&cfg));
    assert_eq!(cached.body, body.as_bytes());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn negotiated_coding_respects_weights_and_exclusions() {
    use Coding::{Gzip, Zstd};
    for (header, expected) in [
        ("", None),
        ("gzip", Some(Gzip)),
        ("gzip, ZSTD", Some(Zstd)),
        ("zstd;q=0, gzip", Some(Gzip)),
        ("zstd;q=0.999, gzip;Q=1.000", Some(Gzip)),
        ("gzip;q=0.1, zstd;q=0.100", Some(Zstd)),
        ("identity, zstd;q=0.9", None),
        ("*;q=0", None),
        ("*;q=0, zstd;q=0.001", Some(Zstd)),
        ("zstd;q=0, *", Some(Gzip)),
        ("*, gzip;q=0, zstd;q=0", None),
        ("zstd, zstd;q=0, gzip", Some(Gzip)),
        ("zstd;q=1.001, gzip;q=0.0001", None),
        ("zstd;q=NaN, gzip;q=1e0", None),
        ("zstd;q=1;q=0", None),
    ] {
        assert_eq!(
            negotiate(Some(header), MIN_COMPRESS_BYTES),
            expected,
            "{header}"
        );
    }
}

#[test]
fn get_root_compresses_large_index_html_when_accept_encoding_includes_gzip() {
    let dir = temp_dir("index-gzip-ok");
    let index_path = dir.join("index.html");
    let section = "<section class=\"panel\"><h2>Fleet Watch Status</h2><p>Provider pacing and quota telemetry.</p></section>\n";
    let html = format!("<!doctype html><html><body>{}</body></html>", section.repeat(32));
    assert!(html.len() >= MIN_COMPRESS_BYTES);
    fs::write(&index_path, &html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

    let resp = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip, deflate, br\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(
        resp.header("Content-Length"),
        Some(resp.body.len().to_string().as_str())
    );
    assert!(resp.body.len() < html.len());
    let ratio = (resp.body.len() as f64) / (html.len() as f64);
    eprintln!(
        "web-ui gzip test: raw={} compressed={} ratio={:.4}",
        html.len(),
        resp.body.len(),
        ratio
    );

    let mut decoder = flate2::read::GzDecoder::new(resp.body.as_slice());
    let mut decompressed = String::new();
    decoder.read_to_string(&mut decompressed).unwrap();
    assert_eq!(decompressed, html);

    // Case-insensitive token match with q-value and HEAD semantics.
    let resp_ci = route_with_web_host(
        &http_get("/", "Accept-Encoding: br, GZIP;q=0.8\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_ci.status, 200);
    assert_eq!(resp_ci.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp_ci.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(resp_ci.body, resp.body);

    let head_req =
        b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip\r\n\r\n".to_vec();
    let resp_head = route_with_web_host(&head_req, &snap, &cfg, None, fixed_now());
    assert_eq!(resp_head.status, 200);
    assert_eq!(resp_head.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp_head.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(
        resp_head.header("Content-Length"),
        Some(resp.body.len().to_string().as_str())
    );
    assert!(resp_head.body.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_skips_gzip_when_missing_excluded_or_below_threshold() {
    let dir = temp_dir("index-gzip-skip");
    let index_path = dir.join("index.html");
    let html = "<!doctype html><html><body>".to_owned()
        + &"<span>Fleet Watch</span>".repeat(80)
        + "</body></html>";
    assert!(html.len() >= MIN_COMPRESS_BYTES);
    fs::write(&index_path, &html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

    for extra_headers in [
        "",
        "Accept-Encoding: gzip;q=0\r\n",
        "Accept-Encoding: deflate, GZIP; q=0.000, br\r\n",
        "Accept-Encoding: deflate, br\r\n",
        "Accept-Encoding: x-gzip, notgzip\r\n",
    ] {
        let resp = route_with_web_host(
            &http_get("/", extra_headers),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 200, "headers={extra_headers:?}");
        assert_eq!(
            resp.header("Content-Encoding"),
            None,
            "headers={extra_headers:?}"
        );
        assert_eq!(
            resp.header("Vary"),
            Some("Accept-Encoding"),
            "headers={extra_headers:?}"
        );
        assert_eq!(
            resp.header("Content-Length"),
            Some(html.len().to_string().as_str()),
            "headers={extra_headers:?}"
        );
        assert_eq!(resp.body, html.as_bytes());
    }

    // Below 1024 bytes threshold: uncompressed even when client accepts gzip.
    let small_html = "a".repeat(MIN_COMPRESS_BYTES - 1);
    fs::write(&index_path, &small_html).unwrap();
    let resp_small = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip, deflate, br\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_small.status, 200);
    assert_eq!(resp_small.header("Content-Encoding"), None);
    assert_eq!(resp_small.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(resp_small.body, small_html.as_bytes());

    // Exactly 1024 bytes threshold: compressed when client accepts gzip.
    let exact_html = "a".repeat(MIN_COMPRESS_BYTES);
    fs::write(&index_path, &exact_html).unwrap();
    let resp_exact = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_exact.status, 200);
    assert_eq!(resp_exact.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp_exact.header("Vary"), Some("Accept-Encoding"));
    let mut decoder = flate2::read::GzDecoder::new(resp_exact.body.as_slice());
    let mut decoded = String::new();
    decoder.read_to_string(&mut decoded).unwrap();
    assert_eq!(decoded, exact_html);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_caches_precompressed_gzip_and_etag_across_repeated_calls() {
    let dir = temp_dir("index-cache-hit");
    let index_path = dir.join("index.html");
    let section = "<section><h2>Fleet Watch</h2><p>Cached gzip payload.</p></section>\n";
    let html = format!(
        "<!doctype html><html><body>{}</body></html>",
        section.repeat(32)
    );
    assert!(html.len() >= MIN_COMPRESS_BYTES);
    fs::write(&index_path, &html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
    let expected_etag = etag(&gzip_compress(html.as_bytes()).unwrap());

    // First request populates cache (0 hits, 1 miss).
    let resp1 = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip, deflate\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp1.status, 200);
    assert_eq!(resp1.header("Cache-Control"), Some("no-cache"));
    assert_eq!(resp1.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp1.header("ETag"), Some(expected_etag.as_str()));
    assert_eq!(cfg.index_cache_stats(), (0, 1));

    // Second gzip request hits cache directly without re-reading or re-compressing.
    let resp2 = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp2.status, 200);
    assert_eq!(resp2.header("Content-Encoding"), Some("gzip"));
    assert_eq!(resp2.header("ETag"), Some(expected_etag.as_str()));
    assert_eq!(resp2.body, resp1.body);
    assert_eq!(cfg.index_cache_stats(), (1, 1));

    // Uncompressed request also hits the same cached entry for raw bytes.
    let resp3 = route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
    assert_eq!(resp3.status, 200);
    assert_eq!(resp3.header("Content-Encoding"), None);
    assert_eq!(resp3.header("ETag"), Some(etag(html.as_bytes()).as_str()));
    assert_eq!(resp3.body, html.as_bytes());
    assert_eq!(cfg.index_cache_stats(), (2, 1));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_returns_304_not_modified_on_matching_if_none_match() {
    let dir = temp_dir("index-304");
    let index_path = dir.join("index.html");
    let html = format!(
        "<!doctype html><html><body>{}</body></html>",
        "<p>Fleet Watch</p>".repeat(80)
    );
    fs::write(&index_path, &html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

    let first = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(first.status, 200);
    let tag = first.header("ETag").expect("ETag header").to_owned();

    // Strong, weak, and wildcard If-None-Match all return 304 with empty body.
    for inm in [tag.clone(), format!("W/{tag}"), "*".to_owned()] {
        let resp = route_with_web_host(
            &http_get(
                "/",
                &format!("Accept-Encoding: gzip\r\nIf-None-Match: {inm}\r\n"),
            ),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 304, "inm={inm}");
        assert!(resp.body.is_empty(), "inm={inm}");
        assert_eq!(resp.header("ETag"), Some(tag.as_str()));
        assert_eq!(resp.header("Cache-Control"), Some("no-cache"));
        assert_eq!(resp.header("Vary"), Some("Accept-Encoding"));
        assert_eq!(resp.header("Content-Encoding"), None);
    }

    let request = |encoding: &str, validator: &str| {
        let headers = format!("Accept-Encoding: {encoding}\r\nIf-None-Match: {validator}\r\n");
        route_with_web_host(&http_get("/", &headers), &snap, &cfg, None, fixed_now())
    };
    let z = request("gzip, zstd", &tag);
    assert_eq!(z.status, 200);
    assert_eq!(z.header("Content-Encoding"), Some("zstd"));
    assert_eq!(
        z.header("Content-Length").unwrap(),
        z.body.len().to_string()
    );
    assert_eq!(
        zstd::bulk::decompress(&z.body, html.len()).unwrap(),
        html.as_bytes()
    );
    let ztag = z.header("ETag").unwrap();
    assert_eq!(ztag, etag(&z.body));
    let hit = request("zstd", ztag);
    assert_eq!(hit.status, 304);
    assert!(hit.body.is_empty());
    assert_eq!(hit.header("Vary"), Some("Accept-Encoding"));
    assert_eq!(hit.header("ETag"), Some(ztag));
    assert_eq!(request("gzip", ztag).status, 200);
    let plain = request("identity", ztag);
    assert_eq!(plain.status, 200);
    let tag = plain.header("ETag").unwrap().to_owned();
    assert_eq!(tag, etag(html.as_bytes()));

    // With a configured BearerToken, 304 preserves Cache-Control: private, no-cache and refreshes Set-Cookie.
    let authed_304 = route_with_web_host(
        &http_get("/", &format!("If-None-Match: {tag}\r\n")),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(authed_304.status, 304);
    assert!(authed_304.body.is_empty());
    assert_eq!(
        authed_304.header("Cache-Control"),
        Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
    );
    let expected_cookie = format!(
        "fw_session={}; HttpOnly; SameSite=Strict; Path=/",
        token.legacy_browser_cookie()
    );
    assert_eq!(authed_304.header("Set-Cookie"), Some(expected_cookie.as_str()));
    assert_eq!(authed_304.header("X-Frame-Options"), Some("DENY"));
    assert_eq!(authed_304.header("Referrer-Policy"), Some("no-referrer"));

    // HEAD / with configured BearerToken returns 200 empty body + Set-Cookie + ETag + private, no-cache,
    // and HEAD / with matching If-None-Match returns 304 empty body + Set-Cookie.
    let head_req = b"HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    let head_200 = route_with_web_host(head_req, &snap, &cfg, Some(&token), fixed_now());
    assert_eq!(head_200.status, 200);
    assert!(head_200.body.is_empty());
    assert_eq!(
        head_200.header("Cache-Control"),
        Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
    );
    assert_eq!(head_200.header("ETag"), Some(tag.as_str()));
    assert_eq!(head_200.header("Set-Cookie"), Some(expected_cookie.as_str()));

    let head_304_req = format!(
        "HEAD / HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: {tag}\r\n\r\n"
    );
    let head_304 =
        route_with_web_host(head_304_req.as_bytes(), &snap, &cfg, Some(&token), fixed_now());
    assert_eq!(head_304.status, 304);
    assert!(head_304.body.is_empty());
    assert_eq!(
        head_304.header("Cache-Control"),
        Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
    );
    assert_eq!(head_304.header("Set-Cookie"), Some(expected_cookie.as_str()));

    // Non-matching ETag still returns 200 with full body.
    let miss = route_with_web_host(
        &http_get(
            "/",
            "Accept-Encoding: gzip\r\nIf-None-Match: \"00000000000000000000000000000000\"\r\n",
        ),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(miss.status, 200);
    assert_eq!(miss.header("Content-Encoding"), Some("gzip"));
    assert_eq!(miss.body, first.body);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_invalidates_cache_when_index_html_changes_on_disk() {
    let dir = temp_dir("index-invalidate");
    let index_path = dir.join("index.html");
    let html_v1 = format!(
        "<!doctype html><html><body>{}</body></html>",
        "<p>Version One</p>".repeat(80)
    );
    fs::write(&index_path, &html_v1).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_web_ui_index_path(&index_path);

    let resp_v1 = route_with_web_host(
        &http_get("/", "Accept-Encoding: gzip\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_v1.status, 200);
    let etag_v1 = resp_v1.header("ETag").expect("v1 ETag").to_owned();
    assert_eq!(cfg.index_cache_stats(), (0, 1));

    // Modify index.html with updated content & size -> cache must invalidate immediately.
    let html_v2 = format!(
        "<!doctype html><html><body>{}<main>Updated live edit</main></body></html>",
        "<p>Version Two Extended Payload</p>".repeat(90)
    );
    assert_ne!(html_v1.len(), html_v2.len());
    fs::write(&index_path, &html_v2).unwrap();

    // Request carrying stale v1 ETag gets fresh 200 body + new ETag (not 304).
    let resp_v2 = route_with_web_host(
        &http_get(
            "/",
            &format!("Accept-Encoding: gzip\r\nIf-None-Match: {etag_v1}\r\n"),
        ),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_v2.status, 200);
    assert_eq!(resp_v2.header("Content-Encoding"), Some("gzip"));
    let etag_v2 = resp_v2.header("ETag").expect("v2 ETag").to_owned();
    assert_ne!(etag_v2, etag_v1);
    assert_eq!(etag_v2, etag(&resp_v2.body));
    assert_eq!(cfg.index_cache_stats(), (0, 2));

    let mut decoder = flate2::read::GzDecoder::new(resp_v2.body.as_slice());
    let mut decoded = String::new();
    decoder.read_to_string(&mut decoded).unwrap();
    assert_eq!(decoded, html_v2);

    // Subsequent request with the new v2 ETag hits cache and returns 304.
    let resp_v2_304 = route_with_web_host(
        &http_get(
            "/",
            &format!("Accept-Encoding: gzip\r\nIf-None-Match: {etag_v2}\r\n"),
        ),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(resp_v2_304.status, 304);
    assert!(resp_v2_304.body.is_empty());
    assert_eq!(cfg.index_cache_stats(), (1, 2));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_rejects_traversal_directory_and_oversized_file() {
    let dir = temp_dir("index-reject");
    let index_path = dir.join("index.html");
    fs::write(&index_path, "0123456789abcdef").unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // Path traversal via `..` component is forbidden.
    let traversal = dir.join("sub").join("..").join("index.html");
    let cfg_trav = WebHostConfig::new().with_web_ui_index_path(traversal);
    let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_trav, None, fixed_now());
    assert_eq!(resp.status, 403);

    // Directory instead of regular file is forbidden.
    let cfg_dir = WebHostConfig::new().with_web_ui_index_path(&dir);
    let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_dir, None, fixed_now());
    assert_eq!(resp.status, 403);

    // Bounded size cap rejects oversized index.html.
    let cfg_small = WebHostConfig::new()
        .with_web_ui_index_path(&index_path)
        .with_max_web_ui_bytes(8);
    let resp = route_with_web_host(&http_get("/", ""), &snap, &cfg_small, None, fixed_now());
    assert_eq!(resp.status, 503);
    assert_eq!(parse_json_body(&resp)["error"]["code"], "web_ui_too_large");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_healthz_returns_expected_payload_without_auth() {
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new();
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

    let resp = route_with_web_host(
        &http_get("/healthz", ""),
        &snap,
        &cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(resp.status, 200);
    let body = parse_json_body(&resp);
    assert_eq!(body["ok"], true);
    assert_eq!(body["pid"], std::process::id());
    assert_eq!(body["engine"], "fw-daemon-rust");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["environment"], "production");
}

fn get_index(cfg: &WebHostConfig) -> Response {
    crate::web_host_routes::respond_web_ui_index(None, Some(cfg))
}

fn part_line(target: &str) -> String {
    format!("<!--#part {target}-->\n")
}

/// A directory holding `index.html` with `body` and `partials/a.html`.
fn partial_dir(label: &str, body: &str) -> PathBuf {
    let dir = temp_dir(label);
    fs::create_dir_all(dir.join("partials")).unwrap();
    fs::write(dir.join("partials/a.html"), "<p>one</p>\n").unwrap();
    let page = format!("<html><body>\n{body}</body></html>\n");
    fs::write(dir.join("index.html"), page).unwrap();
    dir
}

fn assert_refused(cfg: &WebHostConfig, status: u16, code: &str, case: &str) {
    let resp = get_index(cfg);
    assert_eq!(resp.status, status, "{case}");
    assert_eq!(parse_json_body(&resp)["error"]["code"], code, "{case}");
}

#[test]
fn get_root_stitches_disk_partials_and_invalidates_on_partial_edit() {
    for use_ui_dir in [true, false] {
        let dir = partial_dir("index-partials", &part_line("partials/a.html"));
        let cfg = if use_ui_dir {
            WebHostConfig::new().with_ui_dir(&dir)
        } else {
            WebHostConfig::new().with_web_ui_index_path(dir.join("index.html"))
        };
        let first = get_index(&cfg);
        assert_eq!(first.status, 200);
        assert_eq!(first.body, b"<html><body>\n<p>one</p>\n</body></html>\n");
        let tag = first.header("ETag").unwrap();
        let cached = crate::web_host_routes::respond_web_ui_index_with_token(
            None,
            Some(&cfg),
            None,
            None,
            Some(tag),
            false,
        );
        assert_eq!(cached.status, 304);
        assert_eq!(cfg.index_cache_stats(), (1, 1));

        // Only the partial changes; index.html keeps its size and time.
        fs::write(dir.join("partials/a.html"), "<p>second</p>\n").unwrap();
        let edited = get_index(&cfg);
        assert_eq!(
            edited.body,
            b"<html><body>\n<p>second</p>\n</body></html>\n"
        );
        assert_ne!(edited.header("ETag"), Some(tag));
        assert_eq!(cfg.index_cache_stats(), (1, 2));

        fs::remove_file(dir.join("partials/a.html")).unwrap();
        assert_refused(&cfg, 404, "web_ui_partial_missing", "removed partial");
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn get_root_rejects_invalid_missing_and_nested_partials() {
    for (target, status, code) in [
        ("../secret.html", 403, "web_ui_forbidden"),
        ("partials/../secret.html", 403, "web_ui_forbidden"),
        ("partials/sub/nested.html", 403, "web_ui_forbidden"),
        ("partials\\a.html", 403, "web_ui_forbidden"),
        ("assets/a.html", 403, "web_ui_forbidden"),
        ("partials/a.js", 403, "web_ui_forbidden"),
        ("", 403, "web_ui_forbidden"),
        ("partials/missing.html", 404, "web_ui_partial_missing"),
        ("partials/nested.html", 500, "web_ui_invalid_partial"),
    ] {
        let dir = partial_dir("index-partial-refused", &part_line(target));
        fs::write(dir.join("secret.html"), "secret\n").unwrap();
        fs::write(
            dir.join("partials/nested.html"),
            part_line("partials/a.html"),
        )
        .unwrap();
        assert_refused(
            &WebHostConfig::new().with_ui_dir(&dir),
            status,
            code,
            target,
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn get_root_bounds_partial_count_and_size() {
    let dir = partial_dir(
        "index-partial-bounds",
        &part_line("partials/a.html").repeat(64),
    );
    // Longer than its directive line, so the stitched page is larger than the shell.
    fs::write(dir.join("partials/a.html"), "x".repeat(100)).unwrap();
    let cfg = WebHostConfig::new().with_ui_dir(&dir);
    let full = get_index(&cfg);
    assert_eq!(full.status, 200);
    // The warm stitched page must still meet a lower limit.
    let size = full.body.len();
    assert_eq!(
        get_index(&cfg.clone().with_max_web_ui_bytes(size)).status,
        200
    );
    let below = cfg.clone().with_max_web_ui_bytes(size - 1);
    assert_refused(&below, 503, "web_ui_too_large", "stitched total");

    fs::write(
        dir.join("index.html"),
        part_line("partials/a.html").repeat(65),
    )
    .unwrap();
    assert_refused(&cfg, 503, "web_ui_too_large", "65 directives");

    fs::write(dir.join("index.html"), part_line("partials/a.html")).unwrap();
    fs::write(dir.join("partials/a.html"), "x".repeat(200)).unwrap();
    let small = cfg.with_max_web_ui_bytes(100);
    assert_refused(&small, 503, "web_ui_too_large", "one partial");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn get_root_refuses_a_redirected_partials_directory() {
    let dir = partial_dir("index-partial-link", &part_line("partials/a.html"));
    let outside = partial_dir("index-partial-outside", "");
    let link = dir.join("partials");
    fs::remove_dir_all(&link).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.join("partials"), &link).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(outside.join("partials"))
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_refused(
        &WebHostConfig::new().with_ui_dir(&dir),
        403,
        "web_ui_forbidden",
        "link",
    );
    // Unlink before recursive cleanup so it cannot reach the target.
    #[cfg(unix)]
    fs::remove_file(&link).unwrap();
    #[cfg(windows)]
    fs::remove_dir(&link).unwrap();
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&outside);
}

#[test]
fn embedded_and_disk_repo_index_serve_byte_identical_html() {
    let index = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .unwrap()
        .join("web/index.html");
    let mut embedded = WebHostConfig::new();
    embedded.demo_mode = true;
    let mut disk = WebHostConfig::new().with_web_ui_index_path(&index);
    disk.demo_mode = true;
    let (embedded, disk) = (get_index(&embedded), get_index(&disk));
    assert_eq!((embedded.status, disk.status), (200, 200));
    assert!(!String::from_utf8_lossy(&disk.body).contains("<!--#part"));
    assert!(
        embedded.body == disk.body,
        "embedded and disk dashboards differ"
    );
}
