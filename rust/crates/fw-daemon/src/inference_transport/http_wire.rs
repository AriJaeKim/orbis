use super::error::{NativeHarnessError, sanitize_error_text};
use super::secrets::SecretValue;
use super::transport::{
    ChatTransportRequest, ChatTransportResponse, SocketTimeoutControl, ensure_before_deadline,
    remaining_before_deadline,
};
use super::{MAX_RESPONSE_HEADER_BYTES, MAX_RESPONSE_HEADERS};
use std::{
    io::{self, Read},
    time::Instant,
};

/// Maximum bytes allowed for a single HTTP/1.1 chunk-size line (excluding CRLF).
pub(crate) const MAX_CHUNK_SIZE_LINE_BYTES: usize = 1024;
/// Maximum cumulative wire bytes allowed for HTTP/1.1 chunked trailers.
const MAX_CHUNK_TRAILER_BYTES: usize = MAX_RESPONSE_HEADER_BYTES;
/// Maximum number of HTTP/1.1 chunked trailer header lines.
const MAX_CHUNK_TRAILER_HEADERS: usize = MAX_RESPONSE_HEADERS;
/// Maximum cumulative framing overhead bytes above `max_response_bytes` in chunked responses.
const MAX_CHUNKED_WIRE_OVERHEAD_BYTES: usize = 64 * 1024;
/// Maximum consecutive 1xx informational response blocks consumed before the final response.
pub(crate) const MAX_INFORMATIONAL_RESPONSES: usize = 4;

const READ_BUF_SIZE: usize = 8 * 1024;
pub(crate) const HEADER_END: &[u8] = b"\r\n\r\n";

fn validate_header_token(name: &str, value: &str) -> Result<(), NativeHarnessError> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(NativeHarnessError::InvalidConfig(
            "invalid HTTP header name".into(),
        ));
    }
    if value
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
    {
        return Err(NativeHarnessError::InvalidConfig(
            "HTTP header value contains forbidden control characters".into(),
        ));
    }
    if name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("authorization")
    {
        return Err(NativeHarnessError::InvalidConfig(format!(
            "extra_headers cannot override reserved header {name}"
        )));
    }
    Ok(())
}

