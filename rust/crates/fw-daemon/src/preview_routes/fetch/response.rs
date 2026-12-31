pub(crate) fn read_http_response<R: Read>(
    stream: &mut R,
    deadline: Instant,
    read_body: bool,
) -> Result<RawHttpResponse, FetchError> {
    let mut head_buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 8192];
    let mut total_header_bytes = 0usize;
    let mut interim_count = 0usize;
    let (status, header_end, content_type, location, is_chunked, is_gzip, content_length) = loop {
        if !head_buf.is_empty() {
            let mut headers = [httparse::EMPTY_HEADER; MAX_FETCH_HEADER_COUNT];
            let mut resp = httparse::Response::new(&mut headers);
            match resp.parse(&head_buf) {
                Ok(httparse::Status::Complete(end)) => {
                    if total_header_bytes.saturating_add(end) > MAX_FETCH_HEADER_BYTES {
                        return Err(FetchError::InvalidResponse);
                    }
                    let status = resp.code.ok_or(FetchError::InvalidResponse)?;
                    if (100..200).contains(&status) && status != 101 {
                        interim_count += 1;
                        total_header_bytes = total_header_bytes.saturating_add(end);
                        if interim_count > MAX_INTERIM_RESPONSES {
                            return Err(FetchError::InvalidResponse);
                        }
                        head_buf.drain(..end);
                        continue;
                    }
                    let mut content_type = None;
                    let mut location = None;
                    let mut is_chunked = false;
                    let mut is_gzip = false;
                    let mut content_length = None;
                    for h in resp.headers {
                        let val = std::str::from_utf8(h.value).unwrap_or("");
                        if h.name.eq_ignore_ascii_case("content-type") {
                            content_type = sanitize_header_value(val);
                        } else if h.name.eq_ignore_ascii_case("location") {
                            location = sanitize_header_value(val);
                        } else if h.name.eq_ignore_ascii_case("transfer-encoding")
                            && val.to_ascii_lowercase().contains("chunked")
                        {
                            is_chunked = true;
                        } else if h.name.eq_ignore_ascii_case("content-encoding")
                            && val.to_ascii_lowercase().contains("gzip")
                        {
                            is_gzip = true;
                        } else if h.name.eq_ignore_ascii_case("content-length") {
                            content_length = val.trim().parse::<usize>().ok();
                        }
                    }
                    break (
                        status,
                        end,
                        content_type,
                        location,
                        is_chunked,
                        is_gzip,
                        content_length,
                    );
                }
                Ok(httparse::Status::Partial) => {
                    if total_header_bytes.saturating_add(head_buf.len()) > MAX_FETCH_HEADER_BYTES {
                        return Err(FetchError::InvalidResponse);
                    }
                }
                Err(_) => return Err(FetchError::InvalidResponse),
            }
        }
        remaining_time(deadline)?;
        let n = match stream.read(&mut chunk) {
            Ok(0) => return Err(FetchError::InvalidResponse),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(map_io_err(e)),
        };
        head_buf.extend_from_slice(&chunk[..n]);
    };

    if !read_body || matches!(status, 301 | 302 | 303 | 307 | 308 | 204 | 304) {
        return Ok(RawHttpResponse {
            status,
            content_type,
            location,
            body: Vec::new(),
            body_truncated: false,
        });
    }

    if !is_supported_text_content_type(content_type.as_deref()) {
        return Err(FetchError::UnsupportedContentType);
    }

    let initial = &head_buf[header_end..];
    let (decoded, decoded_truncated) = if is_chunked {
        read_chunked_body_incremental(stream, initial, MAX_FETCH_BODY_BYTES, deadline)?
    } else {
        let mut raw_body = Vec::new();
        let mut raw_truncated = false;
        if initial.len() > MAX_FETCH_BODY_BYTES {
            raw_body.extend_from_slice(&initial[..MAX_FETCH_BODY_BYTES]);
            raw_truncated = true;
        } else {
            raw_body.extend_from_slice(initial);
        }

        while !raw_truncated {
            if let Some(cl) = content_length
                && raw_body.len() >= cl
            {
                raw_body.truncate(cl);
                break;
            }
            remaining_time(deadline)?;
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    let room = MAX_FETCH_BODY_BYTES.saturating_sub(raw_body.len());
                    if n > room {
                        raw_body.extend_from_slice(&chunk[..room]);
                        raw_truncated = true;
                        break;
                    }
                    raw_body.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                    raw_truncated = true;
                    break;
                }
                Err(e) => return Err(map_io_err(e)),
            }
        }
        if let Some(cl) = content_length
            && raw_body.len() < cl
        {
            raw_truncated = true;
        }
        (raw_body, raw_truncated)
    };

    let (final_body, final_truncated) = if is_gzip {
        gunzip_bounded(&decoded, MAX_FETCH_BODY_BYTES, decoded_truncated)?
    } else {
        (decoded, decoded_truncated)
    };

    Ok(RawHttpResponse {
        status,
        content_type,
        location,
        body: final_body,
        body_truncated: final_truncated,
    })
}

