//! Web UI `index.html` caching and static asset serving.

use super::*;

const DEMO_MARKER: &[u8] = br#" data-fw-demo-mode="true" data-fw-demo-daemon="true""#;

pub(super) fn clear_web_ui_index_cache(cfg: &WebHostConfig) {
    let mut guard = cfg
        .index_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.entry = None;
}

fn cached_index(
    cfg: &WebHostConfig,
    path: &Path,
    mtime: SystemTime,
    len: u64,
) -> Option<Arc<CachedWebUiIndex>> {
    let mut guard = cfg
        .index_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(entry) = guard.entry.as_ref()
        && entry.demo_mode == cfg.demo_mode
        && entry.path == path
        && entry.raw_bytes.len() <= cfg.max_web_ui_bytes
        // Compaction can make the cached body smaller than the marked source.
        && (!cfg.demo_mode || len.saturating_add(DEMO_MARKER.len() as u64) <= cfg.max_web_ui_bytes as u64)
        && entry.mtime == mtime
        && entry.len == len
        && AssetStamp::all_current(&entry.asset_stamps)
    {
        let hit = Arc::clone(entry);
        guard.hits = guard.hits.saturating_add(1);
        return Some(hit);
    }
    None
}

fn load_web_ui_index(cfg: &WebHostConfig) -> Result<Arc<CachedWebUiIndex>, Response> {
    // An explicit overlay must pass the disk checks, even when it disappears.
    if cfg.ui_dir.is_some() || cfg.web_ui_index_path.is_some() {
        return load_or_cache_web_ui_index(cfg, &resolve_web_ui_index_path(cfg)?);
    }
    if !cfg.has_web_ui() {
        return Err(error(404, "not_found"));
    }
    load_embedded_index(cfg)
}

fn load_embedded_index(cfg: &WebHostConfig) -> Result<Arc<CachedWebUiIndex>, Response> {
    let bytes = embedded_assets::EMBEDDED_WEB_UI_INDEX;
    if bytes.len() > cfg.max_web_ui_bytes {
        return Err(error(503, "web_ui_too_large"));
    }
    // An empty cache key cannot match a validated regular file. Never open it.
    let key = Path::new("");
    let mtime = SystemTime::UNIX_EPOCH;
    if let Some(hit) = cached_index(cfg, key, mtime, bytes.len() as u64) {
        return Ok(hit);
    }
    prepare_web_ui_index(cfg, key, bytes.to_vec(), Some(mtime))
}

pub(super) fn load_or_cache_web_ui_index(
    cfg: &WebHostConfig,
    path: &Path,
) -> Result<Arc<CachedWebUiIndex>, Response> {
    if let Err(err) = validate_regular_file_path(path) {
        clear_web_ui_index_cache(cfg);
        return Err(if err.kind() == io::ErrorKind::NotFound {
            error(404, "not_found")
        } else {
            error(403, "web_ui_forbidden")
        });
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            clear_web_ui_index_cache(cfg);
            return Err(error(404, "not_found"));
        }
        Err(_) => {
            clear_web_ui_index_cache(cfg);
            return Err(error(403, "web_ui_forbidden"));
        }
    };
    if is_reparse_or_symlink(&meta) || !meta.is_file() {
        clear_web_ui_index_cache(cfg);
        return Err(error(403, "web_ui_forbidden"));
    }
    let max_bytes = cfg.max_web_ui_bytes;
    let disk_len = meta.len();
    if disk_len > max_bytes as u64 {
        clear_web_ui_index_cache(cfg);
        return Err(error(503, "web_ui_too_large"));
    }
    let disk_mtime = meta.modified().ok();
    if let Some(hit) = disk_mtime.and_then(|mtime| cached_index(cfg, path, mtime, disk_len)) {
        return Ok(hit);
    }

    let mut open_opts = OpenOptions::new();
    open_opts.read(true);
    let (file, file_meta) = match regular(path, &mut open_opts) {
        Ok(pair) => pair,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            clear_web_ui_index_cache(cfg);
            return Err(error(404, "not_found"));
        }
        Err(_) => {
            clear_web_ui_index_cache(cfg);
            return Err(error(403, "web_ui_forbidden"));
        }
    };
    let mut raw = Vec::new();
    if file
        .take((max_bytes.saturating_add(1)) as u64)
        .read_to_end(&mut raw)
        .is_err()
    {
        return Err(error(500, "web_ui_read_failed"));
    }
    if raw.len() > max_bytes {
        clear_web_ui_index_cache(cfg);
        return Err(error(503, "web_ui_too_large"));
    }

    let cache_mtime = file_meta.modified().ok().or(disk_mtime)
        .filter(|_| raw.len() as u64 == file_meta.len());
    prepare_web_ui_index(cfg, path, raw, cache_mtime)
}

