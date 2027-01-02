//! Single-range responses over the same pinned handle that passed inspection.
use super::{Head, MEDIA_CACHE, Response, error, media_probe::Media, media_resolve::media_io};
use crate::http::{LoopbackServer, stream_io};
use fw_http_proto::base_headers;
use std::io::{Read, Seek, SeekFrom, Take};

const CHUNK: u64 = 4 * 1024 * 1024;

fn number(s: &str) -> Option<u64> {
    s.bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
}

/// Inclusive endpoints. Clients resume at the end of the returned window.
fn range(value: &str, total: u64) -> Option<(u64, u64)> {
    let last = total.checked_sub(1)?;
    let (unit, spec) = value.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (from, to) = spec.split_once('-')?;
    let (start, requested_end) = if from.is_empty() {
        (total.saturating_sub(number(to)?), last)
    } else {
        (
            number(from)?,
            if to.is_empty() { last } else { number(to)? },
        )
    };
    let end = requested_end.min(start.saturating_add(CHUNK - 1)).min(last);
    (start <= end).then_some((start, end))
}

fn filename(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_graphic() && !matches!(c, '"' | '\\' | '/' | '%') || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

type Body = Take<std::fs::File>;

fn prepare(head: &Head<'_>, mut media: Media) -> Result<(Response, Body), Response> {
    let total = media.total;
    let modified = media
        .modified
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let mut headers = base_headers(MEDIA_CACHE);
    headers.push(("Accept-Ranges", "bytes".into()));
    headers.push(("Content-Type", media.mime.into()));
    headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
    let requested = head.range.filter(|_| {
        head.if_range
            .is_none_or(|validator| validator == media.etag || validator == modified)
    });
    headers.push(("Last-Modified", modified));
    headers.push(("ETag", media.etag));
    let (status, offset, length) = if let Some(value) = requested {
        let Some((first, last)) = range(value, total) else {
            let mut response = fw_http_proto::json_with_cache(
                416,
                br#"{"ok":false,"error":"range_not_satisfiable"}"#.to_vec(),
                MEDIA_CACHE,
            );
            response
                .headers
                .push(("Content-Range", format!("bytes */{total}")));
            response.headers.push(("Accept-Ranges", "bytes".into()));
            response.headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
            return Err(response);
        };
        headers.push(("Content-Range", format!("bytes {first}-{last}/{total}")));
        (206, first, last - first + 1)
    } else {
        (200, 0, total)
    };
    headers.push(("Content-Length", length.to_string()));
    if media.download || media.mime == "application/pdf" {
        let value = format!("attachment; filename=\"{}\"", filename(&media.name));
        headers.push(("Content-Disposition", value));
    }
    if media.download || matches!(media.mime, "application/pdf" | "image/svg+xml") {
        headers.push((
            "Content-Security-Policy",
            "default-src 'none'; sandbox".into(),
        ));
    }
    let length = if head.method == "HEAD" { 0 } else { length };
    media.file.seek(SeekFrom::Start(offset)).map_err(media_io)?;
    Ok((
        Response {
            status,
            headers,
            body: Vec::new(),
        },
        media.file.take(length),
    ))
}

// Only the in-process routing API requires an owned response body.
pub(super) fn buffered(head: &Head<'_>, media: Media) -> Response {
    let (mut response, mut body) = match prepare(head, media) {
        Ok(parts) => parts,
        Err(resp) => return resp,
    };
    response.body.resize(body.limit() as usize, 0);
    if body.read_exact(&mut response.body).is_err() {
        return error(503, "media_unavailable");
    }
    response
}

pub(in crate::http) fn serve(
    server: &LoopbackServer,
    stream: &mut crate::tls::HttpStream,
    head: &Head<'_>,
) {
    let daemon = server
        .rw_options
        .as_ref()
        .map(|rw| rw.daemon_dir.as_path())
        .or_else(|| server.live_services.as_ref()?.daemon_dir.as_deref());
    let media = super::inspect(
        head,
        server.workspace_roots.as_ref(),
        Some(&server.web_host),
        daemon,
        server.rag_policy.as_ref().map(|policy| policy.state_dir()),
        super::home_dir().as_deref(),
    );
    match media.and_then(|media| prepare(head, media)) {
        Ok((response, body)) => stream_io::write_media(stream, response, body),
        Err(mut response) => {
            if head.method == "HEAD" {
                response.body.clear();
            }
            stream_io::write_response(stream, response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::tests::TempDir;
    use crate::workspace_routes::WorkspaceRoots;
    use fw_http_proto::parse_head;
    use std::fs;

    #[test]
    fn loopback_serves_verified_ranges_probe_and_restricted_documents() {
        use crate::http::{BearerToken, Snapshot};
        use std::{io::Write, net::TcpStream, sync::Arc, time::Duration};
        let dir = TempDir::new("media-loopback");
        let mut roots = WorkspaceRoots::new();
        roots.insert("test", dir.path().to_owned());
        let mut song = b"ID3".to_vec();
        song.extend((0..160_000).map(|n| n as u8));
        fs::write(dir.path().join("song.mp3"), &song).unwrap();
        fs::write(dir.path().join("test.svg"), b"<svg/>").unwrap();
        fs::write(dir.path().join("test.pdf"), b"%PDF-1.7").unwrap();
        let key = "media-loopback-test-token-0123456789";
        let server = Arc::new(
            LoopbackServer::bind(0, Some(BearerToken::new(key).unwrap()))
                .unwrap()
                .with_workspace_roots(roots),
        );
        let empty = serde_json::json!({});
        let _dispatch = server
            .start_dispatch(
                &Snapshot {
                    status: &empty.clone().into(),
                    providers: &empty,
                },
                None,
                None,
                None,
            )
            .unwrap();
        let request = |method: &str, path: &str, headers: &str| {
            let mut socket = TcpStream::connect(server.local_addr().unwrap()).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            write!(
                socket,
                "{method} /v1/media/{path} HTTP/1.1\r\nHost: localhost\r\n{headers}\r\n"
            )
            .unwrap();
            let mut response = Vec::new();
            socket.read_to_end(&mut response).unwrap();
            let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            (
                String::from_utf8(response[..split].to_vec()).unwrap(),
                response[split + 4..].to_vec(),
            )
        };
        let auth = format!("Authorization: Bearer {key}\r\n");
        let path = "local?path=song.mp3";
        let headers = format!("{auth}Range: bytes=3-145000\r\n");
        let (head, body) = request("GET", path, &headers);
        assert!(head.starts_with("HTTP/1.1 206 Partial Content"), "{head}");
        assert_eq!(body, song[3..=145000]);
        for reply in [
            &head,
            &request("HEAD", path, &auth).0,
            &request("GET", path, "").0,
            &request("GET", path, &format!("{auth}Range: bytes=-0\r\n")).0,
        ] {
            assert_eq!(
                reply.matches("Referrer-Policy: no-referrer").count(),
                1,
                "{reply}"
            );
        }
        assert!(request("HEAD", path, &headers).1.is_empty());
        assert_eq!(request("GET", path, &auth).1, song);
        let probe = "probe?path=song.mp3";
        assert!(request("GET", probe, "").0.starts_with("HTTP/1.1 401"));
        let info: serde_json::Value =
            serde_json::from_slice(&request("GET", probe, &auth).1).unwrap();
        assert_eq!(info["mime"], "audio/mpeg");
        assert_eq!(info["kind"], "audio");
        assert_eq!(info["bytes"], song.len());
        assert_eq!(info["filename"], "song.mp3");
        assert_eq!(info["range_supported"], true);
        assert_eq!(info["previewable"], true);
        assert!(head.contains(&format!("ETag: {}", info["etag"].as_str().unwrap())));
        assert!(request("HEAD", probe, &auth).1.is_empty());
        for ext in ["svg", "pdf"] {
            let (head, _) = request("GET", &format!("local?path=test.{ext}"), &auth);
            assert!(
                head.contains("Content-Security-Policy: default-src 'none'; sandbox"),
                "{head}"
            );
            assert!(head.contains("X-Content-Type-Options: nosniff"));
            assert_eq!(
                head.contains("Content-Disposition: attachment; filename=\"test.pdf\""),
                ext == "pdf"
            );
        }
    }

    #[test]
    fn range_boundaries_and_malformed_inputs() {
        assert_eq!(range("bytes=1-", CHUNK + 2), Some((1, CHUNK)));
        assert_eq!(range("bytes=2-9999999", CHUNK + 50), Some((2, CHUNK + 1)));
        assert_eq!(range("bytes=-4194305", CHUNK + 50), Some((49, CHUNK + 48)));
        assert_eq!(range("bytes=-9999999", CHUNK + 50), Some((0, CHUNK - 1)));
        assert_eq!(range("bytes=-5", 12), Some((7, 11)));
        assert_eq!(range("bytes=2-999", 12), Some((2, 11)));
        for value in [
            "bytes=0-1,3-4",
            "bytes=-0",
            "bytes=12-",
            "bytes=3-1",
            "items=0-1",
            "bytes=+1-",
            "bytes=-",
            "bytes=0-18446744073709551616",
        ] {
            assert_eq!(range(value, 12), None, "{value}");
        }
    }

    #[test]
    fn exact_ranges_download_headers_and_head() {
        let dir = TempDir::new("media-stream");
        let path = dir.path().join("clip.mp4");
        let mut data = b"\0\0\0\x18ftypmp42".to_vec();
        data.extend((0..4096).map(|i| i as u8));
        fs::write(&path, &data).unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(CHUNK + 100)
            .unwrap();
        let mut roots = WorkspaceRoots::new();
        roots.insert("tmp", dir.path().to_owned());
        let request = |method: &str, extra: &str| {
            let raw = format!(
                "{method} /v1/media/local?path=clip.mp4&download=1 HTTP/1.1\r\nHost: localhost\r\n{extra}\r\n\r\n"
            );
            super::super::respond(
                &parse_head(raw.as_bytes()).unwrap(),
                Some(&roots),
                None,
                None,
                None,
            )
        };
        for method in ["GET", "HEAD"] {
            let r = request(method, "Range: bytes=0-1023");
            assert_eq!(r.status, 206);
            assert_eq!(r.header("Content-Range"), Some("bytes 0-1023/4194404"));
            assert_eq!(r.header("Content-Length"), Some("1024"));
            assert_eq!(r.header("Accept-Ranges"), Some("bytes"));
            assert_eq!(
                r.header("Content-Disposition"),
                Some("attachment; filename=\"clip.mp4\"")
            );
            assert_eq!(
                r.header("Content-Security-Policy"),
                Some("default-src 'none'; sandbox")
            );
            assert_eq!(r.body, &data[..if method == "GET" { 1024 } else { 0 }]);
        }
        assert_eq!(request("GET", "Range: bytes=12-22").body, &data[12..23]);
        assert_eq!(request("GET", "Range: bytes=0-").body.len(), CHUNK as usize);
        let set_time = |nanos| {
            let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_750_000_000, nanos);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(modified)
                .unwrap();
        };
        set_time(123_456_000);
        let dated = request("HEAD", "Range: bytes=12-22");
        let tag = dated.header("ETag").unwrap();
        assert_eq!(request("HEAD", "").header("ETag"), Some(tag));
        assert_eq!(
            request("GET", &format!("Range: bytes=12-22\r\nIf-Range: {tag}")).body,
            &data[12..23]
        );
        let date = dated.header("Last-Modified").unwrap();
        assert_eq!(
            request("GET", &format!("Range: bytes=12-22\r\nIf-Range: {date}")).body,
            &data[12..23]
        );
        set_time(123_457_000);
        let changed = request("HEAD", &format!("Range: bytes=12-22\r\nIf-Range: {tag}"));
        assert_eq!(changed.status, 200);
        assert_eq!(changed.header("Last-Modified"), Some(date));
        assert_ne!(changed.header("ETag"), Some(tag));
        let invalid = request("GET", "Range: bytes=9999999-");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&invalid.body).unwrap(),
            serde_json::json!({"ok":false,"error":"range_not_satisfiable"})
        );
        assert_eq!(invalid.status, 416);
        assert_eq!(invalid.header("Content-Range"), Some("bytes */4194404"));
        assert_eq!(
            request("HEAD", "Range: bytes=0-1\r\nIf-Range: \"old\"").status,
            200
        );
    }
}
