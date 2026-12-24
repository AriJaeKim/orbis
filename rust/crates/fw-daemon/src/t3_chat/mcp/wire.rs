//! A short-lived, loopback-only MCP exchange. Never follow redirects, retry, or
//! expose upstream bodies to the web client. Reuse the native HTTP framing caps.
use super::{Failure, PROTOCOL, SecretValue, Value};
use crate::native_harness::exchange_loopback_http;
use fw_core::json::{Limits, parse_strict};
use std::{
    net::{Ipv4Addr, SocketAddr, TcpStream},
    time::Instant,
};

const RESPONSE_BYTES: usize = 256 * 1024;
const SESSION_BYTES: usize = 1024;

pub(super) struct Transport<'a> {
    addr: SocketAddr,
    token: &'a SecretValue,
    pub(super) version: &'static str,
    pub(super) session: Option<String>,
}

impl<'a> Transport<'a> {
    pub(super) fn new(port: u16, token: &'a SecretValue) -> Self {
        Self {
            addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)),
            token,
            version: PROTOCOL,
            session: None,
        }
    }

    pub(super) fn post(
        &mut self, body: Value, deadline: Instant, recheck: Option<&dyn Fn(bool) -> bool>,
    ) -> Result<Value, Failure> {
        let id = body.get("id").map(Value::as_u64).unwrap_or(Some(0)).ok_or(Failure::Unavailable)?;
        let data = serde_json::to_vec(&body).map_err(|_| Failure::Unavailable)?;
        let (status, headers, bytes) = self.request("POST", &data, deadline, recheck)?;
        self.decode(id, status, headers, &bytes).ok_or(Failure::Unconfirmed)
    }

    fn decode(&mut self, id: u64, status: u16, headers: Headers, bytes: &[u8]) -> Option<Value> {
        if !(200..300).contains(&status) {
            return None;
        }
        if let Some(sid) = headers.session {
            match &self.session {
                None if id == 1 => self.session = Some(sid),
                Some(current) if *current == sid => {}
                _ => return None,
            }
        }
        if id == 0 {
            return bytes.is_empty().then_some(Value::Null);
        }
        let mime = headers.mime?;
        if mime.eq_ignore_ascii_case("application/json") {
            result(parse(bytes)?, id)
        } else if mime.eq_ignore_ascii_case("text/event-stream") {
            events(bytes, id)
        } else {
            None
        }
    }

    pub(super) fn close(&mut self, deadline: Instant) {
        if self.session.is_some() {
            let _ = self.request("DELETE", &[], deadline, None);
            self.session = None;
        }
    }

    fn request(
        &self,
        method: &str,
        data: &[u8],
        deadline: Instant,
        recheck: Option<&dyn Fn(bool) -> bool>,
    ) -> Result<(u16, Headers, Vec<u8>), Failure> {
        let timeout = deadline.checked_duration_since(Instant::now()).ok_or(Failure::Unavailable)?;
        let stream = TcpStream::connect_timeout(&self.addr, timeout).map_err(|_| Failure::Unavailable)?;
        self.exchange(stream, method, data, deadline, recheck)
    }

    fn exchange(
        &self,
        mut stream: TcpStream,
        method: &str,
        data: &[u8],
        deadline: Instant,
        recheck: Option<&dyn Fn(bool) -> bool>,
    ) -> Result<(u16, Headers, Vec<u8>), Failure> {
        let mut request = format!(
            "{method} /mcp HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\
            Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
            MCP-Protocol-Version: {}\r\nContent-Length: {}\r\nAuthorization: Bearer {}\r\n",
            self.addr,
            self.version,
            data.len(),
            self.token.expose()
        )
        .into_bytes();
        if let Some(session) = &self.session {
            request.extend_from_slice(b"Mcp-Session-Id: ");
            request.extend_from_slice(session.as_bytes());
            request.extend_from_slice(b"\r\n");
        }
        request.extend_from_slice(b"\r\n");
        request.extend_from_slice(data);
        let mut headers = None;
        if Instant::now() >= deadline {
            return Err(Failure::Unavailable);
        }
        if recheck.is_some_and(|check| !check(true)) {
            return Err(Failure::NotSendable);
        }
        // A write or receipt failure from here can mean the tool already ran.
        let response =
            exchange_loopback_http(&mut stream, &request, RESPONSE_BYTES, deadline, |block| {
                headers = Headers::read(block)
            })
            .map_err(|_| Failure::Unconfirmed)?;
        Ok((response.status, headers.ok_or(Failure::Unconfirmed)?, response.body))
    }
}

