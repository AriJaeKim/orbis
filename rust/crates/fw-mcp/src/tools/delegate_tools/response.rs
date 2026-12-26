fn read_more(
    stream: &mut TcpStream,
    deadline: Instant,
    bytes: &mut Vec<u8>,
    limit: usize,
) -> Result<bool, CallError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(CallError::Timeout);
    }
    stream
        .set_read_timeout(Some(remaining))
        .map_err(|_| CallError::Timeout)?;
    let mut chunk = [0u8; HTTP_READ_CHUNK_BYTES];
    let cap = limit.min(chunk.len());
    let count = stream
        .read(&mut chunk[..cap])
        .map_err(|_| CallError::Timeout)?;
    if count == 0 {
        return Ok(false);
    }
    bytes.extend_from_slice(&chunk[..count]);
    Ok(true)
}

fn read_response(stream: &mut TcpStream, deadline: Instant) -> Result<DaemonResponse, CallError> {
    let mut received = Vec::new();
    let header_end = loop {
        if let Some(pos) = received
            .windows(HTTP_HEADER_TERMINATOR.len())
            .position(|win| win == HTTP_HEADER_TERMINATOR)
        {
            break pos + HTTP_HEADER_TERMINATOR.len();
        }
        if received.len() >= MAX_HTTP_HEADERS_BYTES {
            return Err(CallError::InvalidResponse);
        }
        if !read_more(stream, deadline, &mut received, HTTP_READ_CHUNK_BYTES)? {
            return Err(CallError::InvalidResponse);
        }
    };
    if header_end > MAX_HTTP_HEADERS_BYTES {
        return Err(CallError::InvalidResponse);
    }

    let head = std::str::from_utf8(&received[..header_end - HTTP_HEADER_TERMINATOR.len()])
        .map_err(|_| CallError::InvalidResponse)?;
    let mut lines = head.split("\r\n");
    let mut status_parts = lines
        .next()
        .ok_or(CallError::InvalidResponse)?
        .splitn(HTTP_STATUS_LINE_PARTS, ' ');
    if !matches!(status_parts.next(), Some("HTTP/1.1" | "HTTP/1.0")) {
        return Err(CallError::InvalidResponse);
    }
    let status = status_parts
        .next()
        .filter(|code| code.len() == HTTP_STATUS_CODE_LEN)
        .and_then(|code| code.parse::<u16>().ok())
        .filter(|code| (HTTP_STATUS_VALID_MIN..=HTTP_STATUS_VALID_MAX).contains(code))
        .ok_or(CallError::InvalidResponse)?;

    let mut content_length: Option<usize> = None;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(CallError::InvalidResponse)?;
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(CallError::InvalidResponse);
        }
        if key.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err(CallError::InvalidResponse);
            }
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|&len| len <= MAX_HTTP_RESPONSE_BYTES)
                    .ok_or(CallError::InvalidResponse)?,
            );
        }
    }

    let body = match content_length {
        Some(len) => {
            let end = header_end
                .checked_add(len)
                .ok_or(CallError::InvalidResponse)?;
            if received.len() > end {
                return Err(CallError::InvalidResponse);
            }
            while received.len() < end {
                let want = end - received.len();
                if !read_more(stream, deadline, &mut received, want)? {
                    return Err(CallError::InvalidResponse);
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
                return Err(CallError::InvalidResponse);
            }
            &received[header_end..]
        }
    };

    let ok = (HTTP_STATUS_OK_MIN..=HTTP_STATUS_OK_MAX).contains(&status);
    let parsed = if body.iter().all(u8::is_ascii_whitespace) {
        None
    } else {
        match parse_strict_bytes(body, MAX_FILE_JSON_DEPTH) {
            Ok(value) => Some(value),
            // A success must carry valid JSON; an error body is informational only.
            Err(_) if ok => return Err(CallError::InvalidResponse),
            Err(_) => None,
        }
    };
    Ok(DaemonResponse {
        status,
        body: parsed,
    })
}