impl FetchTransport for PublicHttpTransport {
    fn fetch_once(
        &self,
        url: &Url,
        deadline: Instant,
        read_body: bool,
    ) -> Result<RawHttpResponse, FetchError> {
        let addrs = resolve_public_addrs_with_deadline(url, deadline).map_err(|err| match err {
            UrlResolveError::Blocked(block) => FetchError::Blocked(block),
            UrlResolveError::DnsFailed => FetchError::DnsFailed,
            UrlResolveError::Timeout => FetchError::Timeout,
        })?;
        let mut last_err = FetchError::TransportFailed;
        let mut stream = None;
        for addr in addrs {
            let attempt_timeout = remaining_time(deadline)?.min(MAX_CONNECT_ATTEMPT_TIMEOUT);
            match TcpStream::connect_timeout(&addr, attempt_timeout) {
                Ok(s) => {
                    stream = Some(s);
                    break;
                }
                Err(e) => last_err = map_io_err(e),
            }
        }
        let mut tcp = DeadlineTcpStream::new(stream.ok_or(last_err)?, deadline);

        let host_header = format_host_header(url)?;
        let target = request_target(url);
        let wire = format!(
            "GET {target} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             User-Agent: orbis-fetch/{}\r\n\
             Accept: text/html, application/xhtml+xml, application/json, text/plain;q=0.9, */*;q=0.1\r\n\
             Accept-Encoding: gzip, identity\r\n\
             Connection: close\r\n\r\n",
            env!("CARGO_PKG_VERSION")
        );

        match url.scheme() {
            "http" => {
                tcp.write_all(wire.as_bytes()).map_err(map_io_err)?;
                read_http_response(&mut tcp, deadline, read_body)
            }
            "https" => {
                let tls_cfg = TLS_CLIENT_CONFIG
                    .as_ref()
                    .ok_or(FetchError::TransportFailed)?;
                let host = url
                    .host_str()
                    .ok_or(FetchError::Blocked(UrlBlock::Unparseable))?
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .to_owned();
                let server_name = rustls::pki_types::ServerName::try_from(host)
                    .map_err(|_| FetchError::Blocked(UrlBlock::Unparseable))?;
                let conn = rustls::ClientConnection::new(Arc::clone(tls_cfg), server_name)
                    .map_err(|_| FetchError::TransportFailed)?;
                let mut tls = rustls::StreamOwned::new(conn, tcp);
                tls.write_all(wire.as_bytes()).map_err(map_io_err)?;
                read_http_response(&mut tls, deadline, read_body)
            }
            _ => Err(FetchError::Blocked(UrlBlock::Unparseable)),
        }
    }
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn resolve_redirect_target(current: &Url, location: &str) -> Result<Url, FetchError> {
    let trimmed = location.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(FetchError::Blocked(UrlBlock::Unparseable));
    }
    let joined = current
        .join(trimmed)
        .map_err(|_| FetchError::Blocked(UrlBlock::Unparseable))?;
    parse_public_url(joined.as_str()).map_err(FetchError::Blocked)
}

/// Fetch a public HTTP/HTTPS URL, following up to [`MAX_FETCH_REDIRECTS`] verified public hops,
/// and return cleaned, secret-redacted readable text.
pub fn fetch_public_url(
    raw_url: &str,
    max_chars: usize,
    timeout: Duration,
    transport: &dyn FetchTransport,
) -> Result<FetchResult, FetchError> {
    let initial = parse_public_url(raw_url).map_err(FetchError::Blocked)?;
    let deadline = Instant::now() + timeout;
    let mut current = initial.clone();

    for hops in 0..=MAX_FETCH_REDIRECTS {
        let resp = transport.fetch_once(&current, deadline, true)?;
        if is_redirect_status(resp.status)
            && let Some(ref location) = resp.location
        {
            if hops == MAX_FETCH_REDIRECTS {
                return Err(FetchError::TooManyRedirects);
            }
            current = resolve_redirect_target(&current, location)?;
            continue;
        }
        if !is_supported_text_content_type(resp.content_type.as_deref()) {
            return Err(FetchError::UnsupportedContentType);
        }
        if resp.content_type.is_none() && looks_binary(&resp.body) {
            return Err(FetchError::UnsupportedContentType);
        }
        let extracted = extract_readable_content(
            &resp.body,
            resp.content_type.as_deref(),
            max_chars,
            resp.body_truncated,
        );
        return Ok(FetchResult {
            url: initial.to_string(),
            final_url: current.to_string(),
            status: resp.status,
            content_type: resp.content_type,
            title: extracted.title,
            text: extracted.text,
            truncated: extracted.truncated,
        });
    }
    Err(FetchError::TooManyRedirects)
}

/// Handle `POST /v1/preview/fetch` using the production public HTTP/HTTPS transport.
pub fn respond_fetch(query: Option<&str>, body: &[u8]) -> Response {
    respond_fetch_with_transport(query, body, &PublicHttpTransport)
}

/// Handle `POST /v1/preview/fetch` with an injectable transport for deterministic tests.
pub fn respond_fetch_with_transport(
    query: Option<&str>,
    body: &[u8],
    transport: &dyn FetchTransport,
) -> Response {
    if query.is_some_and(|q| !q.is_empty()) {
        return error(400, "unknown_query_parameter");
    }
    let req = match parse_json_body::<PreviewFetchBody>(body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let max_chars = match validate_max_chars(req.max_chars) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    let timeout = match validate_timeout_ms(req.timeout_ms, DEFAULT_FETCH_TIMEOUT_MS) {
        Ok(v) => v,
        Err(code) => return error(400, code),
    };
    match fetch_public_url(&req.url, max_chars, timeout, transport) {
        Ok(result) => json_response(
            200,
            &json!({
                "ok": true,
                "schema_version": SCHEMA_VERSION,
                "url": result.url,
                "final_url": result.final_url,
                "status": result.status,
                "content_type": result.content_type,
                "title": result.title,
                "text": result.text,
                "truncated": result.truncated,
                "untrusted_external_content": true,
                "content_notice": UNTRUSTED_CONTENT_NOTICE,
            }),
        ),
        Err(err) => err.into_response(),
    }
}
