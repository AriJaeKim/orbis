use crate::{
    HEAD_END, LICENSE_IMPORT_PATH, MAX_BODY_BYTES, MAX_HEADERS, MAX_REQUEST_BYTES, RUN_ID_HEADER,
    Response, authority, error, loopback_host,
};
use fw_core::license::MAX_LICENSE_BYTES;
use std::borrow::Cow;
pub fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}
pub fn is_token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(is_tchar)
}
pub fn valid_value(s: &str) -> bool {
    s.bytes().all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
}
pub fn valid_target(s: &str) -> bool {
    s.starts_with('/') && s.bytes().all(|b| (0x21..0x7f).contains(&b))
}

/// Whether a proxy's `X-Forwarded-Proto` may mark this request as HTTPS.
///
/// The header is a claim, and the peer that sent it is not known here. The one proxy in
/// front of this daemon, Tailscale Serve, ends TLS for a MagicDNS name or on loopback, so
/// a claim for any other authority is ignored. A repeated or list value is ignored too:
/// Serve overwrites the header, so a second value came from someone else. The result only
/// picks the cookie's `Secure` attribute and the expected `Origin` scheme. It never
/// authenticates; `peer_source` and `peer_verify` do that from the socket.
fn forwarded_https(host: Option<&str>, claim: Option<&str>) -> bool {
    claim.is_some_and(|proto| proto.eq_ignore_ascii_case("https"))
        && (authority::is_strict_loopback_host(host)
            || host
                .and_then(authority::parse_authority)
                .is_some_and(|a| authority::is_tailscale_magicdns_host(&a.name)))
}

pub struct Head<'a> {
    pub tls_group: &'static str,
    /// True for a TLS socket, set by the caller, or a [`forwarded_https`] claim.
    pub secure_cookie: bool,
    pub host: Option<&'a str>,
    pub origin: Option<&'a str>,
    pub method: &'a str,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub range: Option<&'a str>,
    pub if_range: Option<&'a str>,
    pub if_match: Option<&'a str>,
    pub if_none_match: Option<&'a str>,
    pub if_modified_since: Option<&'a str>,
    pub authorization: Option<&'a str>,
    pub cookie: Option<&'a str>,
    pub accept: Option<Cow<'a, str>>,
    pub accept_encoding: Option<Cow<'a, str>>,
    pub last_event_id: Option<&'a str>,
    /// `X-FW-Run-Id`: the delegated run that sends this request.
    pub fw_run_id: Option<&'a str>,
    pub content_type: Option<&'a str>,
    pub content_length: Option<u64>,
    pub body_start: usize,
    pub body: &'a [u8],
}

/// Parses the request line and headers without requiring the POST body to have
/// been read yet. Body-length enforcement happens in `preflight_head` after
/// route lookup, Bearer authentication, and method checks.
pub fn parse_head(raw: &[u8]) -> Result<Head<'_>, Response> {
    parse_head_with_persistence(raw).map(|(head, _)| head)
}

/// An explicit close or upgrade wins across all Connection fields. Preserve
/// the distinction for endpoints whose clients still use EOF framing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Persistence {
    Close,
    Default,
    KeepAlive,
}

