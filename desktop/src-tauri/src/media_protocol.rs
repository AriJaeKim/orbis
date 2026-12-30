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

/// The essence of a `Content-Type`, without parameters.
pub(crate) fn essence(content_type: &str) -> String {
    let essence = content_type.split(';').next().unwrap_or_default();
    essence.trim().to_ascii_lowercase()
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
        || value("sec-fetch-dest").is_some_and(|d| {
            !matches!(
                d.trim().to_ascii_lowercase().as_str(),
                "image" | "video" | "audio"
            )
        })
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
        // The media elements ask in CORS mode, so every platform names the app.
        None => false,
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
    fetch: impl FnOnce(
        &str,
        &str,
        Option<&str>,
        Option<&str>,
    ) -> Result<stream::MediaReply, DaemonClientError>,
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
    let if_range = request
        .headers()
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(stream::if_range_value)
        .filter(|_| range.is_some());
    let Ok(reply) = fetch(method, &target, range.as_deref(), if_range) else {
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
    // `trusted` already refused any origin that is not the app's own.
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        response = response.header(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
    }
    let locked = reply
        .header("content-type")
        .is_some_and(|mime| matches!(essence(mime).as_str(), "image/svg+xml" | "application/pdf"));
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
        responder.respond(serve(
            &label,
            &request,
            |method, target, range, if_range| {
                daemon_client::with_local_api(|api| {
                    stream::fetch(api, method, target, range, if_range)
                })
            },
        ));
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
        stream::parse_media_reply("GET", wire).unwrap()
    }

    fn unused(
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<stream::MediaReply, DaemonClientError> {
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
            &[("origin", APP), ("sec-fetch-dest", "IFrame")],
            &[("origin", APP), ("sec-fetch-dest", "empty")],
            &[("origin", APP), ("sec-fetch-dest", "script")],
            &[],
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
        for dest in ["image", "Video", "audio"] {
            let headers = [("origin", APP), ("sec-fetch-dest", dest)];
            assert!(trusted("main", &request("GET", url, &headers)), "{dest}");
        }
        for origin in APP_ORIGINS {
            assert!(trusted("main", &request("GET", url, &[("origin", origin)])));
        }
        let referer = [("referer", "http://tauri.localhost/index.html")];
        assert!(trusted("main", &request("GET", url, &referer)));
    }

    #[test]
    fn media_protocol_streams_partial_content_without_credentials_or_cookies() {
        let url = "orbis-media://localhost/local?path=C%3A%2Fa%20b.mp4";
        let headers = [
            ("origin", APP),
            ("range", "bytes=10-"),
            ("if-range", "\"v1\""),
        ];
        let response = serve(
            "main",
            &request("GET", url, &headers),
            |method, target, range, if_range| {
                assert_eq!(if_range, Some("\"v1\""));
                assert_eq!(
                    (method, target),
                    ("GET", "/v1/media/local?path=C%3A%2Fa%20b.mp4")
                );
                assert_eq!(range, Some("bytes=10-4194313"));
                let wire = stream::request_bytes(&api(), method, target, range, if_range);
                let sent = String::from_utf8(wire).unwrap();
                assert!(sent.contains("Authorization: Bearer "));
                assert!(sent.ends_with("\r\nRange: bytes=10-4194313\r\nIf-Range: \"v1\"\r\n\r\n"));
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
        ] {
            assert_eq!(header(name), None, "{name}");
        }
        assert_eq!(header("access-control-allow-origin"), Some(APP));
    }

    #[test]
    fn media_protocol_streams_a_locked_partial_pdf() {
        let url = "orbis-media://localhost/local?path=C%3A%2Fdocs%2Fa.pdf";
        let headers = [("origin", APP), ("range", "bytes=0-1023")];
        let response = serve(
            "main",
            &request("GET", url, &headers),
            |method, target, range, _| {
                assert_eq!(
                    (method, target, range),
                    (
                        "GET",
                        "/v1/media/local?path=C%3A%2Fdocs%2Fa.pdf",
                        Some("bytes=0-1023")
                    )
                );
                let head = "Content-Type: application/pdf\r\nContent-Range: bytes 0-7/9000\r\n";
                Ok(reply(206, head, b"%PDF-1.7"))
            },
        );
        assert_eq!(response.status(), 206);
        assert_eq!(response.body(), b"%PDF-1.7");
        assert_eq!(response.headers()["content-type"], "application/pdf");
        assert_eq!(response.headers()["content-range"], "bytes 0-7/9000");
        assert_eq!(
            response.headers()["content-security-policy"],
            "default-src 'none'; sandbox"
        );
    }

    #[test]
    fn media_protocol_locks_documents_and_maps_refusals() {
        let get = |url: &str, result: Result<stream::MediaReply, DaemonClientError>| {
            serve(
                "main",
                &request("GET", url, &[("origin", APP)]),
                |_, _, _, _| result,
            )
        };
        for mime in [
            "image/svg+xml",
            "application/pdf",
            "Image/SVG+XML; charset=utf-8",
            "application/pdf ;x=y",
        ] {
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
        let head = stream::parse_media_reply(
            "HEAD",
            b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\n".to_vec(),
        )
        .unwrap();
        assert_eq!(
            (head.status, head.header("content-length")),
            (200, Some("9"))
        );
        assert!(
            stream::parse_media_reply("GET", b"HTTP/1.1 200 OK\r\n\r\nshort".to_vec()).is_err()
        );
    }
}
