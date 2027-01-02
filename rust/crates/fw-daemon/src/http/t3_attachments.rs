//! Authenticated reads of T3 message images from `<T3 userdata>/attachments`.
use super::{
    Head, Response, base_headers, error,
    local_media::{MAX_LOCAL_MEDIA_BYTES, MEDIA_CACHE},
};
use crate::{
    html_render_safety::{MIME_GIF, MIME_JPEG, MIME_PNG, MIME_WEBP, image_mime_from_bytes},
    storage,
};
use std::path::Path;

const ATTACHMENTS_DIR: &str = "attachments";
// T3 names a stored image `<id>.<ext>`. Only raster extensions are candidates.
const IMAGE_EXTENSIONS: [(&str, &str); 5] = [
    ("png", MIME_PNG),
    ("jpg", MIME_JPEG),
    ("jpeg", MIME_JPEG),
    ("gif", MIME_GIF),
    ("webp", MIME_WEBP),
];

pub(super) type Image = (&'static str, Vec<u8>);

pub(super) fn respond(
    head: &Head<'_>,
    id: &str,
    userdata: Option<&Path>,
    sessions: Option<&super::SessionService>,
) -> Response {
    if head.query.is_some_and(|q| !q.is_empty()) {
        return error(400, "invalid_query");
    }
    let (mime, body) = match live_image(id, userdata) {
        Ok(Some(image)) => image,
        Err(response) if response.status != 503 => return response,
        missing => match sessions.and_then(|svc| super::thread_ownership::saved_image(svc, id)) {
            Some(image) => image,
            None if userdata.is_none() || missing.is_err() => return unavailable(),
            None => return error(404, "t3_attachment_not_found"),
        },
    };
    let mut headers = base_headers(MEDIA_CACHE);
    headers.push(("Accept-Ranges", "bytes".into()));
    headers.push(("Referrer-Policy", "no-referrer".into()));
    headers.push(("Content-Type", mime.into()));
    headers.push(("Content-Length", body.len().to_string()));
    headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
    Response { status: 200, headers, body }
}

struct LiveImage {
    mime: &'static str,
    file: std::fs::File,
    len: u64,
}

fn unavailable() -> Response {
    error(503, "t3_state_unavailable")
}

fn io_error(err: std::io::Error) -> Response {
    if err.kind() == std::io::ErrorKind::InvalidData {
        error(403, "media_denied")
    } else {
        unavailable()
    }
}

// Probe each candidate before choosing an extension. Never follow a redirect,
// and never treat an incomplete header as a permanent rejection.
fn open_image(id: &str, userdata: Option<&Path>) -> Result<Option<LiveImage>, Response> {
    use std::io::{Read, Seek};
    if !crate::t3_chat::attachment_id(id) {
        return Err(error(400, "invalid_id"));
    }
    let Some(dir) = userdata.map(|dir| dir.join(ATTACHMENTS_DIR)) else {
        return Ok(None);
    };
    storage::verify_local_path(&dir, false).map_err(io_error)?;
    storage::verify_dir_no_reparse(&dir).map_err(io_error)?;
    let mut mismatch = false;
    let mut incomplete = false;
    for (ext, mime) in IMAGE_EXTENSIONS {
        let name = format!("{id}.{ext}");
        if !storage::regular_exists_no_follow(&dir.join(&name)).map_err(io_error)? {
            continue;
        }
        let root = dir.canonicalize().map_err(io_error)?;
        let path = dir.join(name).canonicalize().map_err(io_error)?;
        if path.parent() != Some(root.as_path()) {
            return Err(error(403, "media_denied"));
        }
        let mut file = storage::open_local_file(&path).map_err(io_error)?;
        let len = file.metadata().map_err(io_error)?.len();
        if len > MAX_LOCAL_MEDIA_BYTES as u64 {
            return Err(error(413, "media_too_large"));
        }
        let mut header = [0; 12];
        if len < header.len() as u64 || file.read_exact(&mut header).is_err() {
            incomplete = true;
            continue;
        }
        if image_mime_from_bytes(&header) != Some(mime) {
            mismatch = true;
            continue;
        }
        file.rewind().map_err(io_error)?;
        return Ok(Some(LiveImage { mime, file, len }));
    }
    if incomplete {
        Err(unavailable())
    } else if mismatch {
        Err(error(415, "unsupported_media_type"))
    } else {
        Ok(None)
    }
}

pub(super) fn ready_for_archive(id: &str, userdata: &Path, remaining: u64) -> bool {
    matches!(open_image(id, Some(userdata)), Ok(Some(image)) if image.len <= remaining)
}

pub(super) fn live_image(id: &str, userdata: Option<&Path>) -> Result<Option<Image>, Response> {
    let Some(LiveImage { mime, file, len }) = open_image(id, userdata)? else {
        return Ok(None);
    };
    let body = storage::read_bounded(file, MAX_LOCAL_MEDIA_BYTES).map_err(|_| unavailable())?;
    if body.len() as u64 != len || image_mime_from_bytes(&body) != Some(mime) {
        return Err(unavailable());
    }
    Ok(Some((mime, body)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BearerToken, Snapshot, route_with_workspace_roots_and_web_host};
    use crate::storage::tests::{RedirectGuard, TempDir};
    use chrono::Utc;
    use serde_json::json;
    use std::fs;

    const TOKEN: &str = "t3-attachment-test-private-token-0123";
    // One transparent pixel, including the PNG header and chunks.
    const PNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4,
        0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15, 0, 1, 5,
        1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
    ];

    fn get(path: &str, userdata: Option<&Path>) -> Response {
        let raw = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        let Ok(head) = fw_http_proto::parse_head(raw.as_bytes()) else {
            return error(400, "invalid_request");
        };
        match super::super::resource_lookup::resource(head.path) {
            Some(super::super::Resource::T3Attachment(id)) => respond(&head, id, userdata, None),
            _ => error(404, "not_found"),
        }
    }

    fn url(id: &str) -> String {
        fw_contract::T3_ATTACHMENT.replace("{id}", id)
    }

    #[test]
    fn t3_attachment_serves_raster_images_by_id_only() {
        let dir = TempDir::new("fw-t3-attach");
        let attachments = dir.path().join(ATTACHMENTS_DIR);
        fs::create_dir(&attachments).unwrap();
        fs::write(attachments.join("thread-1-img.png"), PNG).unwrap();
        fs::write(attachments.join("doc-1-txt.txt"), b"secret").unwrap();
        fs::write(attachments.join("spoof.jpg"), PNG).unwrap();
        fs::write(attachments.join("svg.png"), b"<svg onload='alert(1)'/>").unwrap();
        fs::write(dir.path().join("outside.png"), PNG).unwrap();
        let large = attachments.join("large.png");
        fs::write(&large, PNG).unwrap();
        fs::OpenOptions::new().write(true).open(&large).unwrap()
            .set_len(MAX_LOCAL_MEDIA_BYTES as u64 + 1).unwrap();
        let _link = RedirectGuard::new(attachments.join("link.png"), dir.path());
        let redirected = dir.path().join("redirected");
        fs::create_dir(&redirected).unwrap();
        let _dir_link = RedirectGuard::new(redirected.join(ATTACHMENTS_DIR), &attachments);

        fs::write(attachments.join("partial.png"), &PNG[..8]).unwrap();
        assert_eq!(get(&url("partial"), Some(dir.path())).status, 503);
        fs::write(attachments.join("mixed.png"), b"invalid raster").unwrap();
        fs::write(attachments.join("mixed.gif"), b"GIF89a123456").unwrap();
        assert_eq!(get(&url("mixed"), Some(dir.path())).body, b"GIF89a123456");
        let ok = get(&url("thread-1-img"), Some(dir.path()));
        assert_eq!(ok.status, 200);
        assert_eq!(ok.body, PNG);
        assert_eq!(ok.header("Accept-Ranges"), Some("bytes"));
        assert_eq!(ok.header("Referrer-Policy"), Some("no-referrer"));
        assert_eq!(ok.header("Content-Type"), Some(MIME_PNG));
        assert_eq!(ok.header("X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(ok.header("Cache-Control"), Some(MEDIA_CACHE));

        for (path, status) in [
            (url("doc-1-txt"), 404),
            (url("missing"), 404),
            (url("spoof"), 415),
            (url("svg"), 415),
            (url("large"), 413),
            (url("link"), 403),
            (url("thread-1-img.png"), 400),
            (url("..%2Foutside"), 400),
            (url("../outside"), 400),
            (url("a/b"), 400),
            (url("-lead"), 400),
            (url(""), 400),
            (url(&"a".repeat(257)), 400),
            (url("thread-1-img") + "?x=1", 400),
        ] {
            assert_eq!(get(&path, Some(dir.path())).status, status, "{path}");
        }
        assert_eq!(get(&url("thread-1-img"), None).status, 503);
        assert_eq!(get(&url("thread-1-img"), Some(&redirected)).status, 403);
    }

    #[test]
    fn t3_attachment_route_requires_daemon_auth() {
        let token = BearerToken::new(TOKEN).unwrap();
        let empty = json!({});
        let call = |auth: &str| {
            let raw = format!("GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}\r\n", url("thread-1-img"));
            route_with_workspace_roots_and_web_host(
                raw.as_bytes(),
                &Snapshot { status: &empty.clone().into(), providers: &empty },
                None,
                None,
                Some(&token),
                Utc::now(),
            )
        };
        assert_eq!(call("").status, 401);
        assert_eq!(call("Authorization: Bearer wrong-token-0123456789-abcdef\r\n").status, 401);
        // Authenticated, but this router has no T3 userdata configured.
        assert_eq!(call(&format!("Authorization: Bearer {TOKEN}\r\n")).status, 503);
    }
}
