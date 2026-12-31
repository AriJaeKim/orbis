//! Fixed-origin token exchange. HTTP/1.0 requests an uncompressed, non-chunked reply.
use super::Result;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

const HOST: &str = "oauth2.googleapis.com";
pub(super) const OFFLINE: &str = "Could not connect to the OAuth service.";
pub(super) const DENIED: &str = "OAuth request refused.";
const FAILED: &str =
    "Google token exchange failed. Check the client configuration and login again.";
const MAX_REPLY: usize = 65536;
const TIMEOUT: Duration = Duration::from_secs(15);

pub(super) fn exchange(fields: &[(&str, &str)]) -> Result<Vec<u8>> {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().copied())
        .finish();
    let roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|_| FAILED)?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let mut conn = ClientConnection::new(Arc::new(config), HOST.try_into().map_err(|_| FAILED)?)
        .map_err(|_| FAILED)?;
    let socket = (HOST, 443)
        .to_socket_addrs()
        .map_err(|_| OFFLINE)?
        .take(6)
        .find_map(|addr| TcpStream::connect_timeout(&addr, TIMEOUT).ok())
        .ok_or(OFFLINE)?;
    socket.set_read_timeout(Some(TIMEOUT)).map_err(|_| OFFLINE)?;
    socket
        .set_write_timeout(Some(TIMEOUT))
        .map_err(|_| OFFLINE)?;
    conn.set_buffer_limit(Some(MAX_REPLY));
    let mut tls = StreamOwned::new(conn, socket);
    write!(tls, "POST /token HTTP/1.0\r\nHost: {HOST}\r\nConnection: close\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}", body.len()).map_err(|_| OFFLINE)?;
    tls.flush().map_err(|_| OFFLINE)?;
    let mut buf = Vec::new();
    let mut block = [0; 4096];
    loop {
        let n = tls.read(&mut block).map_err(|_| OFFLINE)?;
        buf.extend_from_slice(&block[..n]);
        if buf.len() > MAX_REPLY {
            return Err(FAILED);
        }
        if let Some(data) = parse(&buf, n == 0)? {
            return Ok(data.to_vec());
        }
        if n == 0 {
            return Err(FAILED);
        }
    }
}

fn parse(buf: &[u8], eof: bool) -> Result<Option<&[u8]>> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut response = httparse::Response::new(&mut headers);
    let httparse::Status::Complete(offset) = response.parse(buf).map_err(|_| FAILED)? else {
        return Ok(None);
    };
    if matches!(response.code, Some(401 | 403)) { return Err(DENIED); }
    if response.code != Some(200) {
        return Err(FAILED);
    }
    let mut length = None;
    for h in response.headers.iter() {
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(FAILED);
        }
        if h.name.eq_ignore_ascii_case("content-length") {
            if length.is_some() {
                return Err(FAILED);
            }
            length = Some(
                std::str::from_utf8(h.value)
                    .map_err(|_| FAILED)?
                    .parse::<usize>()
                    .map_err(|_| FAILED)?,
            );
        }
    }
    let body = &buf[offset..];
    match length {
        Some(n) if n == body.len() => Ok(Some(body)),
        Some(n) if n < body.len() || eof => Err(FAILED),
        None if eof => Ok(Some(body)),
        _ => Ok(None),
    }
}

#[test]
fn token_transport_rejects_redirects_truncation_and_secret_error_bodies() {
    assert!(parse(b"HTTP/1.0 302 Found\r\n\r\n", true).is_err());
    assert!(parse(b"HTTP/1.0 200 OK\r\nContent-Length: 4\r\n\r\n{}", true).is_err());
    assert_eq!(parse(b"HTTP/1.0 400 Bad\r\n\r\nprivate", true), Err(FAILED));
    assert_eq!(
        parse(b"HTTP/1.0 200 OK\r\nContent-Length: 2\r\n\r\n{}", false),
        Ok(Some(&b"{}"[..]))
    );
}