pub fn parse_head_with_persistence(raw: &[u8]) -> Result<(Head<'_>, Persistence), Response> {
    let end = raw.windows(HEAD_END.len()).position(|w| w == HEAD_END);
    let end = match end {
        Some(e) if e + HEAD_END.len() > MAX_REQUEST_BYTES => {
            return Err(error(431, "request_header_too_large"));
        }
        None if raw.len() > MAX_REQUEST_BYTES => {
            return Err(error(431, "request_header_too_large"));
        }
        None => return Err(error(400, "malformed_request")),
        Some(e) => e,
    };
    let head = std::str::from_utf8(&raw[..end]).map_err(|_| error(400, "malformed_request"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(error(400, "malformed_request_line"));
    };
    if !is_token(method) || !valid_target(target) {
        return Err(error(400, "malformed_request_line"));
    }
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(if version.starts_with("HTTP/") {
            error(505, "http_version_not_supported")
        } else {
            error(400, "malformed_request_line")
        });
    }
    let mut close = false;
    let mut keep_alive = false;
    let mut host = None;
    let mut origin = None;
    let mut range = None;
    let mut if_range = None;
    let mut if_match = None;
    let mut if_none_match = None;
    let mut forwarded_proto = None;
    let mut if_modified_since = None;
    let mut authorization = None;
    let mut cookie = None;
    let mut accept: Option<Cow<'_, str>> = None;
    let mut accept_encoding: Option<Cow<'_, str>> = None;
    let mut last_event_id = None;
    let mut fw_run_id = None;
    let mut content_type = None;
    let mut content_length = None;
    let mut count = 0;
    for line in lines {
        count += 1;
        if count > MAX_HEADERS {
            return Err(error(431, "too_many_headers"));
        }
        // Rejects obs-fold continuation lines and bare LF framing.
        let Some((name, value)) = line.split_once(':') else {
            return Err(error(400, "malformed_header"));
        };
        if !is_token(name) || !valid_value(value) {
            return Err(error(400, "malformed_header"));
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("connection") {
            for token in value.split(',').map(str::trim) {
                if token.eq_ignore_ascii_case("keep-alive") {
                    keep_alive = true;
                } else {
                    // Unknown hop-by-hop options also disable reuse.
                    close = true;
                }
            }
        } else if name.eq_ignore_ascii_case("upgrade") || name.eq_ignore_ascii_case("expect") {
            close = true;
        } else if name.eq_ignore_ascii_case("host") {
            if host.replace(value).is_some() {
                return Err(error(400, "duplicate_host"));
            }
        } else if name.eq_ignore_ascii_case("origin") {
            // Repeated Origin fields can never identify a single caller.
            origin = Some(if origin.is_some() { "" } else { value });
        } else if name.eq_ignore_ascii_case("x-forwarded-proto") {
            forwarded_proto = Some(if forwarded_proto.is_some() { "" } else { value });
        } else if name.eq_ignore_ascii_case("if-modified-since") {
            // Repeated dates are invalid. Keep an unparseable sentinel for all repeats.
            if_modified_since = Some(if if_modified_since.is_some() {
                ""
            } else {
                value
            });
        } else if name.eq_ignore_ascii_case("range") {
            // Repeated lines describe a multipart range, unsupported by the media route.
            range = Some(if range.is_some() { "" } else { value });
        } else if name.eq_ignore_ascii_case("if-range") {
            if if_range.replace(value).is_some() {
                return Err(error(400, "duplicate_if_range"));
            }
        } else if name.eq_ignore_ascii_case("if-match") {
            if if_match.replace(value).is_some() {
                return Err(error(400, "duplicate_if_match"));
            }
        } else if name.eq_ignore_ascii_case("if-none-match") {
            if if_none_match.replace(value).is_some() {
                return Err(error(400, "duplicate_if_none_match"));
            }
        } else if name.eq_ignore_ascii_case("authorization") {
            if authorization.replace(value).is_some() {
                return Err(error(400, "duplicate_authorization"));
            }
        } else if name.eq_ignore_ascii_case("cookie") {
            if cookie.replace(value).is_some() {
                return Err(error(400, "duplicate_cookie"));
            }
        } else if name.eq_ignore_ascii_case("accept") {
            match &mut accept {
                None => accept = Some(Cow::Borrowed(value)),
                Some(existing) => {
                    let mut combined = String::with_capacity(existing.len() + 2 + value.len());
                    combined.push_str(existing);
                    combined.push_str(", ");
                    combined.push_str(value);
                    *existing = Cow::Owned(combined);
                }
            }
        } else if name.eq_ignore_ascii_case("accept-encoding") {
            match &mut accept_encoding {
                None => accept_encoding = Some(Cow::Borrowed(value)),
                Some(existing) => {
                    let mut combined = String::with_capacity(existing.len() + 2 + value.len());
                    combined.push_str(existing);
                    combined.push_str(", ");
                    combined.push_str(value);
                    *existing = Cow::Owned(combined);
                }
            }
        } else if name.eq_ignore_ascii_case("last-event-id") {
            if last_event_id.replace(value).is_some() {
                return Err(error(400, "duplicate_last_event_id"));
            }
        } else if name.eq_ignore_ascii_case(RUN_ID_HEADER) {
            // One run identity per request; a repeat could hide the real caller.
            if fw_run_id.replace(value).is_some() {
                return Err(error(400, "duplicate_fw_run_id"));
            }
        } else if name.eq_ignore_ascii_case("content-type") {
            if content_type.replace(value).is_some() {
                return Err(error(400, "duplicate_content_type"));
            }
        } else if name.eq_ignore_ascii_case("content-length") {
            let n: u64 = value
                .parse()
                .ok()
                .filter(|_| value.bytes().all(|b| b.is_ascii_digit()))
                .ok_or_else(|| error(400, "malformed_header"))?;
            if content_length.replace(n).is_some() {
                return Err(error(400, "duplicate_content_length"));
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(error(400, "transfer_encoding_not_allowed"));
        }
    }
    match host {
        Some(h) if loopback_host(h) => {}
        None if version == "HTTP/1.0" => {}
        _ => return Err(error(400, "invalid_host")),
    }
    let body_start = end + HEAD_END.len();
    let body = &raw[body_start..];
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };
    let persistence = if close || (version == "HTTP/1.0" && !keep_alive) {
        Persistence::Close
    } else if keep_alive {
        Persistence::KeepAlive
    } else {
        Persistence::Default
    };
    let head = Head {
        tls_group: "unknown",
        secure_cookie: forwarded_https(host, forwarded_proto),
        host,
        origin,
        method,
        path,
        query,
        range,
        if_range,
        if_match,
        if_none_match,
        if_modified_since,
        authorization,
        cookie,
        accept,
        accept_encoding,
        last_event_id,
        fw_run_id,
        content_type,
        content_length,
        body_start,
        body,
    };
    Ok((head, persistence))
}

/// Parses a complete request (used by `sse::authorize_stream_request`).
pub fn parse(raw: &[u8]) -> Result<Head<'_>, Response> {
    let head = parse_head(raw)?;
    if matches!(head.method, "POST" | "PUT" | "PATCH") {
        if let Some(n) = head.content_length {
            if n > if head.path == LICENSE_IMPORT_PATH {
                MAX_LICENSE_BYTES
            } else {
                MAX_BODY_BYTES
            } as u64
            {
                return Err(error(413, "payload_too_large"));
            }
            if head.body.len() as u64 != n {
                return Err(error(400, "malformed_request"));
            }
        } else if !head.body.is_empty() {
            return Err(error(400, "missing_content_length"));
        }
    } else if head.content_length.is_some_and(|n| n > 0) || !head.body.is_empty() {
        return Err(error(413, "request_body_not_allowed"));
    }
    Ok(head)
}

