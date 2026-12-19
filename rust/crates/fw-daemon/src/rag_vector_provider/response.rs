//! Bounded HTTP reads for a loopback embedding request.
use super::*;

/// Time left before `deadline`, or [`EmbedError::Timeout`] once it has passed.
pub(super) fn time_left(deadline: Instant) -> Result<Duration, EmbedError> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())
        .ok_or(EmbedError::Timeout)
}

pub(super) fn map_io_error(error: io::Error) -> EmbedError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => EmbedError::Timeout,
        _ => EmbedError::Unavailable,
    }
}

/// `(header_len, content_length)` once the status line and headers are complete and the
/// reply is a plain `200`; `None` while the head is still partial.
fn parse_response_head(buf: &[u8]) -> Result<Option<(usize, Option<usize>)>, EmbedError> {
    let mut headers = [httparse::EMPTY_HEADER; MAX_RESPONSE_HEADERS];
    let mut response = httparse::Response::new(&mut headers);
    let header_len = match response.parse(buf) {
        Ok(httparse::Status::Complete(len)) => len,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(EmbedError::Unavailable),
    };
    if response.code != Some(200) {
        return Err(EmbedError::Unavailable);
    }
    let mut content_length = None;
    for header in response.headers.iter() {
        if header.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(EmbedError::Unavailable);
        }
        if header.name.eq_ignore_ascii_case("content-length") {
            content_length = Some(
                std::str::from_utf8(header.value)
                    .ok()
                    .and_then(|text| text.trim().parse::<usize>().ok())
                    .ok_or(EmbedError::Unavailable)?,
            );
        }
    }
    Ok(Some((header_len, content_length)))
}

/// Read a `200` reply body within `deadline`, never holding more than
/// [`MAX_EMBED_RESPONSE_BYTES`] of the raw response.
pub(super) fn read_response_body(stream: &mut TcpStream, deadline: Instant) -> Result<Vec<u8>, EmbedError> {
    let mut buf: Vec<u8> = Vec::with_capacity(READ_CHUNK_BYTES);
    let mut chunk = [0_u8; READ_CHUNK_BYTES];
    let mut head: Option<(usize, Option<usize>)> = None;
    loop {
        if head.is_none() {
            head = parse_response_head(&buf)?;
        }
        if let Some((header_len, Some(content_length))) = head {
            let total = header_len.saturating_add(content_length);
            if total > MAX_EMBED_RESPONSE_BYTES {
                return Err(EmbedError::Unavailable);
            }
            if buf.len() >= total {
                return Ok(buf[header_len..total].to_vec());
            }
        }
        stream
            .set_read_timeout(Some(time_left(deadline)?))
            .map_err(map_io_error)?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                buf.extend_from_slice(&chunk[..read]);
                if buf.len() > MAX_EMBED_RESPONSE_BYTES {
                    return Err(EmbedError::Unavailable);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(map_io_error(error)),
        }
    }
    // Connection closed: a body without Content-Length ends at EOF; a short one is truncated.
    match head {
        Some((header_len, None)) => Ok(buf[header_len..].to_vec()),
        _ => Err(EmbedError::Unavailable),
    }
}
