use super::*;

#[test]
fn review_process_script_is_available_to_single_file_dashboards() {
    let cfg = WebHostConfig::new().with_web_ui_index_path("index.html");
    let serve = |cfg: &WebHostConfig| respond_web_ui_asset("review_process_ui.js", None, Some(cfg), None, None);
    let response = serve(&cfg);
    assert_eq!(response.status, 200);
    assert_eq!(response.body, include_bytes!("../../../../../../web/assets/review_process_ui.js").as_slice());
    assert_eq!(response.header("Content-Type"), Some(WEB_UI_CONTENT_TYPE_JS));
    assert_eq!(response.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
    assert_eq!(serve(&WebHostConfig::new()).status, 404);
    assert_eq!(serve(&cfg.with_max_web_ui_asset_bytes(1)).status, 503);
}

#[test]
fn vendor_three_route_serves_only_pinned_embedded_modules() {
    use sha2::Digest;
    use std::io::Read;
    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot { status: &status.into(), providers: &providers };
    // A configured bearer token must not gate these: the page imports them as same-origin modules.
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();
    let send = |cfg: &WebHostConfig, method: &str, name: &str, extra: &str| {
        let head = format!("{method} {WEB_UI_VENDOR_THREE_PREFIX}{name} HTTP/1.1\r\nHost: 127.0.0.1:7777\r\n{extra}\r\n");
        route_with_web_host(head.as_bytes(), &snap, cfg, Some(&token), fixed_now())
    };
    let manifest: Value = serde_json::from_str(include_str!("../../../../../../web/vendor/three/MANIFEST.json")).unwrap();
    assert_eq!((&manifest["package"], &manifest["version"], &manifest["license"]), (&json!("three"), &json!("0.170.0"), &json!("MIT")));
    let listed: Vec<&Value> = manifest["files"].as_array().unwrap().iter().filter(|f| f["served"] == true).collect();
    assert_eq!(listed.len(), VENDORED_THREE_FILES.len());

    // Both hosting modes. The paths do not exist: the modules never come from the disk.
    let web_index = WebHostConfig::new().with_web_ui_index_path("no-such-index.html");
    let ui_dir = WebHostConfig::new().with_ui_dir("no-such-ui-dir");
    for cfg in [&web_index, &ui_dir] {
        for file in &VENDORED_THREE_FILES {
            let resp = send(cfg, "GET", file.name, "");
            assert_eq!(resp.status, 200, "{}", file.name);
            assert!(resp.body == file.bytes, "{} body differs from the embedded bytes", file.name);
            assert_eq!(hex::encode(sha2::Sha256::digest(&resp.body)), file.sha256, "{}", file.name);
            let entry = listed.iter().find(|f| f["name"] == file.name).expect("file listed in MANIFEST.json");
            assert_eq!((&entry["sha256"], &entry["bytes"]), (&json!(file.sha256), &json!(file.bytes.len())));
            assert_eq!(resp.header("Content-Type"), Some("application/javascript; charset=utf-8"));
            assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
            assert_eq!(resp.header("Cache-Control"), Some("no-cache"));
            assert_eq!(resp.header("Content-Length"), Some(file.bytes.len().to_string().as_str()));
            assert_eq!(resp.header("Content-Encoding"), None);

            let tag = resp.header("ETag").expect("etag").to_string();
            let cached = send(cfg, "GET", file.name, &format!("If-None-Match: {tag}\r\n"));
            assert_eq!((cached.status, cached.body.len()), (304, 0));
            assert_eq!(cached.header("Cache-Control"), Some("no-cache"));

            let head = send(cfg, "HEAD", file.name, "");
            assert_eq!((head.status, head.body.len()), (200, 0));
            assert_eq!(head.header("Content-Length"), Some(file.bytes.len().to_string().as_str()));

            let gz = send(cfg, "GET", file.name, "Accept-Encoding: gzip\r\n");
            assert_eq!((gz.status, gz.header("Content-Encoding")), (200, Some("gzip")));
            assert_eq!(gz.header("Content-Type"), Some("application/javascript; charset=utf-8"));
            assert_eq!(gz.header("Vary"), Some("Accept-Encoding"));
            assert_ne!(gz.header("ETag"), Some(tag.as_str()));
            let mut plain = Vec::new();
            flate2::read::GzDecoder::new(gz.body.as_slice()).read_to_end(&mut plain).unwrap();
            assert!(plain == file.bytes, "{} gzip body does not round-trip", file.name);

            assert_eq!(send(cfg, "GET", &format!("{}?v=1", file.name), "").status, 400);
            assert_eq!(send(cfg, "POST", file.name, "Content-Length: 0\r\n").status, 405);
        }
        // Exact names only: no other upstream file, no manifest or license, no case folding, no nesting.
        let absent = [
            "three.module.js", "three.core.min.js", "LICENSE", "MANIFEST.json", "OrbitControls.js.map",
            "THREE.MODULE.MIN.JS", "orbitcontrols.js", "OrbitControls.js/", "controls/OrbitControls.js",
            "x/../OrbitControls.js", "..%2fOrbitControls.js", "%2e%2e/assets/review_process_ui.js",
        ];
        for name in absent {
            let resp = send(cfg, "GET", name, "");
            assert!(matches!(resp.status, 400 | 404), "{name} -> {}", resp.status);
            assert_ne!(resp.header("Content-Type"), Some("application/javascript; charset=utf-8"), "{name}");
        }
    }
    // No web UI configured: nothing is exposed.
    assert_eq!(send(&WebHostConfig::new(), "GET", "three.module.min.js", "").status, 404);
    assert_eq!(send(&web_index.with_max_web_ui_asset_bytes(1), "GET", "OrbitControls.js", "").status, 503);
}

#[test]
fn web_host_vite_assets_serves_allowlisted_mime_types_and_immutable_cache() {
    let dir = temp_dir("vite-assets-ok");
    let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
    let fonts = assets.join("fonts");
    fs::create_dir_all(&fonts).unwrap();

    let large_js = format!("console.log('{}');\n", "fleet-watch-bundle".repeat(80));
    assert!(large_js.len() >= MIN_COMPRESS_BYTES);
    let png_bytes = &b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".repeat(100)[..];
    let woff2_bytes = b"wOF2\x00\x01\x00\x00";
    let ico_bytes = b"\x00\x00\x01\x00\x01\x00";

    let cases: &[(&str, &[u8], &str)] = &[
        ("model_sheet.js", b"const version = 1;", WEB_UI_CONTENT_TYPE_JS),
        ("index-Ab12Cd34.js", large_js.as_bytes(), WEB_UI_CONTENT_TYPE_JS),
        ("index-Ef56Gh78.css", b"body{color:#fff}", WEB_UI_CONTENT_TYPE_CSS),
        ("logo-1234.svg", b"<svg xmlns='http://www.w3.org/2000/svg'/>", MIME_SVG),
        ("hero-9876.png", png_bytes, MIME_PNG),
        ("fonts/inter-400.woff2", woff2_bytes, WEB_UI_CONTENT_TYPE_WOFF2),
        ("manifest-aaaa.json", br#"{"name":"Fleet Watch"}"#, WEB_UI_CONTENT_TYPE_JSON),
        ("favicon.ico", ico_bytes, WEB_UI_CONTENT_TYPE_ICO),
    ];
    for (rel, bytes, _) in cases {
        fs::write(assets.join(rel), bytes).unwrap();
    }
    // Disallowed file types must fail closed with 403 even if present on disk.
    fs::write(assets.join("secret.txt"), b"nope").unwrap();
    fs::write(assets.join("bundle.js.map"), b"{}").unwrap();
    fs::write(assets.join("embedded.html"), b"<html></html>").unwrap();
    fs::write(assets.join("noext"), b"raw").unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_ui_dir(&dir);

    for name in ["spoof.png", "spoof.svg"] {
        fs::write(assets.join(name), b"<!doctype html><html></html>").unwrap();
        let path = format!("{WEB_UI_ASSETS_PREFIX}{name}");
        let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 400);
        let body: Value = serde_json::from_slice(&resp.body).unwrap();
        assert_eq!(body["error"]["code"], "web_ui_asset_mime_mismatch");
    }

    for (rel, expected_bytes, expected_mime) in cases {
        let expected_cache = match *rel {
            "index-Ab12Cd34.js" | "index-Ef56Gh78.css" => WEB_UI_ASSET_CACHE_CONTROL,
            _ => "no-cache",
        };
        let path = format!("{WEB_UI_ASSETS_PREFIX}{rel}");
        let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 200, "asset {rel} should return 200");
        assert_eq!(resp.header("Content-Type"), Some(*expected_mime));
        assert_eq!(
            resp.header("Cache-Control"),
            Some(expected_cache)
        );
        assert_eq!(resp.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(resp.body, *expected_bytes);
        let tag = resp.header("ETag").expect("asset ETag").to_owned();

        let modified = resp.header("Last-Modified").expect("asset mtime");
        let since = format!("If-Modified-Since: {modified}\r\n");
        for (headers, expected_status) in [
            (since.clone(), 304),
            (format!("{since}If-None-Match: \"stale\"\r\n"), 200),
            (format!("{since}{since}"), 200),
        ] {
            let result = route_with_web_host(
                &http_get(&path, &headers), &snap, &cfg, None, fixed_now(),
            );
            assert_eq!(result.status, expected_status);
            assert_eq!(result.header("Last-Modified"), Some(modified));
            assert_eq!(result.body.is_empty(), expected_status == 304);
        }

        // Matching If-None-Match returns 304 Not Modified with empty body.
        let resp_304 = route_with_web_host(
            &http_get(&path, &format!("If-None-Match: {tag}\r\n")),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_304.status, 304);
        assert!(resp_304.body.is_empty());
        assert_eq!(
            resp_304.header("Cache-Control"),
            Some(expected_cache)
        );
    }

    let js = "/assets/model_sheet.js";
    let first = route_with_web_host(&http_get(js, ""), &snap, &cfg, None, fixed_now());
    let headers = format!("If-None-Match: {}\r\n", first.header("ETag").unwrap());
    fs::write(assets.join("model_sheet.js"), b"const version = 2;").unwrap();
    let upgraded = route_with_web_host(&http_get(js, &headers), &snap, &cfg, None, fixed_now());
    assert_eq!(upgraded.status, 200);
    assert_eq!(upgraded.body, b"const version = 2;");
    assert_ne!(upgraded.header("ETag"), first.header("ETag"));

    // Large text asset (.js) compresses when Accept-Encoding: gzip; binary (.png) stays raw.
    let gz_js = route_with_web_host(
        &http_get("/assets/index-Ab12Cd34.js", "Accept-Encoding: gzip\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(gz_js.status, 200);
    assert_eq!(gz_js.header("Content-Encoding"), Some("gzip"));
    assert_eq!(gz_js.header("Vary"), Some("Accept-Encoding"));
    assert!(gz_js.body.len() < large_js.len());

    let asset = |validator: &str| {
        let headers = format!("Accept-Encoding: zstd\r\nIf-None-Match: {validator}\r\n");
        route_with_web_host(
            &http_get("/assets/index-Ab12Cd34.js", &headers),
            &snap,
            &cfg,
            None,
            fixed_now(),
        )
    };
    let js = asset(gz_js.header("ETag").unwrap());
    assert_eq!(js.status, 200);
    assert_eq!(js.header("Content-Encoding"), Some("zstd"));
    assert_eq!(
        js.header("Content-Length").unwrap(),
        js.body.len().to_string()
    );
    assert_eq!(
        zstd::bulk::decompress(&js.body, large_js.len()).unwrap(),
        large_js.as_bytes()
    );
    assert_eq!(asset(js.header("ETag").unwrap()).status, 304);

    let raw_png = route_with_web_host(
        &http_get("/assets/hero-9876.png", "Accept-Encoding: gzip, zstd\r\n"),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(raw_png.status, 200);
    assert_eq!(raw_png.header("Content-Encoding"), None);
    assert_eq!(raw_png.body, png_bytes);

    // Disallowed extensions return 403.
    for bad in ["secret.txt", "bundle.js.map", "embedded.html", "noext"] {
        let path = format!("{WEB_UI_ASSETS_PREFIX}{bad}");
        let resp = route_with_web_host(&http_get(&path, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 403, "disallowed asset {bad} must be 403");
    }

    // Missing allowlisted asset returns 404.
    let missing = route_with_web_host(
        &http_get("/assets/does-not-exist.js", ""),
        &snap,
        &cfg,
        None,
        fixed_now(),
    );
    assert_eq!(missing.status, 404);

    // Asset exceeding configured max_web_ui_asset_bytes returns 503.
    let tiny_cap_cfg = WebHostConfig::new()
        .with_ui_dir(&dir)
        .with_max_web_ui_asset_bytes(8);
    let too_large = route_with_web_host(
        &http_get("/assets/index-Ef56Gh78.css", ""),
        &snap,
        &tiny_cap_cfg,
        None,
        fixed_now(),
    );
    assert_eq!(too_large.status, 503);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn web_host_vite_assets_rejects_path_traversal_and_unsafe_paths() {
    let dir = temp_dir("vite-assets-traversal");
    let assets = dir.join(WEB_UI_ASSETS_SUBDIR);
    fs::create_dir_all(&assets).unwrap();
    fs::write(dir.join("secret.js"), b"alert('outside assets')").unwrap();
    fs::write(assets.join("ok.js"), b"console.log('ok')").unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let cfg = WebHostConfig::new().with_ui_dir(&dir);

    let oversized = format!("{}.js", "a".repeat(MAX_WEB_UI_ASSET_PATH_LEN));
    let traversal_paths = [
        "/assets/../secret.js".to_owned(),
        "/assets/sub/../../secret.js".to_owned(),
        "/assets/..\\secret.js".to_owned(),
        "/assets/%2e%2e/secret.js".to_owned(),
        "/assets/./ok.js".to_owned(),
        "/assets//ok.js".to_owned(),
        "/assets/ok.js:stream".to_owned(),
        format!("{WEB_UI_ASSETS_PREFIX}{oversized}"),
    ];
    for bad_path in &traversal_paths {
        let resp = route_with_web_host(&http_get(bad_path, ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp.status, 403, "path {bad_path} must be rejected with 403");
    }

    // Empty `/assets/` returns 404.
    let empty = route_with_web_host(&http_get("/assets/", ""), &snap, &cfg, None, fixed_now());
    assert_eq!(empty.status, 404);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn web_host_vite_assets_and_index_reject_symlinks_and_reparse_points() {
    let root = temp_dir("vite-assets-symlink");
    let ui_dir = root.join("dist");
    let assets = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
    let outside = root.join("outside");
    let legacy_index = root.join("legacy-index.html");
    fs::create_dir_all(&assets).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("escaped.js"), b"console.log('escaped')").unwrap();
    fs::write(outside.join(WEB_UI_INDEX_FILENAME), "<html>outside</html>").unwrap();
    fs::write(&legacy_index, "<html>legacy</html>").unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };

    // 1. Redirected subdirectory inside `ui_dir/assets/` must be rejected with 403.
    {
        let _sub_redirect =
            crate::storage::tests::RedirectGuard::new(assets.join("linked"), &outside);
        let cfg = WebHostConfig::new().with_ui_dir(&ui_dir);
        let resp = route_with_web_host(
            &http_get("/assets/linked/escaped.js", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 403);
    }

    // 2. Redirected `ui_dir` itself must fail closed with 403 (never silently fall back to legacy).
    {
        let link_ui_dir = root.join("dist-link");
        let _ui_redirect =
            crate::storage::tests::RedirectGuard::new(link_ui_dir.clone(), &outside);
        let cfg = WebHostConfig::new()
            .with_ui_dir(&link_ui_dir)
            .with_web_ui_index_path(&legacy_index);
        let resp_index =
            route_with_web_host(&http_get("/", ""), &snap, &cfg, None, fixed_now());
        assert_eq!(resp_index.status, 403);
        let resp_asset = route_with_web_host(
            &http_get("/assets/escaped.js", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp_asset.status, 403);
    }

    // 3. Direct file symlink inside `assets/` must be rejected with 403 when OS allows creating it.
    let file_link = assets.join("sym.js");
    #[cfg(unix)]
    let file_link_created =
        std::os::unix::fs::symlink(outside.join("escaped.js"), &file_link).is_ok();
    #[cfg(windows)]
    let file_link_created =
        std::os::windows::fs::symlink_file(outside.join("escaped.js"), &file_link).is_ok();
    if file_link_created {
        let cfg = WebHostConfig::new().with_ui_dir(&ui_dir);
        let resp = route_with_web_host(
            &http_get("/assets/sym.js", ""),
            &snap,
            &cfg,
            None,
            fixed_now(),
        );
        assert_eq!(resp.status, 403);
        let _ = fs::remove_file(&file_link);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn web_host_vite_ui_dir_serves_index_spa_fallback_and_legacy_fallback() {
    let root = temp_dir("vite-fallback");
    let ui_dir = root.join("dist");
    let assets = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
    fs::create_dir_all(&assets).unwrap();

    let vite_html = "<!doctype html><html><body><div id=\"root\">Vite UI</div></body></html>";
    let legacy_html = "<!doctype html><html><body>Legacy Single-File UI</body></html>";
    let legacy_path = root.join("legacy.html");
    fs::write(&legacy_path, legacy_html).unwrap();

    let (status, providers) = (json!({}), json!({}));
    let snap = Snapshot {
        status: &status.into(),
        providers: &providers,
    };
    let token = BearerToken::new("0123456789abcdef0123456789abcdef").unwrap();

    // 1. When `ui_dir` has no `index.html`, `GET /` falls back to legacy single-file `index.html`.
    let fallback_cfg = WebHostConfig::new()
        .with_ui_dir(&ui_dir)
        .with_web_ui_index_path(&legacy_path);
    let resp_fb =
        route_with_web_host(&http_get("/", ""), &snap, &fallback_cfg, None, fixed_now());
    assert_eq!(resp_fb.status, 200);
    assert_eq!(resp_fb.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
    assert_eq!(String::from_utf8(resp_fb.body).unwrap(), legacy_html);

    // 2. Once `ui_dir/index.html` exists, `GET /` and SPA routes serve the Vite bundle `index.html`.
    fs::write(ui_dir.join(WEB_UI_INDEX_FILENAME), vite_html).unwrap();
    let resp_vite =
        route_with_web_host(&http_get("/", ""), &snap, &fallback_cfg, None, fixed_now());
    assert_eq!(resp_vite.status, 200);
    assert_eq!(resp_vite.header("Cache-Control"), Some(WEB_UI_INDEX_CACHE_CONTROL));
    assert_eq!(String::from_utf8(resp_vite.body).unwrap(), vite_html);

    // SPA client-side routes fall back to `index.html` (and set session cookie when token is active).
    let resp_spa = route_with_web_host(
        &http_get("/threads/abc?tab=logs", ""),
        &snap,
        &fallback_cfg,
        Some(&token),
        fixed_now(),
    );
    assert_eq!(resp_spa.status, 200);
    assert_eq!(
        resp_spa.header("Cache-Control"),
        Some(WEB_UI_INDEX_AUTH_CACHE_CONTROL)
    );
    assert!(resp_spa.header("Set-Cookie").is_some());
    assert_eq!(String::from_utf8(resp_spa.body).unwrap(), vite_html);

    // Unknown API/v1/download/file-extension paths stay 404 (never fall back to HTML).
    for non_spa in ["/api/nonexistent", "/v1/nonexistent", "/missing.js", "/robots.txt"] {
        let resp =
            route_with_web_host(&http_get(non_spa, ""), &snap, &fallback_cfg, None, fixed_now());
        assert_eq!(resp.status, 404, "{non_spa} must stay 404");
    }

    // 3. Legacy-only config (no `ui_dir`) keeps exact backward-compatible behavior.
    let legacy_only = WebHostConfig::new().with_web_ui_index_path(&legacy_path);
    let resp_legacy =
        route_with_web_host(&http_get("/", ""), &snap, &legacy_only, None, fixed_now());
    assert_eq!(resp_legacy.status, 200);
    assert_eq!(String::from_utf8(resp_legacy.body).unwrap(), legacy_html);
    let resp_no_assets = route_with_web_host(
        &http_get("/assets/app.js", ""),
        &snap,
        &legacy_only,
        None,
        fixed_now(),
    );
    assert_eq!(resp_no_assets.status, 404);
    let resp_no_spa =
        route_with_web_host(&http_get("/settings", ""), &snap, &legacy_only, None, fixed_now());
    assert_eq!(resp_no_spa.status, 404);

    let _ = fs::remove_dir_all(&root);
}
