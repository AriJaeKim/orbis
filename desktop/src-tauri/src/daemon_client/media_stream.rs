//! One bounded, range-aware binary exchange with the loopback daemon.
use super::super::{
    build_request, connect_loopback, parse_reply, remaining, DaemonClientError, DaemonErrorCode,
    LocalApi, HEAD_END,
};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// Largest window one `Range` request may ask for.
pub(crate) const RANGE_CAP: u64 = 4 * 1024 * 1024;
/// Largest body for a request without a range: the daemon's biggest media file.
pub(crate) const FULL_CAP: usize = 64 * 1024 * 1024;
const MAX_HEAD_BYTES: usize = 8 * 1024;
const DEADLINE: Duration = Duration::from_secs(30);
/// Daemon reply headers that reach the WebView. `Set-Cookie` and `Cross-Origin-Resource-Policy`
/// are deliberately absent: the app origin differs from the media scheme's.
const FORWARDED: [&str; 7] = [
    "content-type",
    "content-length",
    "content-range",
    "accept-ranges",
    "content-disposition",
    "etag",
    "last-modified",
];

#[derive(Debug)]
pub(crate) struct MediaReply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: Vec<u8>,
}

impl MediaReply {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn number(s: &str) -> Option<u64> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// Accept exactly one `bytes=` range and narrow it to [`RANGE_CAP`]. `None` means unsatisfiable.
pub(crate) fn clamp_range(value: &str) -> Option<String> {
    let (from, to) = value.strip_prefix("bytes=")?.split_once('-')?;
    if from.is_empty() {
        let suffix = number(to)?;
        return (suffix > 0).then(|| format!("bytes=-{}", suffix.min(RANGE_CAP)));
    }
    let start = number(from)?;
    let cap = start.saturating_add(RANGE_CAP - 1);
    let end = if to.is_empty() {
        cap
    } else {
        number(to)?.min(cap)
    };
    (start <= end).then(|| format!("bytes={start}-{end}"))
}

/// A validator the daemon may compare before honouring a range: visible ASCII only.
pub(crate) fn if_range_value(value: &str) -> Option<&str> {
    let visible = value.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
    (!value.is_empty() && value.len() <= 256 && visible).then_some(value)
}

/// `range` must already have passed [`clamp_range`], `if_range` [`if_range_value`].
pub(crate) fn request_bytes(
    api: &LocalApi,
    method: &str,
    target: &str,
    range: Option<&str>,
    if_range: Option<&str>,
) -> Vec<u8> {
    let mut request = build_request(api, method, target, None);
    if let Some(range) = range {
        request.truncate(request.len() - 2);
        request.extend_from_slice(format!("Range: {range}\r\n").as_bytes());
        if let Some(validator) = if_range {
            request.extend_from_slice(format!("If-Range: {validator}\r\n").as_bytes());
        }
        request.extend_from_slice(b"\r\n");
    }
    request
}

pub(crate) fn parse_media_reply(
    method: &str,
    mut wire: Vec<u8>,
) -> Result<MediaReply, DaemonClientError> {
    let reply = wire.as_slice();
    let malformed = || DaemonClientError::new(DaemonErrorCode::MalformedResponse);
    let end = reply
        .windows(HEAD_END.len())
        .position(|w| w == HEAD_END)
        .ok_or_else(malformed)?;
    if end > MAX_HEAD_BYTES {
        return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
    }
    // A HEAD reply declares the length of a body it does not send.
    let (status, head, body) = if method == "HEAD" {
        if reply.len() != end + HEAD_END.len() {
            return Err(malformed());
        }
        let head = std::str::from_utf8(&reply[..end]).map_err(|_| malformed())?;
        let status = head
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse().ok())
            .ok_or_else(malformed)?;
        (status, head, &reply[reply.len()..])
    } else {
        parse_reply(reply)?
    };
    let mut headers: Vec<(&'static str, String)> = Vec::new();
    for line in head.split("\r\n").skip(1) {
        let (key, value) = line.split_once(':').ok_or_else(malformed)?;
        let Some(name) = FORWARDED
            .iter()
            .find(|name| key.trim().eq_ignore_ascii_case(name))
        else {
            continue;
        };
        if headers.iter().any(|(seen, _)| seen == name) {
            return Err(malformed());
        }
        headers.push((name, value.trim().to_owned()));
    }
    // Drop the head in place: a full reply can be tens of mebibytes, too large to copy.
    let start = wire.len() - body.len();
    wire.drain(..start);
    let reply = MediaReply {
        status,
        headers,
        body: wire,
    };
    // A truncated download must never look complete.
    if method == "GET" && reply.header("content-length").is_none() {
        return Err(malformed());
    }
    Ok(reply)
}

pub(crate) fn fetch(
    api: &LocalApi,
    method: &str,
    target: &str,
    range: Option<&str>,
    if_range: Option<&str>,
) -> Result<MediaReply, DaemonClientError> {
    let unreachable = || DaemonClientError::new(DaemonErrorCode::Unreachable);
    let limit = MAX_HEAD_BYTES
        + HEAD_END.len()
        // A stale If-Range makes the daemon answer with the whole file.
        + if range.is_some() && if_range.is_none() {
            RANGE_CAP as usize
        } else {
            FULL_CAP
        };
    let mut stream = connect_loopback(api.addr())?;
    let deadline = Instant::now() + DEADLINE;
    stream
        .set_write_timeout(Some(remaining(deadline)?))
        .and_then(|()| stream.write_all(&request_bytes(api, method, target, range, if_range)))
        .map_err(|_| unreachable())?;
    let mut reply = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        stream
            .set_read_timeout(Some(remaining(deadline)?))
            .map_err(|_| unreachable())?;
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) if reply.len() + n > limit => {
                return Err(DaemonClientError::new(DaemonErrorCode::ResponseTooLarge));
            }
            Ok(n) => reply.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(unreachable()),
        }
    }
    parse_media_reply(method, reply)
}