#[cfg(test)]
mod tests {
    use super::{Persistence, parse_head, parse_head_with_persistence};

    #[test]
    fn connection_policy_is_per_request_and_close_wins() {
        for (version, extra, expected) in [
            ("1.1", "", Persistence::Default),
            ("1.0", "", Persistence::Close),
            ("1.0", "connection: Keep-Alive\r\n", Persistence::KeepAlive),
            // Browsers send this themselves; fetch() does not let a page set it.
            ("1.1", "Connection: keep-alive\r\n", Persistence::KeepAlive),
            ("1.1", "Connection: keep-alive, CLOSE\r\n", Persistence::Close),
            ("1.1", "Connection: close\r\nConnection: keep-alive\r\n", Persistence::Close),
            ("1.1", "Connection: Upgrade\r\n", Persistence::Close),
            ("1.1", "Upgrade: websocket\r\n", Persistence::Close),
        ] {
            let raw = format!("GET / HTTP/{version}\r\nHost: localhost\r\n{extra}\r\n");
            let (_, policy) = parse_head_with_persistence(raw.as_bytes()).unwrap();
            assert_eq!(policy, expected, "{raw}");
        }
    }

    #[test]
    fn ambiguous_framing_cannot_opt_into_keep_alive() {
        for extra in [
            "Content-Length: 0\r\nContent-Length: 0",
            "Content-Length: 0\r\nTransfer-Encoding: chunked",
            "Content-Length: +1",
            "Content-Length : 1",
            "Transfer-Encoding: identity",
        ] {
            let raw = format!("POST / HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n{extra}\r\n\r\n");
            assert!(parse_head_with_persistence(raw.as_bytes()).is_err());
        }
    }