#[derive(Default)]
struct Headers {
    session: Option<String>,
    mime: Option<String>,
}

impl Headers {
    fn read(block: &[u8]) -> Option<Self> {
        let mut parsed = Self::default();
        for line in std::str::from_utf8(block).ok()?.lines().skip(1) {
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':')?;
            let value = value.trim_matches([' ', '\t']);
            if name.eq_ignore_ascii_case("mcp-session-id") {
                if parsed.session.is_some()
                    || value.is_empty()
                    || value.len() > SESSION_BYTES
                    || !value.bytes().all(|c| c.is_ascii_graphic())
                {
                    return None;
                }
                parsed.session = Some(value.to_owned());
            } else if name.eq_ignore_ascii_case("content-type") {
                if parsed.mime.is_some() {
                    return None;
                }
                parsed.mime = Some(value.split(';').next()?.trim().to_owned());
            }
        }
        Some(parsed)
    }
}

pub(super) fn parse(bytes: &[u8]) -> Option<Value> {
    parse_strict(
        bytes,
        Limits {
            max_bytes: RESPONSE_BYTES,
            ..Limits::default()
        },
    )
    .ok()
}

fn result(mut envelope: Value, id: u64) -> Option<Value> {
    if envelope["jsonrpc"] != "2.0"
        || envelope["id"].as_u64()? != id
        || envelope.get("error").is_some()
        || envelope.get("method").is_some()
        || !envelope["result"].is_object()
    {
        return None;
    }
    Some(envelope["result"].take())
}

fn events(bytes: &[u8], id: u64) -> Option<Value> {
    let mut found = None;
    let mut data = String::new();
    for line in std::str::from_utf8(bytes).ok()?.lines() {
        if let Some(value) = line.strip_prefix("data:") {
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
            data.push('\n');
        } else if line.is_empty() && !data.is_empty() {
            let event = parse(data.as_bytes())?;
            data.clear();
            if event["jsonrpc"] == "2.0"
                && event.get("id").is_none()
                && event["method"].is_string()
                && event.get("result").is_none()
                && event.get("error").is_none()
            {
                continue;
            }
            if found.is_some() {
                return None;
            }
            found = Some(result(event, id)?);
        }
    }
    if data.is_empty() { found } else { None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sse_requires_one_complete_correlated_result() {
        let progress = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\n";
        let data =
            "data: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":2,\"result\":{\"ok\":true}}\r\n\r\n";
        assert_eq!(
            events(format!(": comment\n\n{progress}{data}").as_bytes(), 2),
            Some(json!({"ok":true}))
        );
        assert_eq!(events(data.as_bytes(), 1), None);
        for s in [
            format!("{data}{data}"),
            format!("{data}data: x\n"),
            data.trim_end().to_owned(),
            progress.to_owned(),
            "data: [42]\n\n".to_owned(),
            "data: {}\n\n".to_owned(),
        ] {
            assert!(events(s.as_bytes(), 2).is_none());
        }
    }

    #[test]
    fn expired_connected_request_never_commits_or_writes() {
        use std::io::Read;
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let token = SecretValue::new("fixture-only").unwrap();
        let transport = Transport::new(addr.port(), &token);
        let stream = TcpStream::connect(addr).unwrap();
        let mut peer = listener.accept().unwrap().0;
        let result = transport.exchange(stream, "POST", b"tools/call", Instant::now(), Some(&|persist| {
            assert!(!persist, "expired send attempted to persist exclusion");
            true
        }));
        assert!(matches!(result, Err(Failure::Unavailable)));
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
    }

    #[test]
    fn reject_conflicting_metadata_and_ambiguous_replies() {
        for hdr in [
            "Mcp-Session-Id: \r\n",
            "mcp-session-id: a b\r\n",
            "Mcp-Session-Id: a\r\nmcp-session-id: b\r\n",
            "Content-Type: application/json\r\ncontent-TYPE: text/event-stream\r\n",
        ] {
            assert!(Headers::read(format!("HTTP/1.1 200 OK\r\n{hdr}\r\n").as_bytes()).is_none());
        }
        assert!(parse(br#"{"id":1,"id":2}"#).is_none());
        for bad in [
            json!({"jsonrpc":"2.0","id":"2","result":{}}),
            json!({"jsonrpc":"2.0","id":2,"error":{},"result":{}}),
            json!({"jsonrpc":"2.0","id":2,"method":"ignored","result":{}}),
            json!({"jsonrpc":"2.0","id":2,"result":false}),
            json!({"id":2,"result":{}}),
        ] {
            assert!(result(bad, 2).is_none());
        }
    }
}