pub(crate) fn encode_http_request(request: &ChatTransportRequest) -> Result<Vec<u8>, NativeHarnessError> {
    let mut head = String::with_capacity(256);
    head.push_str("POST ");
    head.push_str(request.endpoint.path());
    head.push_str(" HTTP/1.1\r\n");
    head.push_str("Host: ");
    head.push_str(&request.endpoint.host_header());
    head.push_str("\r\n");
    head.push_str("Content-Type: application/json\r\n");
    head.push_str("Accept: application/json\r\n");
    head.push_str("Connection: close\r\n");
    head.push_str(&format!("Content-Length: {}\r\n", request.body_json.len()));

    if let Some(token) = &request.authorization_bearer {
        head.push_str("Authorization: Bearer ");
        head.push_str(token.expose());
        head.push_str("\r\n");
    }

    for (name, value) in &request.extra_headers {
        validate_header_token(name, value)?;
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");

    let mut out = head.into_bytes();
    out.extend_from_slice(&request.body_json);
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BodyFraming {
    ContentLength(usize),
    Chunked,
    ReadToEof,
}

#[derive(Debug)]
pub(crate) struct ParsedHeaders {
    status: u16,
    framing: BodyFraming,
}

pub(crate) fn parse_response_headers(
    header_bytes: &[u8],
    max_response_bytes: usize,
) -> Result<ParsedHeaders, NativeHarnessError> {
    let text = std::str::from_utf8(header_bytes).map_err(|_| {
        NativeHarnessError::ProtocolError("HTTP response headers are not valid UTF-8".into())
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        NativeHarnessError::ProtocolError("empty HTTP response status line".into())
    })?;

    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(NativeHarnessError::ProtocolError(
            "unsupported HTTP response version".into(),
        ));
    }
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NativeHarnessError::ProtocolError(
            "malformed HTTP response status code".into(),
        ));
    }
    let status: u16 = code_str.parse().map_err(|_| {
        NativeHarnessError::ProtocolError("invalid HTTP response status code".into())
    })?;

    let mut content_length: Option<usize> = None;
    let mut saw_transfer_encoding = false;
    let mut transfer_encodings: Vec<String> = Vec::new();
    let mut header_count = 0usize;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        header_count += 1;
        if header_count > MAX_RESPONSE_HEADERS {
            return Err(NativeHarnessError::ProtocolError(
                "HTTP response exceeded maximum header count".into(),
            ));
        }
        let (name, value) = line.split_once(':').ok_or_else(|| {
            NativeHarnessError::ProtocolError("malformed HTTP response header".into())
        })?;
        let name = name.trim();
        let value = value.trim();

        if name.eq_ignore_ascii_case("content-length") {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(NativeHarnessError::ProtocolError(
                    "invalid Content-Length header".into(),
                ));
            }
            let len = value
                .parse::<usize>()
                .map_err(|_| NativeHarnessError::ResponseTooLarge {
                    limit: max_response_bytes,
                })?;
            if let Some(prev) = content_length
                && prev != len
            {
                return Err(NativeHarnessError::ProtocolError(
                    "conflicting Content-Length headers".into(),
                ));
            }
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            saw_transfer_encoding = true;
            let mut had_token = false;
            for raw_tok in value.split(',') {
                let tok = raw_tok.trim();
                if tok.is_empty() {
                    continue;
                }
                had_token = true;
                transfer_encodings.push(tok.to_ascii_lowercase());
            }
            if !had_token {
                return Err(NativeHarnessError::ProtocolError(
                    "invalid empty Transfer-Encoding header".into(),
                ));
            }
        }
    }

    if saw_transfer_encoding && content_length.is_some() {
        return Err(NativeHarnessError::ProtocolError(
            "ambiguous HTTP response with both Transfer-Encoding and Content-Length".into(),
        ));
    }

    let is_chunked = if saw_transfer_encoding {
        if transfer_encodings.len() == 1 && transfer_encodings[0] == "chunked" {
            true
        } else {
            return Err(NativeHarnessError::ProtocolError(
                "unsupported or duplicate Transfer-Encoding in HTTP response".into(),
            ));
        }
    } else {
        false
    };

    if (100..=199).contains(&status) {
        if status == 101 {
            return Err(NativeHarnessError::ProtocolError(
                "unexpected HTTP 101 Switching Protocols response".into(),
            ));
        }
        if is_chunked || content_length.is_some() {
            return Err(NativeHarnessError::ProtocolError(
                "informational 1xx HTTP response must not carry body framing headers".into(),
            ));
        }
    }

    let framing = if is_chunked {
        BodyFraming::Chunked
    } else if let Some(len) = content_length {
        if len > max_response_bytes {
            return Err(NativeHarnessError::ResponseTooLarge {
                limit: max_response_bytes,
            });
        }
        BodyFraming::ContentLength(len)
    } else {
        BodyFraming::ReadToEof
    };

    Ok(ParsedHeaders { status, framing })
}

struct DeadlineReader<'a, R: Read + SocketTimeoutControl> {
    inner: &'a mut R,
    deadline: Instant,
    active_secret: Option<&'a SecretValue>,
}

impl<'a, R: Read + SocketTimeoutControl> DeadlineReader<'a, R> {
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<usize, NativeHarnessError> {
        loop {
            let remaining = remaining_before_deadline(self.deadline, "response read")?;
            self.inner.apply_read_timeout(remaining).map_err(|e| {
                NativeHarnessError::TransportIo(sanitize_error_text(
                    &format!("failed to set read timeout: {e}"),
                    self.active_secret,
                ))
            })?;
            match self.inner.read(buf) {
                Ok(n) => {
                    ensure_before_deadline(self.deadline, "response read")?;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    ensure_before_deadline(self.deadline, "response read")?;
                    return Err(NativeHarnessError::TransportIo(sanitize_error_text(
                        &format!("failed to read HTTP response: {e}"),
                        self.active_secret,
                    )));
                }
            }
        }
    }
}

pub(crate) fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

pub(crate) fn read_http_response<R: Read + SocketTimeoutControl>(
    stream: &mut R,
    max_response_bytes: usize,
    read_deadline: Instant,
    active_secret: Option<&SecretValue>,
) -> Result<ChatTransportResponse, NativeHarnessError> {
    read_with_headers(stream, max_response_bytes, read_deadline, active_secret, |_| {})
}