    #[test]
    fn range_headers_preserve_single_values_and_reject_ambiguity() {
        let raw = b"GET / HTTP/1.1\r\nHost: localhost\r\nrAnGe: bytes=7-\r\nIf-Range: \"v1\"\r\n\r\n";
        let head = parse_head(raw).unwrap();
        assert_eq!(head.range, Some("bytes=7-"));
        assert_eq!(head.if_range, Some("\"v1\""));
        let raw = b"GET / HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-1\r\nRange: bytes=2-3\r\n\r\n";
        assert_eq!(parse_head(raw).unwrap().range, Some(""));
        let raw = b"GET / HTTP/1.1\r\nHost: localhost\r\nIf-Range: a\r\nIf-Range: b\r\n\r\n";
        assert!(parse_head(raw).is_err());
    }

    fn secure(host: &str, headers: &str) -> bool {
        let raw = format!("GET / HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n");
        parse_head(raw.as_bytes()).ok().unwrap().secure_cookie
    }

    #[test]
    fn forwarded_proto_counts_only_for_hosts_the_local_proxy_serves() {
        const HTTPS: &str = "X-Forwarded-Proto: https\r\n";
        for host in [
            "127.0.0.1:7777",
            "localhost",
            "[::1]:7777",
            "box.tail1234.ts.net",
        ] {
            assert!(secure(host, HTTPS), "{host}");
            assert!(!secure(host, ""), "{host}");
        }
        // No proxy ends TLS for a raw tailnet address: the sender made this up.
        for host in ["100.64.0.9:39180", "[fd7a:115c:a1e0::9]:39180"] {
            assert!(!secure(host, HTTPS), "{host}");
        }
    }

    #[test]
    fn ambiguous_forwarded_proto_is_not_https() {
        const HOST: &str = "box.tail1234.ts.net";
        for headers in [
            "X-Forwarded-Proto: http\r\n",
            "X-Forwarded-Proto: https, http\r\n",
            "X-Forwarded-Proto: http\r\nX-Forwarded-Proto: https\r\n",
            "X-Forwarded-Proto: https\r\nx-forwarded-proto: https\r\n",
            "X-Forwarded-Proto: https\r\nx-forwarded-proto: https\r\nX-Forwarded-Proto: https\r\n",
            "X-Forwarded-Scheme: https\r\n",
        ] {
            assert!(!secure(HOST, headers), "{headers}");
        }
    }

    #[test]
    fn leading_zero_port_is_refused() {
        for host in ["127.0.0.1:00080", "[::1]:080", "box.tail1234.ts.net:0443"] {
            let raw = format!("GET / HTTP/1.1\r\nHost: {host}\r\n\r\n");
            assert!(parse_head(raw.as_bytes()).is_err(), "{host}");
        }
    }
}
