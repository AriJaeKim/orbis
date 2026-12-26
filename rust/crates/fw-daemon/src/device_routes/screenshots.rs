/// Handle `POST /v1/devices/{id}/screenshot` with an injectable backend and explicit output directory.
pub fn respond_screenshot_with_backend(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    uploads_dir: &Path,
    backend: &dyn DeviceBackend,
    now: DateTime<Utc>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if let Err(code) = validate_device_id(device_id) {
        return error(400, code);
    }
    let parsed = match parse_optional_json::<ScreenshotBody>(body, MAX_DEVICE_BODY_BYTES) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let platform = match infer_platform(
        device_id,
        parsed.as_ref().and_then(|b| b.platform.as_deref()),
    ) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    if uploads_dir.as_os_str().is_empty() || has_parent_dir_component(uploads_dir) {
        return error(403, "uploads_forbidden");
    }
    if ensure_dir_no_reparse(uploads_dir).is_err() {
        return error(403, "uploads_forbidden");
    }
    let png_bytes = match backend.screenshot(device_id, platform) {
        Ok(bytes) => bytes,
        Err(err) => return map_backend_error(err),
    };
    if !is_valid_png(&png_bytes) {
        return error(502, "invalid_device_screenshot");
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
    let url = path_to_file_url(&saved);
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "device_id": device_id,
            "platform": platform.as_str(),
            "upload_id": upload_id,
            "path": path_str,
            "url": url,
            "mime": "image/png",
            "bytes": byte_len,
        }),
    )
}

/// Handle `POST /v1/devices/{id}/action` using the production system backend.
pub fn respond_action(device_id: &str, query: Option<&str>, body: &[u8]) -> Response {
    respond_action_with_backend(device_id, query, body, &SystemDeviceBackend)
}

/// Handle `POST /v1/devices/{id}/action` with an injectable backend.
pub fn respond_action_with_backend(
    device_id: &str,
    query: Option<&str>,
    body: &[u8],
    backend: &dyn DeviceBackend,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    if let Err(code) = validate_device_id(device_id) {
        return error(400, code);
    }
    if body.is_empty() {
        return error(400, "empty_body");
    }
    let req = match parse_optional_json::<ActionBody>(body, MAX_DEVICE_BODY_BYTES) {
        Ok(Some(v)) => v,
        Ok(None) => return error(400, "empty_body"),
        Err(resp) => return resp,
    };
    let platform = match infer_platform(device_id, req.platform.as_deref()) {
        Ok(p) => p,
        Err(code) => return error(400, code),
    };
    let action = match validate_action_body(&req) {
        Ok(a) => a,
        Err(code) => return error(400, code),
    };
    if let Err(err) = backend.perform_action(device_id, platform, &action) {
        return map_backend_error(err);
    }
    json_response(
        200,
        &json!({
            "ok": true,
            "schema_version": SCHEMA_VERSION,
            "device_id": device_id,
            "platform": platform.as_str(),
            "action": action.kind(),
        }),
    )
}
