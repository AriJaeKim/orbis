impl PreviewCaptureBackend for HeadlessBrowserBackend {
    fn browser_info(&self) -> Option<BrowserBinary> {
        find_headless_browser()
    }

    fn capture_png(
        &self,
        url: &str,
        width: u32,
        height: u32,
    ) -> Result<Vec<u8>, PreviewCaptureError> {
        let Some(browser) = find_headless_browser() else {
            return Err(PreviewCaptureError::BrowserUnavailable);
        };
        let resolver_rules = pinned_resolver_rules(url)?;
        let tag = nonce().map_err(|_| PreviewCaptureError::CaptureFailed)?;
        let run_dir = std::env::temp_dir().join(format!("fw-preview-{}", &tag[..16]));
        let profile_dir = run_dir.join("profile");
        let output_png = run_dir.join("capture.png");
        if std::fs::create_dir_all(&profile_dir).is_err() {
            return Err(PreviewCaptureError::CaptureFailed);
        }

        let mut args =
            build_headless_screenshot_args(url, width, height, &profile_dir, &output_png);
        args.insert(0, resolver_rules);
        if browser.name == "chrome-headless-shell" {
            args.retain(|a| a != "--headless=new");
        }
        let mut command =
            fw_core::child_env::command(&browser.path, fw_core::child_env::Child::Tool);
        command
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let (outcome, survivors) = run_browser_tree(&mut command, SCREENSHOT_TIMEOUT);
        if let Some(note) = survivors.note() {
            eprintln!("preview browser cleanup: {note}");
        }
        let capture_result =
            outcome.and_then(
                |()| match crate::storage::read(&output_png, MAX_PNG_BYTES) {
                    Ok(bytes) if is_valid_png(&bytes) => Ok(bytes),
                    Ok(_) => Err(PreviewCaptureError::InvalidPng),
                    Err(_) => Err(PreviewCaptureError::CaptureFailed),
                },
            );

        let _ = std::fs::remove_dir_all(&run_dir);
        capture_result
    }
}

/// Runs the browser to completion or `timeout`, then kills whatever is left of its tree.
fn run_browser_tree(
    command: &mut Command,
    timeout: Duration,
) -> (Result<(), PreviewCaptureError>, Survivors) {
    let Ok(mut guard) = ChildGuard::spawn_in_tree(command) else {
        return (Err(PreviewCaptureError::CaptureFailed), Survivors::None);
    };
    let start = Instant::now();
    let outcome = loop {
        match guard.try_wait_exited() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(_)) => break Err(PreviewCaptureError::CaptureFailed),
            Ok(None) if start.elapsed() < timeout => std::thread::sleep(BROWSER_POLL_INTERVAL),
            _ => break Err(PreviewCaptureError::Timeout),
        }
    };
    (outcome, guard.kill_and_report())
}

pub(crate) fn parse_json_body<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Response> {
    if body.is_empty() {
        return Err(error(400, "empty_body"));
    }
    if body.len() > MAX_PREVIEW_BODY_BYTES {
        return Err(error(413, "payload_too_large"));
    }
    let val = parse_strict(
        body,
        Limits {
            max_bytes: MAX_PREVIEW_BODY_BYTES,
            ..Limits::default()
        },
    )
    .map_err(|_| error(400, "invalid_json"))?;
    serde_json::from_value(val).map_err(|_| error(400, "invalid_request"))
}

pub(crate) fn parse_optional_json_body<T: for<'de> Deserialize<'de>>(
    body: &[u8],
) -> Result<Option<T>, Response> {
    if body.is_empty() {
        return Ok(None);
    }
    parse_json_body(body).map(Some)
}

fn map_capture_error(err: PreviewCaptureError) -> Response {
    match err {
        PreviewCaptureError::BrowserUnavailable => error(503, "preview_browser_unavailable"),
        PreviewCaptureError::Timeout => error(504, "preview_screenshot_timeout"),
        PreviewCaptureError::CaptureFailed => error(502, "preview_screenshot_failed"),
        PreviewCaptureError::InvalidPng => error(502, "invalid_preview_screenshot"),
        PreviewCaptureError::Blocked(block) => error(400, block.code()),
    }
}

fn map_save_error(err: ImageAttachmentError) -> Response {
    match err {
        ImageAttachmentError::TooLarge => error(413, "payload_too_large"),
        ImageAttachmentError::UnsafePath(_) => error(403, "uploads_forbidden"),
        ImageAttachmentError::Io(_) => error(500, "screenshot_write_failed"),
        _ => error(500, "screenshot_write_failed"),
    }
}

