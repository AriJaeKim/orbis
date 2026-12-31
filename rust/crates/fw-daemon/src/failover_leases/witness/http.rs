//! Bounded HTTPS calls to a witness store.
use super::*;

pub(super) struct Reply {
    pub(super) status: u16,
    pub(super) etag: Option<String>,
    pub(super) date: Option<DateTime<Utc>>,
    pub(super) body: Vec<u8>,
}

pub(super) type Headers<'a> = [(&'a str, &'a str)];
pub(super) type Transport = dyn Fn(&str, &Url, &Headers, &[u8], Instant) -> Result<Reply> + Send + Sync;

pub(super) fn https(method: &str, url: &Url, headers: &Headers, body: &[u8], deadline: Instant) -> Result<Reply> {
    let down = |_| WitnessError::Unreachable;
    let host = url.host_str().ok_or(WitnessError::Unreachable)?;
    let addrs = resolve_public_addrs_with_deadline(url, deadline).map_err(|_| WitnessError::Unreachable)?;
    let socket = addrs
        .iter()
        .find_map(|addr| {
            let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
            TcpStream::connect_timeout(addr, left.min(CONNECT_TIMEOUT)).ok()
        })
        .ok_or(WitnessError::Unreachable)?;
    let config = crate::tls::Mode::HybridPreferred.cached_client().map_err(|_| WitnessError::Unreachable)?;
    let name = rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| WitnessError::Unreachable)?;
    let conn = rustls::ClientConnection::new(config, name).map_err(|_| WitnessError::Unreachable)?;
    let mut stream = rustls::StreamOwned::new(conn, DeadlineTcpStream::new(socket, deadline));
    let mut wire = Zeroizing::new(format!(
        "{method} {} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: orbis-witness\r\nConnection: close\r\nContent-Length: {}\r\n",
        &url[Position::BeforePath..Position::AfterQuery],
        body.len()
    ));
    wire.reserve(2 + headers.iter().map(|(k, v)| k.len() + v.len() + 4).sum::<usize>());
    for (name, value) in headers {
        write!(&mut *wire, "{name}: {value}\r\n").map_err(|_| WitnessError::InvalidReply)?;
    }
    wire.push_str("\r\n");
    stream.write_all(wire.as_bytes()).map_err(down)?;
    stream.write_all(body).map_err(down)?;
    stream.flush().map_err(down)?;
    read_reply(&mut stream)
}

/// Reads to a complete message. A cut-off reply is an error, never a short body.
pub(super) fn read_reply(stream: &mut impl Read) -> Result<Reply> {
    let mut raw = Vec::new();
    let mut chunk = [0u8; 8 * 1024];
    loop {
        if let Some(reply) = parse_reply(&raw)? {
            return Ok(reply);
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err(WitnessError::InvalidReply),
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Err(WitnessError::Unreachable),
        }
        if raw.len() > MAX_REPLY_BYTES { return Err(WitnessError::InvalidReply); }
    }
}

/// `None` until the whole reply is there.
pub(super) fn parse_reply(mut raw: &[u8]) -> Result<Option<Reply>> {
    const BAD: WitnessError = WitnessError::InvalidReply;
    for _ in 0..=MAX_INTERIM_REPLIES {
        let mut fields = [httparse::EMPTY_HEADER; MAX_HEADERS];
        let mut head = httparse::Response::new(&mut fields);
        let httparse::Status::Complete(start) = head.parse(raw).map_err(|_| BAD)? else {
            return if raw.len() > MAX_HEAD_BYTES { Err(BAD) } else { Ok(None) };
        };
        let status = head.code.ok_or(BAD)?;
        if status < 200 {
            raw = &raw[start..];
            continue;
        }
        let find = |name: &str| -> Result<Option<&str>> {
            let mut found = head.headers.iter().filter(|h| h.name.eq_ignore_ascii_case(name));
            let value = found.next().map(|h| std::str::from_utf8(h.value).map_err(|_| BAD)).transpose()?;
            if found.next().is_some() { Err(BAD) } else { Ok(value.map(str::trim)) }
        };
        let rest = &raw[start..];
        let body = match (find("transfer-encoding")?, find("content-length")?) {
            (Some(coding), None) if coding.eq_ignore_ascii_case("chunked") => dechunk(rest)?,
            (None, Some(len)) => {
                let len: usize = len.parse().ok().filter(|n| *n <= MAX_REPLY_BYTES).ok_or(BAD)?;
                rest.get(..len).map(<[u8]>::to_vec)
            }
            (None, None) if matches!(status, 204 | 304) => Some(Vec::new()),
            _ => return Err(BAD),
        };
        let date = find("date")?.and_then(|d| DateTime::parse_from_rfc2822(d).ok()).map(|d| d.to_utc());
        let etag = find("etag")?.filter(|tag| header_safe(tag)).map(str::to_owned);
        return Ok(body.map(|body| Reply { status, etag, date, body }));
    }
    Err(BAD)
}

pub(super) fn dechunk(mut raw: &[u8]) -> Result<Option<Vec<u8>>> {
    const BAD: WitnessError = WitnessError::InvalidReply;
    let mut out = Vec::new();
    loop {
        let httparse::Status::Complete((at, len)) = httparse::parse_chunk_size(raw).map_err(|_| BAD)? else {
            return Ok(None);
        };
        if len == 0 {
            return Ok(Some(out));
        }
        let len = usize::try_from(len).ok().filter(|n| *n <= MAX_REPLY_BYTES).ok_or(BAD)?;
        let Some(data) = raw.get(at..at + len + 2) else { return Ok(None) };
        out.extend_from_slice(data.strip_suffix(b"\r\n").ok_or(BAD)?);
        raw = &raw[at + len + 2..];
    }
}