fn prepare_web_ui_index(
    cfg: &WebHostConfig,
    path: &Path,
    mut raw: Vec<u8>,
    cache_mtime: Option<SystemTime>,
) -> Result<Arc<CachedWebUiIndex>, Response> {
    let max_bytes = cfg.max_web_ui_bytes;
    let actual_len = raw.len() as u64;
    // Mark the document before hashing/compression and before any startup script runs.
    if cfg.demo_mode {
        let Some(start) = raw.windows(5).position(|w| w.eq_ignore_ascii_case(b"<html")) else {
            return Err(error(500, "web_ui_missing_html"));
        };
        let marker = DEMO_MARKER;
        if raw.len().saturating_add(marker.len()) > max_bytes {
            return Err(error(503, "web_ui_too_large"));
        }
        raw.splice(start + 5..start + 5, marker.iter().copied());
    }
    // Only legacy dashboards need the fallback controls in General.
    if cfg.ui_dir.is_none()
        && let Ok(html) = std::str::from_utf8(&raw)
        && !html.contains(r#"id="fwPhoneSettingsGroup""#)
        && let Some(start) = html.find(" id=\"settingsPageGeneral\"")
        && let Some(end) = html[start..].find('>')
    {
        let panel = include_bytes!("../phone_settings.html");
        if raw.len().saturating_add(panel.len()) > max_bytes {
            clear_web_ui_index_cache(cfg);
            return Err(error(503, "web_ui_too_large"));
        }
        let insert_at = start + end + 1;
        raw.splice(insert_at..insert_at, panel.iter().copied());
    }

    let mut asset_stamps = boot::compile(cfg, &mut raw);
    asset_stamps.extend(asset_versions::add_versions(cfg, &mut raw));
    let tag = etag(&raw);
    let raw_bytes: Arc<[u8]> = Arc::from(raw);
    let entry = Arc::new(CachedWebUiIndex {
        demo_mode: cfg.demo_mode,
        path: path.to_path_buf(),
        mtime: cache_mtime.unwrap_or(SystemTime::UNIX_EPOCH),
        len: actual_len,
        raw_bytes,
        gzip: OnceLock::new(),
        zstd: OnceLock::new(),
        etag: tag,
        asset_stamps,
    });
    let mut guard = cfg
        .index_cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.misses = guard.misses.saturating_add(1);
    if cache_mtime.is_some() {
        guard.entry = Some(Arc::clone(&entry));
    } else {
        guard.entry = None;
    }
    Ok(entry)
}

pub(super) fn resolve_web_ui_index_path(cfg: &WebHostConfig) -> Result<PathBuf, Response> {
    if let Some(ui_dir) = cfg.ui_dir.as_deref() {
        match validate_dir_path(ui_dir) {
            Ok(()) => {
                let candidate = ui_dir.join(WEB_UI_INDEX_FILENAME);
                match validate_regular_file_path(&candidate) {
                    Ok(()) => {
                        let Ok(canon_root) = fs::canonicalize(ui_dir) else {
                            return Err(error(403, "web_ui_forbidden"));
                        };
                        let Ok(canon_index) = fs::canonicalize(&candidate) else {
                            return Err(error(403, "web_ui_forbidden"));
                        };
                        if !canon_index.starts_with(&canon_root) {
                            return Err(error(403, "web_ui_forbidden"));
                        }
                        return Ok(candidate);
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        if let Some(legacy) = cfg.web_ui_index_path.as_deref() {
                            return Ok(legacy.to_path_buf());
                        }
                        return Err(error(404, "not_found"));
                    }
                    Err(_) => return Err(error(403, "web_ui_forbidden")),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Some(legacy) = cfg.web_ui_index_path.as_deref() {
                    return Ok(legacy.to_path_buf());
                }
                return Err(error(404, "not_found"));
            }
            Err(_) => return Err(error(403, "web_ui_forbidden")),
        }
    }
    if let Some(path) = cfg.web_ui_index_path.as_deref() {
        return Ok(path.to_path_buf());
    }
    Err(error(404, "not_found"))
}

pub(super) fn serve_web_ui_index_response(
    cfg: &WebHostConfig,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    let cached = match load_web_ui_index(cfg) {
        Ok(entry) => entry,
        Err(resp) => return resp,
    };
    let cache_control = if token.is_some() {
        WEB_UI_INDEX_AUTH_CACHE_CONTROL
    } else {
        WEB_UI_INDEX_CACHE_CONTROL
    };
    let variant = negotiate(accept_encoding, cached.raw_bytes.len()).and_then(|coding| {
        let (bytes, tag) = cached.encoded(coding)?;
        Some((bytes.as_slice(), tag, Some(coding)))
    });
    let (bytes, tag, coding) = variant.unwrap_or((&cached.raw_bytes, &cached.etag, None));
    let csp = boot::CSP;
    let session_cookie = token.filter(|t| t.issues_browser_bearer()).map(|tok| {
        let secure = if secure_cookie { "; Secure" } else { "" };
        ("Set-Cookie", format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/{secure}",
            tok.session_cookie(), tok.legacy_browser_cookie()
        ))
    });
    if if_none_match.is_some_and(|h| none_match(h, tag)) {
        let mut headers = vec![
            ("Cache-Control", cache_control.into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("X-Frame-Options", "DENY".into()),
            ("Referrer-Policy", "no-referrer".into()),
            ("Content-Security-Policy", csp.into()),
            ("Connection", "close".into()),
            ("Vary", "Accept-Encoding".into()),
            ("ETag", tag.clone()),
        ];
        headers.extend(session_cookie);
        return Response {
            status: 304,
            headers,
            body: Vec::new(),
        };
    }
    let body = bytes.to_vec();
    let mut headers = vec![
        ("Cache-Control", cache_control.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("X-Frame-Options", "DENY".into()),
        ("Referrer-Policy", "no-referrer".into()),
        ("Content-Security-Policy", csp.into()),
        ("Connection", "close".into()),
        ("Content-Type", WEB_UI_CONTENT_TYPE_HTML.into()),
        ("Vary", "Accept-Encoding".into()),
        ("ETag", tag.clone()),
        ("Content-Length", body.len().to_string()),
    ];
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    headers.extend(session_cookie);
    Response {
        status: 200,
        headers,
        body,
    }
}

/// Handle `GET /` (or `HEAD /`).
///
/// Serves the configured Vite/Tauri `<ui_dir>/index.html` or falls back to the legacy
/// single-file `web_ui_index_path` with `Content-Type: text/html; charset=utf-8`,
/// `ETag`, and `Cache-Control: no-cache`, enforcing strict regular-file, no-reparse,
/// zero-traversal, and bounded-size checks. Only an enabled dashboard or demo
/// without disk paths can use the embedded page. Disabled hosts return 404.
pub fn respond_web_ui_index(query: Option<&str>, config: Option<&WebHostConfig>) -> Response {
    respond_web_ui_index_with_token(query, config, None, None, None, false)
}

/// Handle `GET /` (or `HEAD /`) with optional daemon [`BearerToken`], `Accept-Encoding`,
/// and `If-None-Match` conditional revalidation.
///
/// Uses an mtime+size-keyed in-memory cache of raw bytes and lazily encoded variants with individual ETags.
/// Returns `304 Not Modified` with an empty body when `if_none_match` matches the current `ETag`.
/// When `token` is configured, sets the environment-specific HttpOnly session cookie
/// and `Cache-Control: private, no-cache` so same-origin browser requests authenticate cleanly and
/// revalidate via `ETag` / `304 Not Modified` without shared proxy caching. Eligible responses include
/// `Vary: Accept-Encoding`, and updated `Content-Length`.
pub(crate) fn respond_web_ui_index_with_token(
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    if query.is_some_and(|q| {
        !q.is_empty() && !q.split('&').all(|p| crate::demo::is_demo_query(Some(p)))
    }) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    serve_web_ui_index_response(cfg, token, accept_encoding, if_none_match, secure_cookie)
}

/// Handle SPA client-side fallback routes (e.g. `GET /settings`, `GET /threads/abc`)
/// when `ui_dir` is configured, serving `index.html` with `Cache-Control: no-cache`
/// (or `private, no-cache` when setting the session cookie).
pub(crate) fn respond_web_ui_spa_fallback_with_token(
    config: Option<&WebHostConfig>,
    token: Option<&BearerToken>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    secure_cookie: bool,
) -> Response {
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    if cfg.ui_dir.is_none() {
        return error(404, "not_found");
    }
    serve_web_ui_index_response(cfg, token, accept_encoding, if_none_match, secure_cookie)
}

/// Returns `true` when `path` is eligible for SPA `index.html` fallback while `ui_dir`
/// is enabled. API, download, asset, health, traversal, and file-extension paths are
/// strictly excluded so missing endpoints and files continue returning `404`.
pub(crate) fn is_spa_fallback_path(path: &str) -> bool {
    if !path.starts_with('/') || path == WEB_UI_INDEX_PATH {
        return false;
    }
    if path == HEALTHZ_PATH
        || path == "/v1"
        || path.starts_with("/v1/")
        || path == "/api"
        || path.starts_with("/api/")
        || path == "/download"
        || path.starts_with(APK_DOWNLOAD_PREFIX)
        || path == "/assets"
        || path.starts_with(WEB_UI_ASSETS_PREFIX)
        || path == "/vendor/three"
        || path.starts_with(WEB_UI_VENDOR_THREE_PREFIX)
    {
        return false;
    }
    if path.contains("..")
        || path.contains('\\')
        || path.contains('%')
        || path.bytes().any(|b| b.is_ascii_control() || b == b'\0')
    {
        return false;
    }
    let trimmed = path.trim_end_matches('/');
    let last_segment = trimmed.rsplit('/').next().unwrap_or_default();
    !last_segment.is_empty() && !last_segment.contains('.')
}

/// Map an asset filename extension to an allowlisted MIME type and whether gzip
/// compression is beneficial for payloads at or above [`MIN_COMPRESS_BYTES`].
pub(super) fn web_ui_asset_mime_type(path: &Path) -> Option<(&'static str, bool)> {
    let ext = path.extension()?.to_str()?;
    match ext.to_ascii_lowercase().as_str() {
        "js" => Some((WEB_UI_CONTENT_TYPE_JS, true)),
        "css" => Some((WEB_UI_CONTENT_TYPE_CSS, true)),
        "svg" => Some((MIME_SVG, true)),
        "png" => Some((MIME_PNG, false)),
        "woff2" => Some((WEB_UI_CONTENT_TYPE_WOFF2, false)),
        "json" => Some((WEB_UI_CONTENT_TYPE_JSON, true)),
        "ico" => Some((WEB_UI_CONTENT_TYPE_ICO, false)),
        _ => None,
    }
}

/// Validate a relative path under `/assets/*` and return safe path segments.
/// Rejects empty paths, oversized paths, traversal (`..`, `.`), backslashes,
/// percent-encoding, drive/ADS colons, control characters, and unsafe bytes.
pub(super) fn parse_safe_asset_segments(rel_path: &str) -> Option<Vec<&str>> {
    if rel_path.is_empty()
        || rel_path.len() > MAX_WEB_UI_ASSET_PATH_LEN
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('%')
        || rel_path.contains(':')
        || rel_path.bytes().any(|b| b.is_ascii_control() || b == b'\0')
    {
        return None;
    }
    let mut segments = Vec::new();
    for seg in rel_path.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || !seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        {
            return None;
        }
        segments.push(seg);
    }
    (!segments.is_empty()).then_some(segments)
}

/// Handle `GET /assets/*` (or `HEAD /assets/*`) for built Vite/Tauri static assets
/// inside the configured `ui_dir`.
///
/// Enforces strict relative path validation, allowlisted MIME types (`.js`, `.css`,
/// `.svg`, `.png`, `.woff2`, `.json`, `.ico`), zero symlinks/reparse points, canonical
/// path containment inside `ui_dir/assets`, bounded file size, and
/// revalidation for stable filenames. Only Vite fingerprinted bundles and requests whose
/// `?v=` names the current content are immutable.
pub fn respond_web_ui_asset(
    rel_path: &str,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
) -> Response {
    respond_web_ui_asset_conditional(rel_path, query, config, accept_encoding, if_none_match, None)
}

mod asset_cache;
mod asset_versions;
mod boot;
mod bundles;
mod embedded_assets;
mod embedded_bundles;
mod index_variants;
mod manifest;
pub(super) use manifest::CachedManifest;
pub(super) use asset_versions::AssetStamp;
use embedded_bundles::embedded_assets;

fn respond_embedded_web_ui_asset(
    rel_path: &str,
    version: Option<&str>,
    cfg: &WebHostConfig,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
) -> Option<Response> {
    if !cfg.has_web_ui() {
        return None;
    }
    let (_, content_type, raw) = embedded_assets()
        .find(|(path, _, _)| *path == rel_path)?;
    if raw.len() > cfg.max_web_ui_asset_bytes {
        return Some(error(503, "web_ui_asset_too_large"));
    }
    let variant = asset_cache::representation(raw, negotiate(accept_encoding, raw.len()));
    let (body, coding, tag) = variant.parts(raw);
    let cache_control = variant.cache_control(version, WEB_UI_INDEX_CACHE_CONTROL);
    if crate::http_guards::not_modified(&tag, None, if_none_match, None, chrono::Utc::now()) {
        return Some(Response {
            status: 304,
            headers: vec![
                ("Cache-Control", cache_control.into()),
                ("X-Content-Type-Options", "nosniff".into()),
                ("Connection", "close".into()),
                ("ETag", tag),
                ("Vary", "Accept-Encoding".into()),
            ],
            body: Vec::new(),
        });
    }
    let mut headers = vec![
        ("Cache-Control", cache_control.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", content_type.into()),
        ("ETag", tag),
        ("Vary", "Accept-Encoding".into()),
        ("Content-Length", body.len().to_string()),
    ];
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    Some(Response {
        status: 200,
        headers,
        body: body.to_vec(),
    })
}

pub(crate) fn respond_web_ui_asset_conditional(
    rel_path: &str,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
    if_modified_since: Option<&str>,
) -> Response {
    let version = match asset_versions::requested(query) {
        Ok(version) => version,
        Err(resp) => return resp,
    };
    let Some(cfg) = config else {
        return error(404, "not_found");
    };
    if rel_path == "preview-frame.html" && cfg.has_web_ui() {
        return boot::preview_frame();
    }
    if rel_path == manifest::MANIFEST_ASSET {
        return manifest::respond(query, cfg, accept_encoding, if_none_match);
    }
    let Some(ui_dir) = cfg.ui_dir.as_deref() else {
        return respond_embedded_web_ui_asset(rel_path, version, cfg, accept_encoding, if_none_match)
            .unwrap_or_else(|| error(404, "not_found"));
    };
    let Some(segments) = parse_safe_asset_segments(rel_path) else {
        return error(403, "web_ui_asset_forbidden");
    };
    let assets_dir = ui_dir.join(WEB_UI_ASSETS_SUBDIR);
    let mut candidate = assets_dir.clone();
    for seg in segments {
        candidate.push(seg);
    }
    let Some((content_type, compressible)) = web_ui_asset_mime_type(&candidate) else {
        return error(403, "web_ui_asset_forbidden");
    };
    if let Err(err) = validate_dir_path(ui_dir) {
        return if err.kind() == io::ErrorKind::NotFound {
            respond_embedded_web_ui_asset(rel_path, version, cfg, accept_encoding, if_none_match)
                .unwrap_or_else(|| error(404, "not_found"))
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    if let Err(err) = validate_dir_path(&assets_dir) {
        return if err.kind() == io::ErrorKind::NotFound {
            respond_embedded_web_ui_asset(rel_path, version, cfg, accept_encoding, if_none_match)
                .unwrap_or_else(|| error(404, "not_found"))
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    if let Err(err) = validate_regular_file_path(&candidate) {
        return if err.kind() == io::ErrorKind::NotFound {
            respond_embedded_web_ui_asset(rel_path, version, cfg, accept_encoding, if_none_match)
                .unwrap_or_else(|| error(404, "not_found"))
        } else {
            error(403, "web_ui_asset_forbidden")
        };
    }
    let (Ok(canon_root), Ok(canon_assets), Ok(canon_file)) = (
        fs::canonicalize(ui_dir),
        fs::canonicalize(&assets_dir),
        fs::canonicalize(&candidate),
    ) else {
        return error(403, "web_ui_asset_forbidden");
    };
    if !canon_assets.starts_with(&canon_root)
        || !canon_file.starts_with(&canon_assets)
        || !canon_file.starts_with(&canon_root)
    {
        return error(403, "web_ui_asset_forbidden");
    }

    let (raw, metadata) = match read_bounded_regular_file(
        &candidate,
        cfg.max_web_ui_asset_bytes,
        "not_found",
        "web_ui_asset_forbidden",
        "web_ui_asset_read_failed",
        "web_ui_asset_too_large",
    ) {
        Ok(bytes) => bytes,
        Err(resp) => return resp,
    };
    let (raw, modified) = match bundles::join(cfg, &assets_dir, rel_path, raw, metadata.modified().ok()) {
        Ok(joined) => joined,
        Err(resp) => return resp,
    };
    if matches!(content_type, MIME_PNG | MIME_SVG)
        && file_header_mime_type(&raw) != Some(content_type)
    {
        return error(400, "web_ui_asset_mime_mismatch");
    }
    let requested = compressible
        .then(|| negotiate(accept_encoding, raw.len()))
        .flatten();
    let variant = asset_cache::representation(&raw, requested);
    let (body, coding, tag) = variant.parts(&raw);
    // Vite emits name-<8 character hash>.ext. Stable dashboard assets can
    // change in place on upgrade, including when served from a UI directory.
    let fingerprinted = candidate.file_stem().and_then(|stem| stem.to_str())
        .and_then(|stem| stem.rsplit_once('-'))
        .is_some_and(|(_, hash)| {
            hash.len() == 8
                && hash.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                && hash.bytes().any(|b| b.is_ascii_digit())
                && hash.bytes().any(|b| b.is_ascii_alphabetic())
        });
    let cache_control = if fingerprinted {
        WEB_UI_ASSET_CACHE_CONTROL
    } else {
        variant.cache_control(version, WEB_UI_INDEX_CACHE_CONTROL)
    };
    let modified = modified.map(chrono::DateTime::<chrono::Utc>::from);
    let last_modified = modified.map(|m| m.format(crate::http_guards::HTTP_DATE).to_string());
    if crate::http_guards::not_modified(&tag, modified, if_none_match, if_modified_since, chrono::Utc::now()) {
        let mut headers = vec![
            ("Cache-Control", cache_control.into()),
            ("X-Content-Type-Options", "nosniff".into()),
            ("Connection", "close".into()),
            ("ETag", tag),
        ];
        if let Some(date) = last_modified {
            headers.push(("Last-Modified", date));
        }
        if compressible {
            headers.push(("Vary", "Accept-Encoding".into()));
        }
        return Response {
            status: 304,
            headers,
            body: Vec::new(),
        };
    }
    let mut headers = vec![
        ("Cache-Control", cache_control.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Content-Type", content_type.into()),
        ("ETag", tag),
        ("Content-Length", body.len().to_string()),
    ];
    if let Some(date) = last_modified {
        headers.push(("Last-Modified", date));
    }
    if compressible {
        headers.push(("Vary", "Accept-Encoding".into()));
    }
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    Response {
        status: 200,
        headers,
        body: if coding.is_some() { body.to_vec() } else { raw },
    }
}

#[cfg(test)]
mod embedded_tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn embedded_index_keeps_normal_and_demo_bytes_separate() {
        let mut cfg = WebHostConfig::new();
        let normal = load_embedded_index(&cfg).unwrap();
        let page = std::str::from_utf8(&normal.raw_bytes).unwrap();
        let unversioned: String = page.split("?v=").enumerate()
            .map(|(i, part)| if i == 0 { part } else { &part[16..] }).collect();
        let mut expected = embedded_assets::EMBEDDED_WEB_UI_INDEX.to_vec();
        boot::compile(&cfg, &mut expected);
        assert!(unversioned.as_bytes() == expected);
        cfg.demo_mode = true;
        let demo = load_embedded_index(&cfg).unwrap();
        assert_ne!(normal.etag, demo.etag);
        assert_eq!(cfg.index_cache_stats(), (0, 2));
    }

    #[test]
    fn demo_without_disk_serves_marked_index_and_only_known_assets() {
        let mut cfg = WebHostConfig::new();
        assert_eq!(respond_web_ui_index(Some("demo=1"), Some(&cfg)).status, 404);
        cfg.demo_mode = true;
        let page = respond_web_ui_index(None, Some(&cfg));
        assert_eq!(page.status, 200);
        assert_eq!(page.header("Content-Type"), Some(WEB_UI_CONTENT_TYPE_HTML));
        let html = std::str::from_utf8(&page.body).unwrap();
        assert!(html.contains(r#"<html data-fw-demo-mode="true" data-fw-demo-daemon="true""#));
        assert!(html.contains("assets/peer_nodes.js"));
        let cached = respond_web_ui_index_with_token(
            None, Some(&cfg), None, None, page.header("ETag"), false,
        );
        assert_eq!(cached.status, 304);
        assert!(cached.body.is_empty());
        assert_eq!(cfg.index_cache_stats(), (1, 1));

        for name in ["peer_nodes.js", "project_pools.js", "generated/pacing-modes.js", "generated/v1-routes.js", "styles/projects-overhaul.css"] {
            let asset = respond_web_ui_asset(name, None, Some(&cfg), None, None);
            assert_eq!(asset.status, 200, "{name}");
            assert!(!asset.body.is_empty());
        }
        for name in ["unknown.js", "index.html", "../index.html"] {
            assert_eq!(respond_web_ui_asset(name, None, Some(&cfg), None, None).status, 404);
        }
        let spa = respond_web_ui_spa_fallback_with_token(Some(&cfg), None, None, None, false);
        assert_eq!(spa.status, 404);
        // A clone sharing the warm cache must still enforce its own limit after marking.
        let small = cfg.clone().with_max_web_ui_bytes(embedded_assets::EMBEDDED_WEB_UI_INDEX.len());
        assert_eq!(respond_web_ui_index(None, Some(&small)).status, 503);
    }

    #[test]
    fn demo_explicit_index_and_directory_never_mask_disk_errors_with_embedded_html() {
        let dir = crate::storage::tests::temp_root("fw-demo-overlay");
        fs::create_dir_all(&dir).unwrap();
        let index = dir.join("index.html");
        let mut cfg = WebHostConfig::new();
        cfg.demo_mode = true;
        for host in [cfg.clone().with_ui_dir(&dir), cfg.with_web_ui_index_path(&index)] {
            fs::write(&index, "<html>overlay</html>").unwrap();
            let page = respond_web_ui_index(None, Some(&host));
            assert_eq!(page.status, 200);
            assert!(page.body.ends_with(b">overlay</html>"));
            fs::remove_file(&index).unwrap();
            assert_eq!(respond_web_ui_index(None, Some(&host)).status, 404);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn embedded_web_ui_assets_are_unique_safe_and_served_with_etag_and_fallback() {
        let mut seen = HashSet::new();
        let single_file = WebHostConfig::new().with_web_ui_index_path("index.html");
        for (rel_path, content_type, bytes) in embedded_assets() {
            assert!(seen.insert(rel_path), "duplicate embedded asset {rel_path}");
            assert!(parse_safe_asset_segments(rel_path).is_some(), "unsafe path {rel_path}");
            assert!(!bytes.is_empty(), "empty embedded asset {rel_path}");
            let resp = respond_web_ui_asset(rel_path, None, Some(&single_file), None, None);
            assert_eq!(resp.status, 200, "failed serving {rel_path}");
            assert_eq!(resp.header("Content-Type"), Some(content_type));
            assert_eq!(resp.body, bytes);
            let tag = resp.header("ETag").expect("etag header").to_owned();
            let not_mod = respond_web_ui_asset(rel_path, None, Some(&single_file), None, Some(&tag));
            assert_eq!(not_mod.status, 304, "304 ETag check failed for {rel_path}");
            assert!(not_mod.body.is_empty());
        }
        for asset in ["oss_onboarding.js", "schedule-compute.js", "thread_documents.js",
            "thread_media.js", "styles/thread_media.css",
                      "safety_guardrails_panel.js", "rich_text_markdown.js", "mcp_servers_panel.js",
                      "connect_onboarding.js", "pairing_approval.js", "onboarding_cards.js"] {
            assert!(seen.contains(asset), "missing embedded asset {asset}");
        }
        let css = "styles/projects-overhaul.css";
        assert_eq!(respond_web_ui_asset(css, None, Some(&WebHostConfig::new()), None, None).status, 404);
        let tiny = single_file.clone().with_max_web_ui_asset_bytes(1);
        assert_eq!(respond_web_ui_asset(css, None, Some(&tiny), None, None).status, 503);
        let dir = crate::storage::tests::temp_root("fw-embedded-css");
        let styles = dir.join(WEB_UI_ASSETS_SUBDIR).join("styles");
        fs::create_dir_all(&styles).unwrap();
        fs::write(styles.join("projects-overhaul.css"), b"/* disk override */\n").unwrap();
        let dir_cfg = WebHostConfig::new().with_ui_dir(&dir);
        let disk_resp = respond_web_ui_asset(css, None, Some(&dir_cfg), None, None);
        assert_eq!((disk_resp.status, disk_resp.body.as_slice()), (200, b"/* disk override */\n".as_slice()));
        let fb = respond_web_ui_asset("styles/thread-inspector.css", None, Some(&dir_cfg), Some("gzip"), None);
        assert_eq!((fb.status, fb.header("Content-Encoding")), (200, Some("gzip")));
        assert_eq!(respond_web_ui_asset("../index.html", None, Some(&dir_cfg), None, None).status, 403);
        let _ = fs::remove_dir_all(&dir);
    }
}
