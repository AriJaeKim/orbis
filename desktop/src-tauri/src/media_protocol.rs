//! `orbis-media://`: the WebView's only way to stream daemon media. The bearer token is added
//! here, in Rust; nothing the page can read ever carries it, and no cookie is set.
use crate::daemon_client::media::{protocol_target, stream};
use crate::daemon_client::{self, DaemonClientError};
use tauri::http::{header, Request, Response};
use tauri::{Runtime, UriSchemeContext, UriSchemeResponder};

pub const SCHEME: &str = "orbis-media";
const WINDOW: &str = "main";
const APP_ORIGINS: [&str; 3] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "https://tauri.localhost",
];
const DEV_ORIGIN: &str = "http://localhost:1420";
const LOCKED: &str = "default-src 'none'; sandbox";

fn app_origin(origin: &str) -> bool {
    APP_ORIGINS.contains(&origin) || (cfg!(debug_assertions) && origin == DEV_ORIGIN)
}

/// Only subresource loads made by the app document itself. A sandboxed frame has an opaque
/// (`null`) origin, and a frame or navigation is never a media element.
fn trusted(label: &str, request: &Request<Vec<u8>>) -> bool {
    let value = |name: &str| {
        request
            .headers()
            .get(name)
            .map(|v| v.to_str().unwrap_or(""))
    };
    if label != WINDOW
        || value("sec-fetch-dest")
            .is_some_and(|d| matches!(d, "iframe" | "frame" | "document" | "embed" | "object"))
    {
        return false;
    }
    if let Some(origin) = value("origin") {
        return app_origin(origin);
    }
    match value("referer") {
        Some(referer) => tauri::Url::parse(referer).is_ok_and(|url| {
            let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            app_origin(&format!(
                "{}://{}{port}",
                url.scheme(),
                url.host_str().unwrap_or("")
            ))
        }),
        // WebView2 always names the app on media loads. WKWebView and WebKitGTK send neither
        // header from a custom-scheme page; the CSP keeps other documents off this scheme.
        None => !cfg!(windows),
    }
}

fn empty(status: u16) -> Response<Vec<u8>> {
    let mut response = Response::new(Vec::new());
    *response.status_mut() = status.try_into().unwrap_or_default();
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    response
}

fn serve(
    label: &str,
    request: &Request<Vec<u8>>,
    fetch: impl FnOnce(&str, &str, Option<&str>) -> Result<stream::MediaReply, DaemonClientError>,
) -> Response<Vec<u8>> {
    if !trusted(label, request) {
        return empty(403);
    }
    let method = request.method().as_str();
    if !matches!(method, "GET" | "HEAD") {
        return empty(405);
    }
    let Some(target) = protocol_target(request.uri().path(), request.uri().query()) else {
        return empty(400);
    };
    let range = match request.headers().get(header::RANGE) {
        None => None,
        Some(value) => match value.to_str().ok().and_then(stream::clamp_range) {
            Some(range) => Some(range),
            None => return empty(416),
        },
    };
    let Ok(reply) = fetch(method, &target, range.as_deref()) else {
        return empty(502);
    };
    match reply.status {
        200 | 206 => {}
        416 => {
            let mut response = empty(416);
            if let Some(Ok(value)) = reply.header("content-range").map(str::parse) {
                response.headers_mut().insert(header::CONTENT_RANGE, value);
            }
            return response;
        }
        status @ (400 | 403 | 404 | 413 | 415) => return empty(status),
        _ => return empty(502),
    }
    let mut response = Response::builder()
        .status(reply.status)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CACHE_CONTROL, "private, no-store");
    let locked = reply.header("content-type").is_some_and(|mime| {
        mime.eq_ignore_ascii_case("image/svg+xml") || mime.eq_ignore_ascii_case("application/pdf")
    });
    if locked {
        response = response.header(header::CONTENT_SECURITY_POLICY, LOCKED);
    }
    for (name, value) in &reply.headers {
        response = response.header(*name, value);
    }
    response.body(reply.body).unwrap_or_else(|_| empty(502))
}

