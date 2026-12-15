//! Pinned `three@0.170.0` (MIT) embedded in the daemon and served same-origin.
//!
//! The Orbis 3D visualizer imports Three.js through an import map that points at
//! `/vendor/three/*`, so the web UI makes no CDN request and works under
//! `script-src 'self'` whether the daemon serves a single-file index or a bundle directory.
//! The bytes are the unmodified npm tarball files listed in `web/vendor/three/MANIFEST.json`.

use super::*;
use std::sync::OnceLock;

/// Route path prefix for the embedded Three.js modules (`/vendor/three/*`).
pub const WEB_UI_VENDOR_THREE_PREFIX: &str = "/vendor/three/";

/// One embedded upstream file with the SHA-256 it is pinned to. The unit test checks the
/// embedded bytes against this digest and against `web/vendor/three/MANIFEST.json`.
pub(crate) struct VendoredThreeFile {
    pub(crate) name: &'static str,
    pub(crate) sha256: &'static str,
    pub(crate) bytes: &'static [u8],
}

/// Exact filenames served under [`WEB_UI_VENDOR_THREE_PREFIX`]. Nothing else resolves.
pub(crate) const VENDORED_THREE_FILES: [VendoredThreeFile; 2] = [
    VendoredThreeFile {
        name: "three.module.min.js",
        sha256: "08fd7545d13d2c7fb65ab691530a802dafefd638596501854f267d0fb13c39e7",
        bytes: include_bytes!("../../../../../web/vendor/three/three.module.min.js"),
    },
    VendoredThreeFile {
        name: "OrbitControls.js",
        sha256: "80efaadea4f8a636a65fb0bd08bfef62f3d93a0bb94e2e7500f23176c5c07f4e",
        bytes: include_bytes!("../../../../../web/vendor/three/OrbitControls.js"),
    },
];

type Encoded = Option<(Vec<u8>, String)>;

/// Compress each file at most once per coding: the minified build is about 690 KiB.
fn encoded(index: usize, coding: Coding) -> Option<&'static (Vec<u8>, String)> {
    static CACHE: [[OnceLock<Encoded>; 2]; 2] = [
        [OnceLock::new(), OnceLock::new()],
        [OnceLock::new(), OnceLock::new()],
    ];
    let slot = &CACHE[index][usize::from(coding == Coding::Zstd)];
    slot.get_or_init(|| {
        let body = coding.compress(VENDORED_THREE_FILES[index].bytes).ok()?;
        let tag = etag(&body);
        Some((body, tag))
    })
    .as_ref()
}

/// Handle `GET /vendor/three/*` (or `HEAD`). Only the exact names in
/// [`VENDORED_THREE_FILES`] exist; the request path never reaches the filesystem.
pub(crate) fn respond_vendor_three(
    rel_path: &str,
    query: Option<&str>,
    config: Option<&WebHostConfig>,
    accept_encoding: Option<&str>,
    if_none_match: Option<&str>,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let Some(cfg) = config.filter(|cfg| cfg.has_web_ui()) else {
        return error(404, "not_found");
    };
    let Some(index) = VENDORED_THREE_FILES.iter().position(|file| file.name == rel_path) else {
        return error(404, "not_found");
    };
    let file = &VENDORED_THREE_FILES[index];
    if file.bytes.len() > cfg.max_web_ui_asset_bytes {
        return error(503, "web_ui_asset_too_large");
    }
    let variant = negotiate(accept_encoding, file.bytes.len())
        .and_then(|coding| encoded(index, coding).map(|hit| (coding, hit)));
    let (body, tag, coding) = match variant {
        Some((coding, (body, tag))) => (body.as_slice(), tag.clone(), Some(coding)),
        // The pinned digest is the identity validator, so a request never rehashes 690 KiB.
        None => (file.bytes, format!("\"{}\"", file.sha256), None),
    };
    let mut headers = vec![
        ("Cache-Control", WEB_UI_ASSET_CACHE_CONTROL.into()),
        ("X-Content-Type-Options", "nosniff".into()),
        ("Connection", "close".into()),
        ("Vary", "Accept-Encoding".into()),
        ("ETag", tag.clone()),
    ];
    if if_none_match.is_some_and(|sent| none_match(sent, &tag)) {
        return Response { status: 304, headers, body: Vec::new() };
    }
    headers.push(("Content-Type", WEB_UI_CONTENT_TYPE_JS.into()));
    headers.push(("Content-Length", body.len().to_string()));
    if let Some(coding) = coding {
        headers.push(("Content-Encoding", coding.name().into()));
    }
    Response { status: 200, headers, body: body.to_vec() }
}