/// Run one request over a connected local socket. A caller that needs session
/// metadata sees only the final header block, never intermediate 1xx frames.
pub(crate) fn exchange_loopback_http(
    stream: &mut std::net::TcpStream,
    request: &[u8],
    max_response_bytes: usize,
    deadline: Instant,
    headers: impl FnOnce(&[u8]),
) -> Result<ChatTransportResponse, NativeHarnessError> {
    super::transport::write_all_with_deadline(stream, request, deadline, None)?;
    read_with_headers(stream, max_response_bytes, deadline, None, headers)
}

fn read_with_headers<R: Read + SocketTimeoutControl>(
    stream: &mut R,
    max_response_bytes: usize,
    read_deadline: Instant,
    active_secret: Option<&SecretValue>,
    headers: impl FnOnce(&[u8]),
) -> Result<ChatTransportResponse, NativeHarnessError> {
    let mut reader = DeadlineReader {
        inner: stream,
        deadline: read_deadline,
        active_secret,
    };

    // 1. Read response headers up to `\r\n\r\n`, consuming bounded 1xx informational blocks
    //    (up to MAX_INFORMATIONAL_RESPONSES) before the final HTTP response headers.
    let mut raw = Vec::with_capacity(1024);
    let mut scratch = [0u8; READ_BUF_SIZE];
    let mut informational_count = 0usize;

    let parsed = loop {
        let header_end_pos = loop {
            if let Some(pos) = find_subslice(&raw, HEADER_END) {
                if pos > MAX_RESPONSE_HEADER_BYTES {
                    return Err(NativeHarnessError::ProtocolError(
                        "HTTP response headers exceeded maximum size".into(),
                    ));
                }
                break pos;
            }
            if raw.len() > MAX_RESPONSE_HEADER_BYTES {
                return Err(NativeHarnessError::ProtocolError(
                    "HTTP response headers exceeded maximum size".into(),
                ));
            }
            let n = reader.read_chunk(&mut scratch)?;
            if n == 0 {
                return Err(NativeHarnessError::ProtocolError(
                    "unexpected EOF before end of HTTP response headers".into(),
                ));
            }
            raw.extend_from_slice(&scratch[..n]);
        };

        let candidate = parse_response_headers(&raw[..header_end_pos], max_response_bytes)?;
        let body_start = header_end_pos + HEADER_END.len();
        if (100..=199).contains(&candidate.status) {
            raw.drain(..body_start);
            informational_count += 1;
            if informational_count > MAX_INFORMATIONAL_RESPONSES {
                return Err(NativeHarnessError::ProtocolError(
                    "HTTP response exceeded maximum informational 1xx blocks".into(),
                ));
            }
            continue;
        }
        headers(&raw[..body_start]);
        raw.drain(..body_start);
        break candidate;
    };

    let initial_body = raw;

    // 2. Read body according to framing, enforcing `max_response_bytes` fail-closed.
    let body = match parsed.framing {
        BodyFraming::ContentLength(expected_len) => {
            if initial_body.len() > expected_len {
                // Trim only if exact length is already buffered; reject oversize above cap
                // (already checked expected_len <= max_response_bytes).
                initial_body[..expected_len].to_vec()
            } else {
                let mut body = Vec::with_capacity(expected_len);
                body.extend_from_slice(&initial_body);
                while body.len() < expected_len {
                    let remaining = expected_len - body.len();
                    let to_read = remaining.min(scratch.len());
                    let n = reader.read_chunk(&mut scratch[..to_read])?;
                    if n == 0 {
                        return Err(NativeHarnessError::ProtocolError(
                            "truncated HTTP response body (EOF before Content-Length)".into(),
                        ));
                    }
                    body.extend_from_slice(&scratch[..n]);
                }
                body
            }
        }
        BodyFraming::ReadToEof => {
            if initial_body.len() > max_response_bytes {
                return Err(NativeHarnessError::ResponseTooLarge {
                    limit: max_response_bytes,
                });
            }
            let mut body = initial_body;
            loop {
                let n = reader.read_chunk(&mut scratch)?;
                if n == 0 {
                    break;
                }
                if body.len().saturating_add(n) > max_response_bytes {
                    return Err(NativeHarnessError::ResponseTooLarge {
                        limit: max_response_bytes,
                    });
                }
                body.extend_from_slice(&scratch[..n]);
            }
            body
        }
        BodyFraming::Chunked => decode_chunked_body(&mut reader, initial_body, max_response_bytes)?,
    };

    Ok(ChatTransportResponse {
        status: parsed.status,
        body,
    })
}

include!("http_wire/chunked.rs");