pub fn handle<R: Runtime>(
    context: UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let label = context.webview_label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        responder.respond(serve(&label, &request, |method, target, range| {
            daemon_client::with_local_api(|api| stream::fetch(api, method, target, range))
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon_client::{validate_local_api, DaemonErrorCode, LocalApi};

    const APP: &str = "http://tauri.localhost";

    fn request(method: &str, uri: &str, headers: &[(&str, &str)]) -> Request<Vec<u8>> {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(Vec::new()).unwrap()
    }

    fn reply(status: u16, headers: &str, body: &[u8]) -> stream::MediaReply {
        let mut wire = format!(
            "HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        wire.extend_from_slice(body);
        stream::parse_media_reply("GET", &wire).unwrap()
    }

    fn unused(_: &str, _: &str, _: Option<&str>) -> Result<stream::MediaReply, DaemonClientError> {
        panic!("a refused request must not reach the daemon")
    }

    fn api() -> LocalApi {
        validate_local_api(&serde_json::json!({"http_port": 12345, "token": "x".repeat(32)}))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn media_protocol_refuses_frames_null_origins_and_other_windows() {
        let url = "orbis-media://localhost/local?path=a.mp4";
        for headers in [
            &[("origin", "null")][..],
            &[("origin", "https://evil.example")],
            &[("referer", "http://tauri.localhost.evil.example/")],
            &[("origin", APP), ("sec-fetch-dest", "iframe")],
            &[("origin", APP), ("sec-fetch-dest", "document")],
        ] {
            let response = serve("main", &request("GET", url, headers), unused);
            assert_eq!(response.status(), 403, "{headers:?}");
        }
        let ok = [("origin", APP)];
        assert_eq!(
            serve("other", &request("GET", url, &ok), unused).status(),
            403
        );
        assert_eq!(
            serve("main", &request("POST", url, &ok), unused).status(),
            405
        );
        for path in [
            "/local",
            "/local?path=a.mp4&download=1",
            "/v1/status",
            "/t3/a/b",
        ] {
            let url = format!("orbis-media://localhost{path}");
            assert_eq!(
                serve("main", &request("GET", &url, &ok), unused).status(),
                400
            );
        }
        assert_eq!(trusted("main", &request("GET", url, &[])), !cfg!(windows));
        for origin in APP_ORIGINS {
            assert!(trusted("main", &request("GET", url, &[("origin", origin)])));
        }
        let referer = [("referer", "http://tauri.localhost/index.html")];
        assert!(trusted("main", &request("GET", url, &referer)));
    }

    #[test]
    fn media_protocol_streams_partial_content_without_credentials_or_cookies() {
        let url = "orbis-media://localhost/local?path=C%3A%2Fa%20b.mp4";
        let headers = [("origin", APP), ("range", "bytes=10-")];
        let response = serve(
            "main",
            &request("GET", url, &headers),
            |method, target, range| {
                assert_eq!(
                    (method, target),
                    ("GET", "/v1/media/local?path=C%3A%2Fa%20b.mp4")
                );
                assert_eq!(range, Some("bytes=10-4194313"));
                let sent = String::from_utf8(stream::request_bytes(&api(), method, target, range))
                    .unwrap();
                assert!(sent.contains("Authorization: Bearer "));
                assert!(sent.ends_with("\r\nRange: bytes=10-4194313\r\n\r\n"));
                Ok(reply(
                    206,
                    "Content-Type: video/mp4\r\nContent-Range: bytes 10-12/99\r\n\
                 Accept-Ranges: bytes\r\nSet-Cookie: s=1\r\n\
                 Cross-Origin-Resource-Policy: same-origin\r\nAuthorization: Bearer leak\r\n",
                    b"abc",
                ))
            },
        );
        assert_eq!(response.status(), 206);
        assert_eq!(response.body(), b"abc");
        let header = |name: &str| response.headers().get(name).map(|v| v.to_str().unwrap());
        assert_eq!(header("content-range"), Some("bytes 10-12/99"));
        assert_eq!(header("accept-ranges"), Some("bytes"));
        assert_eq!(header("content-type"), Some("video/mp4"));
        assert_eq!(header("x-content-type-options"), Some("nosniff"));
        for name in [
            "set-cookie",
            "authorization",
            "cross-origin-resource-policy",
            "content-security-policy",
            "access-control-allow-origin",
        ] {
            assert_eq!(header(name), None, "{name}");
        }
    }

    #[test]
    fn media_protocol_locks_documents_and_maps_refusals() {
        let get = |url: &str, result: Result<stream::MediaReply, DaemonClientError>| {
            serve(
                "main",
                &request("GET", url, &[("origin", APP)]),
                |_, _, _| result,
            )
        };
        for mime in ["image/svg+xml", "application/pdf"] {
            let head = format!("Content-Type: {mime}\r\n");
            let response = get(
                "orbis-media://localhost/local?path=a",
                Ok(reply(200, &head, b"x")),
            );
            assert_eq!(response.headers()["content-security-policy"], LOCKED);
        }
        let url = "orbis-media://localhost/t3/img-1";
        let range = "Content-Range: bytes */9\r\n";
        let response = get(url, Ok(reply(416, range, b"{}")));
        assert_eq!(response.status(), 416);
        assert_eq!(response.headers()["content-range"], "bytes */9");
        assert!(response.body().is_empty());
        for (status, mapped) in [(403, 403), (404, 404), (415, 415), (401, 502), (500, 502)] {
            let response = get(url, Ok(reply(status, "", b"secret detail")));
            assert_eq!(response.status(), mapped);
            assert!(response.body().is_empty());
        }
        let down = Err(DaemonClientError::new(DaemonErrorCode::Unreachable));
        assert_eq!(get(url, down).status(), 502);
    }

    #[test]
    fn media_protocol_ranges_are_single_and_capped_at_four_mebibytes() {
        let clamp = stream::clamp_range;
        assert_eq!(clamp("bytes=0-1").as_deref(), Some("bytes=0-1"));
        assert_eq!(
            clamp("bytes=0-999999999").as_deref(),
            Some("bytes=0-4194303")
        );
        assert_eq!(clamp("bytes=-999999999").as_deref(), Some("bytes=-4194304"));
        for bad in [
            "bytes=2-1",
            "bytes=-0",
            "bytes=a-",
            "bytes=0-1,3-4",
            "items=0-1",
            "",
        ] {
            assert_eq!(clamp(bad), None, "{bad}");
        }
        let head =
            stream::parse_media_reply("HEAD", b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n")
                .unwrap();
        assert_eq!(
            (head.status, head.header("content-length")),
            (200, Some("9"))
        );
        assert!(stream::parse_media_reply("GET", b"HTTP/1.1 200 OK\r\n\r\nshort").is_err());
    }
}
