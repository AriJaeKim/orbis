use super::*;

pub(crate) fn loopback_request(
    endpoint: &LocalApiEndpoint,
    method: &str,
    route: &str,
    body: &str,
    deadline: Instant,
) -> Option<Value> {
    if !endpoint.addr.ip().is_loopback() {
        return None;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let mut stream = TcpStream::connect_timeout(&endpoint.addr, remaining).ok()?;
    let write_budget = deadline.saturating_duration_since(Instant::now());
    if write_budget.is_zero() {
        return None;
    }
    use fw_core::trace_context::{Hop, Span};
    let mut trace = Span::outbound(Hop::Hook);
    trace.set_success(false);
    let trace_headers = trace.context().headers();
    stream.set_write_timeout(Some(write_budget)).ok()?;
    write!(
        stream,
        "{method} {route} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nAccept: application/json\r\nConnection: close\r\n{trace_headers}",
        endpoint.addr, endpoint.token
    )
    .ok()?;
    if !body.is_empty() {
        write!(
            stream,
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        )
        .ok()?;
    }
    stream.write_all(b"\r\n").ok()?;
    stream.write_all(body.as_bytes()).ok()?;

    let response = read_http_json_response(&mut stream, deadline);
    trace.set_success(response.is_some());
    response
}

fn read_http_json_response(stream: &mut TcpStream, deadline: Instant) -> Option<Value> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return None;
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return None;
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return None;
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()]).ok()?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines.next()?.splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return None;
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|&code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(&code))?;
    if !(HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status) {
        return None;
    }

    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line.split_once(':')?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return None;
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return None;
            }
            let parsed = value
                .trim()
                .parse::<usize>()
                .ok()
                .filter(|&len| len <= MAX_HTTP_RESPONSE_BYTES)?;
            content_length = Some(parsed);
        }
    }

    let body_slice = match content_length {
        Some(len) => {
            let end = header_end.checked_add(len)?;
            if received.len() > end {
                return None;
            }
            while received.len() < end {
                let remaining = end - received.len();
                if !read_more(stream, deadline, &mut received, remaining)? {
                    return None;
                }
            }
            &received[header_end..end]
        }
        None => {
            let max_total = header_end + MAX_HTTP_RESPONSE_BYTES;
            while received.len() <= max_total {
                if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
                    break;
                }
            }
            if received.len() > max_total {
                return None;
            }
            &received[header_end..]
        }
    };

    parse_strict(body_slice, strict_limits(MAX_HTTP_RESPONSE_BYTES)).ok()
}

fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Option<bool> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    stream.set_read_timeout(Some(remaining)).ok()?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream.read(&mut chunk[..cap]).ok()?;
    if count == 0 {
        return Some(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Some(true)
}