/// Handle `GET /v1/preview/status` using the production headless browser probe.
pub fn respond_status(query: Option<&str>, store: &PreviewSessionStore) -> Response {
    respond_status_with_backend(query, store, &HeadlessBrowserBackend)
}

/// Handle `GET /v1/preview/status` with an injectable capture backend.
pub fn respond_status_with_backend(
    query: Option<&str>,
    store: &PreviewSessionStore,
    backend: &dyn PreviewCaptureBackend,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let session = store.snapshot();
    let browser = backend.browser_info();
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "active": session.active,
            "url": session.url,
            "opened_at": session.opened_at,
            "viewport": {
                "width": session.viewport_width,
                "height": session.viewport_height,
            },
            "browser_available": browser.is_some(),
            "browser_name": browser.as_ref().map(|b| b.name),
            "last_screenshot_upload_id": session.last_screenshot_upload_id,
            "last_screenshot_path": session.last_screenshot_path,
            "last_screenshot_url": session.last_screenshot_url,
            "last_screenshot_at": session.last_screenshot_at,
        }),
    )
}

/// Handle `POST /v1/preview/open`.
pub fn respond_open(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_json_body::<PreviewOpenBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let url = match validate_preview_url(&req.url) {
        Ok(u) => u,
        Err(code) => return error(400, code),
    };
    let width = match validate_viewport_dim(req.width) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let height = match validate_viewport_dim(req.height) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let session = store.open(url, width, height, now);
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "active": session.active,
            "url": session.url,
            "opened_at": session.opened_at,
            "viewport": {
                "width": session.viewport_width,
                "height": session.viewport_height,
            },
        }),
    )
}

/// Handle `POST /v1/preview/screenshot` using the production headless browser backend.
pub fn respond_screenshot(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    web_host: Option<&dyn UploadConfig>,
    daemon_dir: Option<&Path>,
    now: DateTime<Utc>,
) -> Response {
    let dir = resolve_screenshot_dir(web_host, daemon_dir, "fleet-watch-preview-screenshots");
    respond_screenshot_with_backend(query, body, store, &dir, &HeadlessBrowserBackend, now)
}

/// Handle `POST /v1/preview/screenshot` with an injectable backend and explicit output directory.
pub fn respond_screenshot_with_backend(
    query: Option<&str>,
    body: &[u8],
    store: &PreviewSessionStore,
    uploads_dir: &Path,
    backend: &dyn PreviewCaptureBackend,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_optional_json_body::<PreviewScreenshotBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let current = store.snapshot();
    let requested = req.as_ref().and_then(|r| r.url.as_deref());
    let Some(raw_url) = requested.or(current.url.as_deref()) else {
        return error(400, "no_active_preview_url");
    };
    let target_url = match validate_preview_url(raw_url) {
        Ok(u) => u,
        Err(code) => return error(400, code),
    };
    let width = match validate_viewport_dim(req.as_ref().and_then(|r| r.width)) {
        Ok(Some(w)) => w,
        Ok(None) => current.viewport_width,
        Err(code) => return error(400, code),
    };
    let height = match validate_viewport_dim(req.as_ref().and_then(|r| r.height)) {
        Ok(Some(h)) => h,
        Ok(None) => current.viewport_height,
        Err(code) => return error(400, code),
    };
    if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
        return error(403, "uploads_forbidden");
    }
    if ensure_dir_no_reparse(uploads_dir).is_err() {
        return error(403, "uploads_forbidden");
    }
    let png_bytes = match backend.capture_png(&target_url, width, height) {
        Ok(bytes) => bytes,
        Err(err) => return map_capture_error(err),
    };
    if !is_valid_png(&png_bytes) {
        return error(502, "invalid_preview_screenshot");
    }
    let byte_len = png_bytes.len();
    let saved = match save_decoded_attachment(uploads_dir, "png", &png_bytes, now) {
        Ok(path) => path,
        Err(err) => return map_save_error(err),
    };
    let upload_id = saved
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let path_str = saved.to_string_lossy().into_owned();
    let screenshot_url = path_to_file_url(&saved);
    store.record_screenshot(PreviewScreenshotRecord {
        url: target_url.clone(),
        width,
        height,
        upload_id: upload_id.clone(),
        path: path_str.clone(),
        screenshot_url: screenshot_url.clone(),
        captured_at: now,
    });
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "url": target_url,
            "upload_id": upload_id,
            "path": path_str,
            "screenshot_url": screenshot_url,
            "mime": "image/png",
            "bytes": byte_len,
            "viewport": {
                "width": width,
                "height": height,
            },
        }),
    )
}
