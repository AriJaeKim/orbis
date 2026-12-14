//! Android APK download and manifest responses.

use super::*;

pub(super) fn sanitize_apk_filename(raw: &str) -> String {
    let trimmed = raw.trim();
    let valid = !trimmed.is_empty()
        && trimmed.len() <= 128
        && !trimmed.contains("..")
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && trimmed.to_ascii_lowercase().ends_with(".apk");
    if valid {
        trimmed.to_owned()
    } else {
        DEFAULT_APK_DOWNLOAD_FILENAME.to_owned()
    }
}

pub(super) fn configured_apk_basename(path: &Path) -> Option<String> {
    let raw = path.file_name()?.to_str()?;
    let sanitized = sanitize_apk_filename(raw);
    if sanitized == raw {
        Some(sanitized)
    } else {
        None
    }
}

pub(super) fn read_bounded_regular_file(
    path: &Path,
    max_bytes: usize,
    not_found_code: &'static str,
    forbidden_code: &'static str,
    read_failed_code: &'static str,
    too_large_code: &'static str,
) -> Result<(Vec<u8>, fs::Metadata), Response> {
    if let Err(err) = validate_regular_file_path(path) {
        return Err(if err.kind() == io::ErrorKind::NotFound {
            error(404, not_found_code)
        } else {
            error(403, forbidden_code)
        });
    }
    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    let (file, metadata) = match regular(path, &mut open_opts) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(error(404, not_found_code));
        }
        Err(_) => return Err(error(403, forbidden_code)),
    };
    let mut body = Vec::new();
    if file
        .take((max_bytes.saturating_add(1)) as u64)
        .read_to_end(&mut body)
        .is_err()
    {
        return Err(error(500, read_failed_code));
    }
    if body.len() > max_bytes {
        return Err(error(503, too_large_code));
    }
    Ok((body, metadata))
}

/// Handle `GET /download/fleet-watch.apk` (or `HEAD`) with strict regular-file,
/// no-reparse, zero-traversal, and bounded-size checks. Returns `404` when
/// unconfigured or missing.
pub fn respond_apk_download(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    respond_apk_download_for_filename(None, query, config)
}

/// Handle `GET /download/<filename>` (or `HEAD`) for either `fleet-watch.apk`
/// or the exact sanitized basename of `apk_download_path`, rejecting other
/// filenames and traversal attempts with `404`.
pub fn respond_apk_download_for_filename(
    requested_filename: Option<&str>,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "apk_not_found");
    };
    let Some(path) = cfg.apk_download_path.as_deref() else {
        return error(404, "apk_not_found");
    };
    let safe_name = match requested_filename {
        None => sanitize_apk_filename(&cfg.apk_download_filename),
        Some(req_name) => {
            if sanitize_apk_filename(req_name) != req_name {
                return error(404, "apk_not_found");
            }
            if req_name == DEFAULT_APK_DOWNLOAD_FILENAME {
                sanitize_apk_filename(&cfg.apk_download_filename)
            } else if configured_apk_basename(path).as_deref() == Some(req_name) {
                req_name.to_owned()
            } else {
                return error(404, "apk_not_found");
            }
        }
    };
    let (body, _) = match read_bounded_regular_file(
        path,
        cfg.max_apk_bytes,
        "apk_not_found",
        "apk_forbidden",
        "apk_read_failed",
        "apk_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let headers = vec![
        (
            "Cache-Control",
            "no-cache, no-store, must-revalidate, max-age=0".into(),
        ),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        (
            "Content-Type",
            "application/vnd.android.package-archive".into(),
        ),
        (
            "Content-Disposition",
            format!("attachment; filename=\"{safe_name}\""),
        ),
        ("Content-Length", body.len().to_string()),
    ];
    Response {
        status: 200,
        headers,
        body,
    }
}

/// Handle `GET /download/fleet-watch.json` (or `HEAD`) by reading the sibling
/// `fleet-watch.json` next to `apk_download_path` with strict regular-file,
/// no-reparse, zero-traversal, and bounded-size checks.
pub fn respond_apk_manifest(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "apk_manifest_not_found");
    };
    let Some(apk_path) = cfg.apk_download_path.as_deref() else {
        return error(404, "apk_manifest_not_found");
    };
    let Some(parent) = apk_path.parent() else {
        return error(404, "apk_manifest_not_found");
    };
    let manifest_path = parent.join(APK_MANIFEST_FILENAME);
    let (body, _) = match read_bounded_regular_file(
        &manifest_path,
        MAX_APK_MANIFEST_BYTES,
        "apk_manifest_not_found",
        "apk_manifest_forbidden",
        "apk_manifest_read_failed",
        "apk_manifest_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let headers = vec![
        ("Cache-Control", "no-store".into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", "application/json; charset=utf-8".into()),
        ("Content-Length", body.len().to_string()),
    ];
    Response {
        status: 200,
        headers,
        body,
    }
}
